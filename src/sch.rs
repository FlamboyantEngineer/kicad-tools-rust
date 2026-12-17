//! Reads `.kicad_sch` schematics and `.kicad_sym` symbol libraries.
//!
//! KiCad stores sheets Y-down but library symbols Y-up; both end up Y-up in the model. Symbol
//! bodies, pins and fields are transformed into sheet coordinates here, so viewers only draw.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ecad_model::geometry::{Coord, Fill, HAlign, Point, Shape, Size, Stroke, Text, VAlign, mm};
use ecad_model::schematic::{
    Field, FieldRole, Junction, LabelKind, LabelShape, NetLabel, Pin, PinDecoration, PinElectrical,
    SchGraphic, SchImage, SchSymbol, Sheet, SheetSymbol, Wire,
};
use ecad_model::{Design, Diagnostic, Schematic, SourceFormat};

use crate::Error;
use crate::common;
use crate::sexpr::{self, Node};

/// One sheet and the child sheets it refers to.
#[derive(Debug, Clone)]
pub struct SheetRead {
    /// The sheet.
    pub sheet: Sheet,
    /// Child sheet file names, as written in the sheet symbols.
    pub children: Vec<String>,
    /// The file's own `(uuid …)`: the root of the instance paths when it is a top-level sheet.
    pub uuid: Option<String>,
    /// The file-format version, as written.
    pub version: Option<String>,
    /// The program that wrote the file.
    pub generator: Option<String>,
    /// Instance data that can only be resolved once the whole hierarchy is known.
    links: Links,
}

/// Per-instance data of one sheet file, kept as written until the roots of the hierarchy are
/// known.
#[derive(Debug, Clone, Default)]
struct Links {
    /// For each placed symbol (index into `Sheet::symbols`): its `(KiCad path, reference)`s.
    instances: Vec<(usize, Vec<(String, String)>)>,
    /// KiCad 6 root `symbol_instances`: `/<sheet uuid>…/<symbol uuid>` paths without the root.
    legacy: Vec<LegacyInstance>,
}

/// One entry of a KiCad 6 root `symbol_instances` list.
#[derive(Debug, Clone, Default)]
struct LegacyInstance {
    path: String,
    reference: String,
}

/// A top-level sheet of a project: its file (relative to the project folder), the root UUID
/// its instance paths start with when the project names one, and its display name.
#[derive(Debug, Clone, Default)]
pub(crate) struct RootSheet {
    pub(crate) file: String,
    pub(crate) uuid: Option<String>,
    pub(crate) name: Option<String>,
}

/// Reads one `.kicad_sch` file without following its child sheets. Symbol instance data is
/// resolved as if the file were the root of its own hierarchy.
///
/// # Errors
///
/// Fails when the text is not a KiCad schematic.
pub fn read_schematic_sheet(
    file_name: &str,
    text: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<SheetRead, Error> {
    let mut read = read_sheet_raw(file_name, text, diagnostics)?;
    let roots = root_map(&[(read.uuid.clone(), "/".to_owned())]);
    resolve_instances(&mut read.sheet, &read.links, &roots);
    Ok(read)
}

fn read_sheet_raw(
    file_name: &str,
    text: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<SheetRead, Error> {
    let root = sexpr::parse(text)?;
    if !root.is("kicad_sch") {
        return Err(Error::NotKicad {
            expected: "kicad_sch",
            found: root.head().unwrap_or("").to_owned(),
        });
    }
    let mut lib = HashMap::new();
    if let Some(ls) = root.child("lib_symbols") {
        for s in ls.children("symbol") {
            if let Some(name) = s.arg_str(0) {
                lib.insert(name, s);
            }
        }
    }
    let mut reader = SheetReader {
        lib,
        diagnostics,
        sheet: Sheet::default(),
        children: Vec::new(),
        links: Links::default(),
    };
    reader.sheet.file_name = file_name.to_owned();
    reader.sheet.name = file_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(file_name)
        .trim_end_matches(".kicad_sch")
        .to_owned();
    reader.read(&root);
    if let Some(si) = root.child("symbol_instances") {
        reader.links.legacy = si
            .children("path")
            .filter_map(|p| {
                Some(LegacyInstance {
                    path: p.arg_str(0)?.to_owned(),
                    reference: p.value("reference")?.to_owned(),
                })
            })
            .collect();
    }
    Ok(SheetRead {
        sheet: reader.sheet,
        children: reader.children,
        uuid: root.value("uuid").map(str::to_owned),
        version: root.value("version").map(str::to_owned),
        generator: root.value("generator").map(str::to_owned),
        links: reader.links,
    })
}

/// Reads a hierarchical schematic, loading child sheets with `load`. `load` receives paths
/// relative to the root sheet's directory: a child named relative to a sheet in a sub-folder
/// is resolved against that sheet's folder first, as KiCad does. Each file is read once.
///
/// # Errors
///
/// Fails when the root sheet cannot be read. Child sheets that fail produce diagnostics.
pub fn read_schematic_with(
    root_name: &str,
    root_text: &str,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Result<Design, Error> {
    // A thin generic shell: the body is compiled once, not once per caller's loader.
    read_schematic_dyn(root_name, root_text, &mut load)
}

pub(crate) fn read_schematic_dyn(
    root_name: &str,
    root_text: &str,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<Design, Error> {
    let root = normalize_path(root_name);
    let mut serve = |name: &str| {
        if name == root {
            Some(root_text.to_owned())
        } else {
            load(name)
        }
    };
    let roots = [RootSheet {
        file: root_name.to_owned(),
        ..RootSheet::default()
    }];
    read_hierarchy(root_name, &roots, true, &mut serve)
}

/// Reads the sheets of `roots` and, when `follow` is set, every sheet below them, then builds
/// the instances and resolves per-instance data against the roots' UUIDs.
///
/// Fails with the first root's error when it cannot be read; a missing first root is reported
/// as [`Error::Io`] with [`std::io::ErrorKind::NotFound`].
pub(crate) fn read_hierarchy(
    design_name: &str,
    roots: &[RootSheet],
    follow: bool,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<Design, Error> {
    let mut design = Design::new(SourceFormat::KiCad, design_name);
    let mut reads: Vec<SheetRead> = Vec::new();
    let mut root_ids: Vec<(Option<String>, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for root in roots {
        let file = normalize_path(&root.file);
        if !seen.insert(file.to_ascii_lowercase()) {
            continue;
        }
        let Some(text) = load(&file) else {
            design.diagnostics.push(Diagnostic::warning(
                "kicad.project.missing-sheet",
                format!("top-level sheet {file} not found"),
            ));
            continue;
        };
        let mut read = match read_sheet_raw(&file, &text, &mut design.diagnostics) {
            Ok(read) => read,
            Err(e) if reads.is_empty() => return Err(e),
            Err(e) => {
                design.diagnostics.push(Diagnostic::error(
                    "kicad.sch.unreadable-sheet",
                    format!("{file}: {e}"),
                ));
                continue;
            }
        };
        if let Some(name) = root.name.as_deref().filter(|n| !n.is_empty()) {
            read.sheet.name = name.to_owned();
        }
        if reads.is_empty() {
            design.source.version.clone_from(&read.version);
            design.source.generator.clone_from(&read.generator);
        }
        // The project's UUID wins over the file's own, unless it is the nil placeholder.
        let uuid = root
            .uuid
            .clone()
            .filter(|u| u.bytes().any(|b| b != b'0' && b != b'-'))
            .or_else(|| read.uuid.clone());
        let prefix = if root_ids.is_empty() {
            "/".to_owned()
        } else {
            format!("/{}", read.sheet.name)
        };
        root_ids.push((uuid, prefix));
        let mut queue = vec![read];
        while let Some(mut read) = queue.pop() {
            let dir = parent_dir(&read.sheet.file_name).to_owned();
            let mut children = Vec::new();
            for ss in &mut read.sheet.sheet_symbols {
                if ss.file_name.is_empty() {
                    continue;
                }
                ss.file_name = resolve_path(&dir, &ss.file_name);
                children.push(ss.file_name.clone());
            }
            reads.push(read);
            if !follow {
                continue;
            }
            for child in children {
                if !seen.insert(child.to_ascii_lowercase()) {
                    continue;
                }
                match load(&child) {
                    Some(text) => match read_sheet_raw(&child, &text, &mut design.diagnostics) {
                        Ok(read) => queue.push(read),
                        Err(e) => design.diagnostics.push(Diagnostic::error(
                            "kicad.sch.unreadable-sheet",
                            format!("{child}: {e}"),
                        )),
                    },
                    None => design.diagnostics.push(Diagnostic::warning(
                        "kicad.sch.missing-sheet",
                        format!("child sheet {child} not found"),
                    )),
                }
            }
        }
    }
    if reads.is_empty() {
        let file = roots.first().map(|r| r.file.clone()).unwrap_or_default();
        return Err(Error::Io(
            file,
            std::io::Error::from(std::io::ErrorKind::NotFound),
        ));
    }
    let roots = root_map(&root_ids);
    let mut links = Vec::with_capacity(reads.len());
    let mut sheets = Vec::with_capacity(reads.len());
    for mut read in reads {
        resolve_instances(&mut read.sheet, &read.links, &roots);
        sheets.push(read.sheet);
        links.push(read.links);
    }
    let mut schematic = Schematic {
        sheets,
        instances: Vec::new(),
    };
    schematic.build_instances();
    if let Some(first) = links.first() {
        apply_legacy_instances(&mut schematic, &first.legacy);
    }
    design.schematic = Some(schematic);
    Ok(design)
}

/// Root UUID → model path prefix (`/` for the first root, `/<name>` for further top-level
/// sheets, as [`Schematic::build_instances`] names them).
fn root_map(roots: &[(Option<String>, String)]) -> HashMap<String, String> {
    roots
        .iter()
        .filter_map(|(uuid, prefix)| Some((uuid.clone()?, prefix.clone())))
        .collect()
}

/// The folder part of a root-relative path, without the trailing `/`.
fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Resolves `name`, written in a sheet stored in folder `dir`, to a root-relative path.
fn resolve_path(dir: &str, name: &str) -> String {
    let name = name.replace('\\', "/");
    let absolute = name.starts_with('/') || name.as_bytes().get(1) == Some(&b':');
    if absolute || dir.is_empty() {
        normalize_path(&name)
    } else {
        normalize_path(&format!("{dir}/{name}"))
    }
}

/// Removes `.` segments and folds `name/..` pairs; leading `..` segments stay.
fn normalize_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." => {}
            "" if !out.is_empty() => {}
            ".." if out.last().is_some_and(|s| !s.is_empty() && *s != "..") => {
                out.pop();
            }
            _ => out.push(seg),
        }
    }
    out.join("/")
}

/// Reads a hierarchical schematic from disk, following child sheets.
///
/// # Errors
///
/// Fails when the root file cannot be read or is not a KiCad schematic.
pub fn read_schematic(path: &Path) -> Result<Design, Error> {
    let text =
        std::fs::read_to_string(path).map_err(|e| Error::Io(path.display().to_string(), e))?;
    let dir: PathBuf = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    read_schematic_with(&name, &text, |rel| {
        std::fs::read_to_string(dir.join(rel)).ok()
    })
}

/// Reads a `.kicad_sym` library. Each symbol is placed at the origin with unit 1.
///
/// # Errors
///
/// Fails when the text is not a KiCad symbol library.
pub fn read_symbol_library(file_name: &str, text: &str) -> Result<Design, Error> {
    let root = sexpr::parse(text)?;
    if !root.is("kicad_symbol_lib") {
        return Err(Error::NotKicad {
            expected: "kicad_symbol_lib",
            found: root.head().unwrap_or("").to_owned(),
        });
    }
    let mut design = Design::new(SourceFormat::KiCad, file_name);
    design.source.version = root.value("version").map(str::to_owned);
    let mut lib = HashMap::new();
    for s in root.children("symbol") {
        if let Some(name) = s.arg_str(0) {
            lib.insert(name, s);
        }
    }
    let names: Vec<String> = root
        .children("symbol")
        .filter_map(|s| s.arg_str(0).map(str::to_owned))
        .collect();
    let mut reader = SheetReader {
        lib,
        diagnostics: &mut design.diagnostics,
        sheet: Sheet::default(),
        children: Vec::new(),
        links: Links::default(),
    };
    let mut symbols = Vec::new();
    for name in names {
        let mut sym = SchSymbol {
            lib_id: name.clone(),
            unit: 1,
            ..SchSymbol::default()
        };
        reader.instantiate(&name, &mut sym, SymbolXform::default(), 1, 1);
        if let Some(def) = reader.lib.get(name.as_str()) {
            for p in def.children("property") {
                if let (Some(k), Some(v)) = (p.arg_str(0), p.arg_str(1)) {
                    sym.properties.insert(k.to_owned(), v.to_owned());
                    match k {
                        "Reference" => sym.designator = v.to_owned(),
                        "Value" => sym.value = v.to_owned(),
                        "Footprint" if !v.is_empty() => sym.footprint = Some(v.to_owned()),
                        _ => {}
                    }
                }
            }
        }
        symbols.push(sym);
    }
    design.symbols = symbols;
    Ok(design)
}

/// Placement of a library symbol on a sheet.
#[derive(Debug, Clone, Copy, Default)]
struct SymbolXform {
    origin: Point,
    rotation: f64,
    mirror_x: bool,
    mirror_y: bool,
}

impl SymbolXform {
    /// Maps a point parsed by [`common`] (which flipped Y) from library space onto the sheet.
    fn apply(&self, parsed: Point) -> Point {
        // Undo the parser's Y flip: library symbols are already Y-up.
        // KiCad rotates first, then mirrors in the sheet's axes.
        let mut p = Point::new(parsed.x, -parsed.y).rotated(Point::ZERO, self.rotation);
        if self.mirror_x {
            p.y = -p.y;
        }
        if self.mirror_y {
            p.x = -p.x;
        }
        p + self.origin
    }

    /// Whether the mapping from parsed points flips handedness.
    fn flips(&self) -> bool {
        // The Y un-flip is one reflection; each mirror adds one.
        !(self.mirror_x ^ self.mirror_y)
    }

    fn shape(&self, s: &Shape) -> Shape {
        s.mapped(|p| self.apply(p), self.rotation, self.flips())
    }

    /// Whether the symbol is turned a quarter, so horizontal fields become vertical.
    fn quarter_turned(&self) -> bool {
        (self.rotation.rem_euclid(180.0) - 90.0).abs() < 1.0
    }

    /// Maps a library-frame direction (Y-up) onto the sheet, without the origin.
    fn vector(&self, x: f64, y: f64) -> (f64, f64) {
        let (s, c) = self.rotation.to_radians().sin_cos();
        let (mut vx, mut vy) = (x * c - y * s, x * s + y * c);
        if self.mirror_x {
            vy = -vy;
        }
        if self.mirror_y {
            vx = -vx;
        }
        (vx, vy)
    }

    /// Places a symbol field the way KiCad draws it. The file stores the field's anchor on the
    /// sheet but its angle and justification as if the symbol were unrotated; KiCad transforms
    /// the text box with the symbol and draws the text upright (horizontal or reading upwards)
    /// inside the transformed box. So a quarter turn swaps the angle, and each justification
    /// flips when the symbol's transform reverses the side of the anchor the box lies on.
    fn place_field(&self, t: &mut Text) {
        let vertical = (t.rotation.rem_euclid(180.0) - 90.0).abs() < 1.0;
        // Text direction and "up" before the symbol's transform (Y-up).
        let (d, u) = if vertical {
            ((0.0, 1.0), (-1.0, 0.0))
        } else {
            ((1.0, 0.0), (0.0, 1.0))
        };
        let d1 = self.vector(d.0, d.1);
        let u1 = self.vector(u.0, u.1);
        let drawn_vertical = vertical ^ self.quarter_turned();
        let (d2, u2) = if drawn_vertical {
            ((0.0, 1.0), (-1.0, 0.0))
        } else {
            ((1.0, 0.0), (0.0, 1.0))
        };
        let dot = |a: (f64, f64), b: (f64, f64)| a.0 * b.0 + a.1 * b.1;
        t.rotation = if drawn_vertical { 90.0 } else { 0.0 };
        if dot(d1, d2) < 0.0 {
            t.style.h_align = match t.style.h_align {
                HAlign::Left => HAlign::Right,
                HAlign::Right => HAlign::Left,
                HAlign::Center => HAlign::Center,
            };
        }
        if dot(u1, u2) < 0.0 {
            t.style.v_align = match t.style.v_align {
                VAlign::Top => VAlign::Bottom,
                VAlign::Bottom => VAlign::Top,
                VAlign::Middle => VAlign::Middle,
            };
        }
    }
}

/// Reads one sheet. Library symbols are looked up in the parsed file, not copied.
struct SheetReader<'d, 's> {
    lib: HashMap<&'s str, &'s Node<'s>>,
    diagnostics: &'d mut Vec<Diagnostic>,
    sheet: Sheet,
    children: Vec<String>,
    links: Links,
}

impl SheetReader<'_, '_> {
    fn read(&mut self, root: &Node) {
        if let Some(p) = root.child("paper") {
            self.sheet.paper = paper_size(p);
            if let Some(size) = self.sheet.paper {
                self.sheet.paper_origin = Point::new(0, -size.height);
            }
        }
        if let Some(tb) = root.child("title_block") {
            for f in tb.lists() {
                match f.head() {
                    Some("comment") => {
                        if let (Some(n), Some(v)) = (f.arg_str(0), f.arg_str(1)) {
                            self.sheet
                                .title_block
                                .insert(format!("comment{n}"), v.to_owned());
                        }
                    }
                    Some(k) => {
                        if let Some(v) = f.arg_str(0) {
                            self.sheet.title_block.insert(k.to_owned(), v.to_owned());
                        }
                    }
                    None => {}
                }
            }
        }
        for n in root.lists() {
            match n.head().unwrap_or("") {
                "symbol" => self.read_symbol(n),
                "wire" => self.sheet.wires.push(wire(n)),
                "bus" => self.sheet.buses.push(wire(n)),
                "bus_entry" => {
                    let (at, _) = common::at(n);
                    let size = n
                        .child("size")
                        .map(|s| common::xy_at(s, 0))
                        .unwrap_or_default();
                    self.sheet.bus_entries.push(Wire {
                        points: vec![at, at + size],
                        stroke: common::stroke(n),
                    });
                }
                "junction" => {
                    let (position, _) = common::at(n);
                    self.sheet.junctions.push(Junction {
                        position,
                        diameter: common::length(n, "diameter").unwrap_or(0),
                        color: common::color(n),
                    });
                }
                "no_connect" => self.sheet.no_connects.push(common::at(n).0),
                "label" => self.label(n, LabelKind::Local),
                "global_label" => self.label(n, LabelKind::Global),
                "hierarchical_label" => self.label(n, LabelKind::Hierarchical),
                "directive_label" | "netclass_flag" => self.label(n, LabelKind::Directive),
                "text" => {
                    let t = common::text(n, n.arg_str(0).unwrap_or(""));
                    self.sheet.texts.push(t);
                }
                "text_box" => {
                    if let Some(g) = sheet_graphic_box(n) {
                        self.sheet.graphics.push(g);
                    }
                    let mut t = common::text(n, n.arg_str(0).unwrap_or(""));
                    if let Some(start) = common::point(n, "start") {
                        t.position = start;
                    }
                    t.style.h_align = HAlign::Left;
                    t.style.v_align = ecad_model::geometry::VAlign::Top;
                    self.sheet.texts.push(t);
                }
                "polyline" | "rectangle" | "circle" | "arc" | "bezier" => {
                    if let Some(shape) = common::shape(n) {
                        self.sheet.graphics.push(SchGraphic {
                            shape,
                            stroke: common::stroke(n),
                            fill: common::sch_fill(n),
                        });
                    }
                }
                "sheet" => self.read_sheet_symbol(n),
                "image" => self.read_image(n),
                _ => {}
            }
        }
    }

    fn label(&mut self, n: &Node, kind: LabelKind) {
        let text = common::text(n, n.arg_str(0).unwrap_or(""));
        let shape = match n.value("shape") {
            Some("input") => LabelShape::Input,
            Some("output") => LabelShape::Output,
            Some("bidirectional") => LabelShape::Bidirectional,
            Some("tri_state") => LabelShape::TriState,
            Some("passive") => LabelShape::Passive,
            Some("dot") => LabelShape::PowerCircle,
            _ => LabelShape::None,
        };
        self.sheet.labels.push(NetLabel {
            kind,
            shape,
            text,
            graphics: Vec::new(),
            length: None,
        });
    }

    fn read_sheet_symbol(&mut self, n: &Node) {
        let (position, _) = common::at(n);
        let size = n
            .child("size")
            .map(|s| {
                Size::new(
                    mm(s.arg_f64(0).unwrap_or(0.0)),
                    mm(s.arg_f64(1).unwrap_or(0.0)),
                )
            })
            .unwrap_or_default();
        let mut name = String::new();
        let mut file_name = String::new();
        let (mut name_text, mut file_text) = (None, None);
        let mut fields = Vec::new();
        for p in n.children("property") {
            let v = p.arg_str(1).unwrap_or("");
            let t = common::text(p, v);
            match p.arg_str(0) {
                Some("Sheetname" | "Sheet name") => {
                    name = v.to_owned();
                    name_text = Some(t);
                }
                Some("Sheetfile" | "Sheet file") => {
                    file_name = v.to_owned();
                    file_text = Some(t);
                }
                _ => {
                    if t.visible && !v.is_empty() {
                        fields.push(t);
                    }
                }
            }
        }
        let pins = n
            .children("pin")
            .map(|p| {
                let shape = match p.arg_str(1) {
                    Some("input") => LabelShape::Input,
                    Some("output") => LabelShape::Output,
                    Some("bidirectional") => LabelShape::Bidirectional,
                    Some("tri_state") => LabelShape::TriState,
                    _ => LabelShape::Passive,
                };
                // KiCad gives the side of the sheet the pin sits on; the label extends inwards.
                let mut text = common::text(p, p.arg_str(0).unwrap_or(""));
                text.rotation = ecad_model::geometry::normalize_degrees(text.rotation + 180.0);
                NetLabel {
                    kind: LabelKind::SheetPin,
                    shape,
                    text,
                    graphics: Vec::new(),
                    length: None,
                }
            })
            .collect();
        if !file_name.is_empty() {
            self.children.push(file_name.clone());
        }
        // Other sheet fields are drawn as free text.
        self.sheet.texts.extend(fields);
        let fill = n
            .child("fill")
            .and_then(common::color)
            .map_or(Fill::None, Fill::Color);
        self.sheet.sheet_symbols.push(SheetSymbol {
            device_sheet: false,
            uid: n.value("uuid").map(str::to_owned),
            position,
            size,
            name,
            file_name,
            pins,
            stroke: common::stroke(n),
            fill,
            name_text,
            file_text,
        });
    }

    fn read_image(&mut self, n: &Node) {
        let (center, _) = common::at(n);
        let scale = n.number("scale").unwrap_or(1.0);
        let Some(data_node) = n.child("data") else {
            return;
        };
        let b64: String = data_node
            .items()
            .iter()
            .skip(1)
            .filter_map(Node::as_str)
            .collect();
        let Some(data) = base64_decode(&b64) else {
            self.diagnostics.push(Diagnostic::warning(
                "kicad.sch.image",
                "embedded image is not valid base64",
            ));
            return;
        };
        let (mime, px) = image_info(&data);
        // KiCad assumes 300 pixels per inch for embedded bitmaps.
        let (w, h) = px.map_or((mm(10.0), mm(10.0)), |(w, h)| {
            (
                mm(f64::from(w) / 300.0 * 25.4 * scale),
                mm(f64::from(h) / 300.0 * 25.4 * scale),
            )
        });
        self.sheet.images.push(SchImage {
            min: Point::new(center.x - w / 2, center.y - h / 2),
            max: Point::new(center.x + w / 2, center.y + h / 2),
            mime: mime.to_owned(),
            data,
        });
    }

    fn read_symbol(&mut self, n: &Node) {
        let lib_id = n.value("lib_id").unwrap_or("").to_owned();
        let lib_name = n
            .value("lib_name")
            .map_or_else(|| lib_id.clone(), str::to_owned);
        let (origin, rotation) = common::at(n);
        let mirror = n.child("mirror").and_then(|m| m.arg_str(0)).unwrap_or("");
        let xf = SymbolXform {
            origin,
            rotation,
            mirror_x: mirror == "x",
            mirror_y: mirror == "y",
        };
        let unit = n.number("unit").unwrap_or(1.0) as u32;
        let style = n
            .number("body_style")
            .or_else(|| n.number("convert"))
            .unwrap_or(1.0) as u32;
        let mut sym = SchSymbol {
            lib_id: lib_id.clone(),
            position: origin,
            rotation,
            mirror_x: xf.mirror_y,
            mirror_y: xf.mirror_x,
            unit,
            exclude_from_bom: n
                .child("in_bom")
                .is_some_and(|b| b.arg_str(0) == Some("no")),
            exclude_from_board: n
                .child("on_board")
                .is_some_and(|b| b.arg_str(0) == Some("no")),
            do_not_populate: n.flag("dnp"),
            uid: n.value("uuid").map(str::to_owned),
            ..SchSymbol::default()
        };
        if !self.lib.contains_key(lib_name.as_str()) {
            self.diagnostics.push(Diagnostic::warning(
                "kicad.sch.missing-lib-symbol",
                format!("symbol {lib_name} is not embedded in the schematic"),
            ));
        }
        self.instantiate(&lib_name, &mut sym, xf, unit, style);
        let power = self
            .lib
            .get(lib_name.as_str())
            .is_some_and(|d| d.child("power").is_some() || d.has_atom("power"));

        for p in n.children("property") {
            let (Some(k), Some(v)) = (p.arg_str(0), p.arg_str(1)) else {
                continue;
            };
            let v = common::unescape_text(v);
            match k {
                "Reference" => sym.designator.clone_from(&v),
                "Value" => sym.value.clone_from(&v),
                "Footprint" if !v.is_empty() => sym.footprint = Some(v.clone()),
                _ => {}
            }
            let mut t = common::text(p, &v);
            if t.visible && !v.is_empty() && p.child("at").is_some() {
                xf.place_field(&mut t);
                sym.fields.push(Field {
                    name: k.to_owned(),
                    text: t,
                    role: FieldRole::from_name(k),
                });
            }
            sym.properties.insert(k.to_owned(), v);
        }
        let paths: Vec<(String, String)> = n
            .child("instances")
            .into_iter()
            .flat_map(|i| i.children("project"))
            .flat_map(|p| p.children("path"))
            .filter_map(|path| {
                Some((
                    path.arg_str(0)?.to_owned(),
                    path.value("reference")?.to_owned(),
                ))
            })
            .collect();
        if !paths.is_empty() {
            self.links.instances.push((self.sheet.symbols.len(), paths));
        }
        // A power symbol names a global net through its power-input pin. Flags such as
        // PWR_FLAG have a power-output pin and name nothing.
        let power_pin = sym
            .pins
            .iter()
            .find(|p| p.electrical == ecad_model::schematic::PinElectrical::PowerIn)
            .map(|p| p.position);
        if power {
            sym.properties.insert("power".into(), "yes".into());
        }
        if power && let Some(at) = power_pin {
            let mut text = Text {
                text: sym.value.clone(),
                position: at,
                rotation: 0.0,
                style: ecad_model::geometry::TextStyle::default(),
                visible: false,
            };
            text.style.h_align = HAlign::Center;
            self.sheet.labels.push(NetLabel {
                kind: LabelKind::Power,
                shape: LabelShape::None,
                text,
                graphics: Vec::new(),
                length: None,
            });
        }
        self.sheet.symbols.push(sym);
    }

    /// Adds the body graphics and pins of library symbol `name` to `sym`.
    fn instantiate(
        &mut self,
        name: &str,
        sym: &mut SchSymbol,
        xf: SymbolXform,
        unit: u32,
        style: u32,
    ) {
        let Some(&def) = self.lib.get(name) else {
            return;
        };
        // `extends` symbols borrow their parent's drawing.
        let body = match def.value("extends").and_then(|p| self.lib.get(p)) {
            Some(&parent) => parent,
            None => def,
        };
        let pin_names = def.child("pin_names").or_else(|| body.child("pin_names"));
        let show_names = !pin_names.is_some_and(|p| p.flag("hide"));
        let name_offset = pin_names
            .and_then(|p| p.number("offset"))
            .map_or(mm(0.508), mm);
        let show_numbers = !def
            .child("pin_numbers")
            .or_else(|| body.child("pin_numbers"))
            .is_some_and(|p| p.flag("hide"));
        let units: Vec<&Node> = std::iter::once(body)
            .chain(body.children("symbol"))
            .collect();
        sym.unit_count = units
            .iter()
            .map(|u| unit_of(u.arg_str(0).unwrap_or("")).0)
            .max()
            .unwrap_or(0);
        for u in units {
            let (u_unit, u_style) = unit_of(u.arg_str(0).unwrap_or(""));
            if u_unit != 0 && u_unit != unit || u_style != 0 && u_style != style {
                continue;
            }
            for item in u.lists() {
                match item.head().unwrap_or("") {
                    "pin" => {
                        if let Some(pin) = read_pin(item, xf, show_names, show_numbers, name_offset)
                        {
                            sym.pins.push(pin);
                        }
                    }
                    "text" => {
                        let mut t = common::text(item, item.arg_str(0).unwrap_or(""));
                        t.position = xf.apply(t.position);
                        if t.visible {
                            sym.fields.push(Field {
                                name: String::new(),
                                text: t,
                                role: FieldRole::Other,
                            });
                        }
                    }
                    "symbol" | "property" | "pin_names" | "pin_numbers" => {}
                    _ => {
                        if let Some(shape) = common::shape(item) {
                            sym.graphics.push(SchGraphic {
                                shape: xf.shape(&shape),
                                stroke: common::stroke(item),
                                fill: common::sch_fill(item),
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Splits `R_1_2` into unit 1, body style 2. The library name may itself contain underscores.
fn unit_of(name: &str) -> (u32, u32) {
    let mut parts = name.rsplitn(3, '_');
    let style = parts.next().and_then(|s| s.parse().ok());
    let unit = parts.next().and_then(|s| s.parse().ok());
    match (unit, style) {
        (Some(u), Some(s)) => (u, s),
        _ => (0, 0),
    }
}

fn read_pin(
    n: &Node,
    xf: SymbolXform,
    show_names: bool,
    show_numbers: bool,
    name_offset: Coord,
) -> Option<Pin> {
    let at = n.child("at")?;
    let parsed = common::xy_at(at, 0);
    let angle = at.arg_f64(2).unwrap_or(0.0);
    let length = common::length(n, "length").unwrap_or(mm(2.54));
    // Body end in library space (Y-up), expressed in the parser's flipped frame.
    let (s, c) = angle.to_radians().sin_cos();
    let lib_pos = Point::new(parsed.x, -parsed.y);
    let lib_end = Point::from_f64(
        lib_pos.x as f64 + length as f64 * c,
        lib_pos.y as f64 + length as f64 * s,
    );
    let position = xf.apply(parsed);
    let body = xf.apply(Point::new(lib_end.x, -lib_end.y));
    let electrical = match n.arg_str(0).unwrap_or("") {
        "input" => PinElectrical::Input,
        "output" => PinElectrical::Output,
        "bidirectional" => PinElectrical::Bidirectional,
        "tri_state" => PinElectrical::TriState,
        "unspecified" => PinElectrical::Unspecified,
        "power_in" => PinElectrical::PowerIn,
        "power_out" => PinElectrical::PowerOut,
        "open_collector" => PinElectrical::OpenCollector,
        "open_emitter" => PinElectrical::OpenEmitter,
        "no_connect" => PinElectrical::NoConnect,
        "free" => PinElectrical::Free,
        _ => PinElectrical::Passive,
    };
    let decoration = match n.arg_str(1).unwrap_or("line") {
        "inverted" => PinDecoration::Inverted,
        "clock" => PinDecoration::Clock,
        "inverted_clock" => PinDecoration::InvertedClock,
        "input_low" => PinDecoration::InputLow,
        "output_low" => PinDecoration::OutputLow,
        "clock_low" | "edge_clock_high" => PinDecoration::FallingEdgeClock,
        "non_logic" => PinDecoration::NonLogic,
        _ => PinDecoration::Line,
    };
    let name_node = n.child("name");
    let number_node = n.child("number");
    let size_of = |node: Option<&Node>| node.map_or(mm(1.27), |x| common::effects(x).0.height);
    Some(Pin {
        number: number_node
            .and_then(|x| x.arg_str(0))
            .unwrap_or("")
            .to_owned(),
        name: name_node
            .and_then(|x| x.arg_str(0))
            .unwrap_or("")
            .to_owned(),
        position,
        direction: body.angle_from(position),
        length,
        electrical,
        decoration,
        hidden: n.flag("hide"),
        show_name: show_names && name_node.is_none_or(|x| common::effects(x).1),
        show_number: show_numbers && number_node.is_none_or(|x| common::effects(x).1),
        name_offset,
        name_size: size_of(name_node),
        number_size: size_of(number_node),
        color: None,
    })
}

/// Applies a KiCad 6 root `symbol_instances` list: `/<sheet uuid>…/<symbol uuid>` → reference.
fn apply_legacy_instances(schematic: &mut Schematic, list: &[LegacyInstance]) {
    for entry in list {
        let Some((prefix, uuid)) = entry.path.rsplit_once('/') else {
            continue;
        };
        let inst_path = if prefix.is_empty() {
            "/".to_owned()
        } else {
            prefix.to_owned()
        };
        let Some(inst) = schematic.instances.iter().find(|i| i.path == inst_path) else {
            continue;
        };
        let sheet = inst.sheet;
        if let Some(sym) = schematic.sheets[sheet]
            .symbols
            .iter_mut()
            .find(|s| s.uid.as_deref() == Some(uuid))
        {
            sym.instance_designators
                .insert(inst_path, entry.reference.clone());
            if sym.designator.is_empty() || sym.designator.ends_with('?') {
                set_designator(sym, &entry.reference);
            }
        }
    }
}

/// Converts a KiCad instance path (`/<root uuid>/<sheet uuid>…`) to a model instance path:
/// the root's prefix (`/` for the first root), then the sheet symbol uuids. Paths of other
/// projects (another root UUID) give `None`. When no root UUID is known, the first segment is
/// dropped unchecked.
fn model_path(kicad: &str, roots: &HashMap<String, String>) -> Option<String> {
    let mut segs = kicad.split('/').filter(|s| !s.is_empty());
    let first = segs.next();
    let prefix = if roots.is_empty() {
        "/"
    } else {
        roots.get(first?)?.as_str()
    };
    let rest: Vec<&str> = segs.collect();
    Some(join_path(prefix, &rest.join("/")))
}

fn join_path(prefix: &str, rest: &str) -> String {
    match (prefix, rest) {
        (p, "") => p.to_owned(),
        ("/", r) => format!("/{r}"),
        (p, r) => format!("{p}/{r}"),
    }
}

/// Sets each symbol's per-instance designators from the instance paths of this project, and
/// its default designator (also the drawn Reference text) from the first of them. A symbol
/// with no instance of this project keeps its `Reference` property.
fn resolve_instances(sheet: &mut Sheet, links: &Links, roots: &HashMap<String, String>) {
    for (index, paths) in &links.instances {
        let Some(sym) = sheet.symbols.get_mut(*index) else {
            continue;
        };
        let mut first = None;
        for (path, reference) in paths {
            let Some(path) = model_path(path, roots) else {
                continue;
            };
            first.get_or_insert(reference);
            sym.instance_designators.insert(path, reference.clone());
        }
        if let Some(reference) = first {
            set_designator(sym, reference);
        }
    }
}

fn set_designator(sym: &mut SchSymbol, reference: &str) {
    sym.designator = reference.to_owned();
    for f in &mut sym.fields {
        if f.role == FieldRole::Reference {
            f.text.text = reference.to_owned();
        }
    }
}

fn wire(n: &Node) -> Wire {
    Wire {
        points: common::pts(n),
        stroke: common::stroke(n),
    }
}

fn sheet_graphic_box(n: &Node) -> Option<SchGraphic> {
    let (start, end) =
        if let (Some(s), Some(e)) = (common::point(n, "start"), common::point(n, "end")) {
            (s, e)
        } else {
            let (at, _) = common::at(n);
            let size = n.child("size")?;
            (
                at,
                at + Point::new(mm(size.arg_f64(0)?), -mm(size.arg_f64(1)?)),
            )
        };
    let stroke = common::stroke(n);
    if stroke.width < 0 {
        return None;
    }
    Some(SchGraphic {
        shape: Shape::Rect {
            min: Point::new(start.x.min(end.x), start.y.min(end.y)),
            max: Point::new(start.x.max(end.x), start.y.max(end.y)),
            corner_radius: 0,
        },
        stroke: Stroke { ..stroke },
        fill: common::sch_fill(n),
    })
}

fn paper_size(p: &Node) -> Option<Size> {
    let name = p.arg_str(0)?;
    let (w, h) = match name {
        "A5" => (210.0, 148.0),
        "A4" => (297.0, 210.0),
        "A3" => (420.0, 297.0),
        "A2" => (594.0, 420.0),
        "A1" => (841.0, 594.0),
        "A0" => (1189.0, 841.0),
        "A" | "USLetter" => (279.4, 215.9),
        "B" | "USLedger" => (431.8, 279.4),
        "C" => (558.8, 431.8),
        "D" => (863.6, 558.8),
        "E" => (1117.6, 863.6),
        "USLegal" => (355.6, 215.9),
        "User" => (p.arg_f64(1)?, p.arg_f64(2)?),
        _ => return None,
    };
    let (w, h) = if p.has_atom("portrait") {
        (h, w)
    } else {
        (w, h)
    };
    Some(Size::new(mm(w), mm(h)))
}

/// Decodes standard base64, ignoring whitespace.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Guesses the MIME type and pixel size of an image from its header.
pub fn image_info(data: &[u8]) -> (&'static str, Option<(u32, u32)>) {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 24 {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return ("image/png", Some((w, h)));
    }
    if data.starts_with(&[0xFF, 0xD8]) {
        return ("image/jpeg", None);
    }
    if data.starts_with(b"BM") && data.len() >= 26 {
        let w = u32::from_le_bytes([data[18], data[19], data[20], data[21]]);
        let h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
        return ("image/bmp", Some((w, h)));
    }
    if data.starts_with(b"GIF8") && data.len() >= 10 {
        return (
            "image/gif",
            Some((
                u32::from(u16::from_le_bytes([data[6], data[7]])),
                u32::from(u16::from_le_bytes([data[8], data[9]])),
            )),
        );
    }
    ("application/octet-stream", None)
}

/// Keeps `BTreeMap` in the public API surface of this module for title blocks.
pub type TitleBlock = BTreeMap<String, String>;

#[cfg(test)]
mod tests {
    use super::*;

    fn field(rotation: f64, h: HAlign, v: VAlign) -> Text {
        let mut t = common::text(&sexpr::parse("(property \"Value\" \"1k\")").unwrap(), "1k");
        t.rotation = rotation;
        t.style.h_align = h;
        t.style.v_align = v;
        t
    }

    fn placed(xf: SymbolXform, t: &Text) -> (f64, HAlign, VAlign) {
        let mut t = t.clone();
        xf.place_field(&mut t);
        (t.rotation, t.style.h_align, t.style.v_align)
    }

    #[test]
    fn fields_follow_the_symbols_turn_and_mirror_like_kicad() {
        let left = field(0.0, HAlign::Left, VAlign::Bottom);
        let xf = |rotation, mirror_x, mirror_y| SymbolXform {
            origin: Point::ZERO,
            rotation,
            mirror_x,
            mirror_y,
        };
        assert_eq!(
            placed(xf(0.0, false, false), &left),
            (0.0, HAlign::Left, VAlign::Bottom)
        );
        // Half a turn moves the box to the other side of the anchor; the text stays upright.
        assert_eq!(
            placed(xf(180.0, false, false), &left),
            (0.0, HAlign::Right, VAlign::Top)
        );
        // A quarter turn stands the text up, reading upwards.
        assert_eq!(
            placed(xf(90.0, false, false), &left),
            (90.0, HAlign::Left, VAlign::Bottom)
        );
        assert_eq!(
            placed(xf(270.0, false, false), &left),
            (90.0, HAlign::Right, VAlign::Top)
        );
        // Mirrors flip only the side they reverse.
        assert_eq!(
            placed(xf(0.0, false, true), &left),
            (0.0, HAlign::Right, VAlign::Bottom)
        );
        assert_eq!(
            placed(xf(0.0, true, false), &left),
            (0.0, HAlign::Left, VAlign::Top)
        );
        let up = field(90.0, HAlign::Left, VAlign::Middle);
        assert_eq!(
            placed(xf(90.0, false, false), &up),
            (0.0, HAlign::Right, VAlign::Middle)
        );
    }

    const SCH: &str = r#"(kicad_sch (version 20231120) (generator "eeschema") (paper "A4")
      (lib_symbols
        (symbol "Device:R" (pin_numbers hide) (pin_names (offset 0))
          (property "Reference" "R" (at 2 0 90) (effects (font (size 1.27 1.27))))
          (symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
          (symbol "R_1_1"
            (pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
            (pin passive line (at 0 -3.81 90) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27))))))))
      (wire (pts (xy 100 46.19) (xy 100 40)) (stroke (width 0) (type default)))
      (symbol (lib_id "Device:R") (at 100 50 0) (unit 1)
        (property "Reference" "R1" (at 102 49 0) (effects (font (size 1.27 1.27)) (justify left)))
        (property "Value" "10k" (at 102 51 0) (effects (font (size 1.27 1.27)) (justify left))))
      (symbol (lib_id "Device:R") (at 120 50 90) (unit 1)
        (property "Reference" "R2" (at 120 47 0) (effects (font (size 1.27 1.27))))
        (property "Value" "1k" (at 120 53 0) (effects (font (size 1.27 1.27)))))
      (label "SIG" (at 100 40 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
      (sheet (at 150 30) (size 20 10) (property "Sheetname" "Child" (at 150 29 0) (effects (font (size 1.27 1.27))))
        (property "Sheetfile" "child.kicad_sch" (at 150 41 0) (effects (font (size 1.27 1.27))))))"#;

    #[test]
    fn symbol_pins_land_in_sheet_coordinates() {
        let mut d = Vec::new();
        let s = read_schematic_sheet("root.kicad_sch", SCH, &mut d).unwrap();
        assert_eq!(s.children, vec!["child.kicad_sch".to_owned()]);
        let sheet = s.sheet;
        assert_eq!(sheet.paper, Some(Size::new(mm(297.0), mm(210.0))));
        let r1 = &sheet.symbols[0];
        assert_eq!(r1.designator, "R1");
        // Pin 1 sits 3.81 mm above the origin on screen, which is Y-down 46.19.
        let p1 = r1.pins.iter().find(|p| p.number == "1").unwrap();
        assert_eq!(p1.position, Point::from_mm(100.0, -46.19));
        assert!((p1.direction - 270.0).abs() < 1e-6);
        assert!(!p1.show_number);
        assert!(sheet.wires[0].points.contains(&p1.position));
        // R2 is turned 90° CCW: pin 1 now points left.
        let r2 = &sheet.symbols[1];
        let p1 = r2.pins.iter().find(|p| p.number == "1").unwrap();
        assert_eq!(p1.position, Point::from_mm(116.19, -50.0));
        assert_eq!(r1.graphics.len(), 1);
        assert_eq!(sheet.labels[0].text.text, "SIG");
    }

    #[test]
    fn unit_names() {
        assert_eq!(unit_of("Device:R_1_1"), (1, 1));
        assert_eq!(unit_of("My_Part_2_0"), (2, 0));
        assert_eq!(unit_of("R"), (0, 0));
    }

    #[test]
    fn base64_round_trip() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    }
}
