//! Reads `.kicad_sch` schematics and `.kicad_sym` symbol libraries.
//!
//! KiCad stores sheets Y-down but library symbols Y-up; both end up Y-up in the model. Symbol
//! bodies, pins and fields are transformed into sheet coordinates here, so viewers only draw.
//!
//! [`read_schematic`] follows child sheets on disk and [`read_schematic_with`] asks a function for
//! them. Both read each file once and list its placements in `Schematic::instances`.
//! [`read_schematic_sheet`] reads one file and names its children. [`read_symbol_library`] fills
//! `Design::symbols`. [`image_info`] tells the size of an image embedded in a sheet.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use ecad_model::files::SourceFiles;
use ecad_model::geometry::{
    BBox, Contour, Coord, Dash, Fill, HAlign, Point, Polygon, Shape, Size, Stroke, Text, TextStyle,
    VAlign, mm, normalize_degrees,
};
use ecad_model::schematic::{
    BoxMargins, CustomProperties, Field, FieldRole, Junction, LabelKind, LabelShape, NetLabel,
    PartStates, Pin, PinDecoration, PinElectrical, PinStack, SchArea, SchAreaKind, SchGraphic,
    SchHyperlink, SchImage, SchSymbol, SchTextBox, Sheet, SheetInstance, SheetSymbol, StackDisplay,
    UnitBody, Wire,
};
use ecad_model::{AlternatePart, Design, Diagnostic, Schematic, SourceFormat, Variant};

use crate::Error;
use crate::common;
use crate::faults::{self, Fault};
use crate::notes::{self, Notes};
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
    /// For each placed symbol (index into `Sheet::symbols`): its instances as written.
    instances: Vec<(usize, Vec<RawInstance>)>,
    /// KiCad 6 root `symbol_instances`: `/<sheet uuid>…/<symbol uuid>` paths without the root.
    legacy: Vec<LegacyInstance>,
    /// Items the model cannot carry, counted by diagnostic code and kind.
    notes: Notes,
    /// For each sheet symbol (index into `Sheet::sheet_symbols`): its `(KiCad parent path,
    /// page)`s.
    pages: Vec<(usize, Vec<(String, String)>)>,
    /// For each sheet symbol (index into `Sheet::sheet_symbols`): its own fitting states and
    /// its variant data per KiCad parent path.
    sheet_states: Vec<(usize, SheetState)>,
    /// The root's `sheet_instances`: `(path, page)`, paths without the root UUID.
    sheet_pages: Vec<(String, String)>,
    /// Power symbols and the label each emitted: `(symbol index, label index)`.
    power_labels: Vec<(usize, usize)>,
    /// Legacy power symbols whose value KiCad replaces by their hidden pin's name; instance
    /// data does not change their value.
    fixed_power: HashSet<usize>,
}

/// One entry of a KiCad 6 root `symbol_instances` list.
#[derive(Debug, Clone, Default)]
struct LegacyInstance {
    path: String,
    reference: String,
    unit: Option<u32>,
    value: String,
    footprint: String,
}

/// One `(path …)` of a placed symbol's `(instances (project …))`, as written.
#[derive(Debug, Clone, Default)]
struct RawInstance {
    /// KiCad path: root UUID, then sheet UUIDs.
    path: String,
    reference: Option<String>,
    unit: Option<u32>,
    variants: Vec<RawVariant>,
}

/// One `(variant …)` of a symbol or sheet instance: what it changes, as KiCad reads it.
#[derive(Debug, Clone, Default)]
struct RawVariant {
    name: String,
    dnp: Option<bool>,
    exclude_from_bom: Option<bool>,
    exclude_from_board: Option<bool>,
    exclude_from_simulation: Option<bool>,
    fields: BTreeMap<String, String>,
    /// `symbol_override`: the library symbol fitted instead.
    symbol: Option<String>,
}

/// What an item is left out of: `[dnp, excluded from BOM, excluded from board, excluded from simulation]`.
type Exclusions = [bool; 4];

/// A sheet symbol's fitting states, which apply to everything below it, and its variant data
/// by KiCad parent path.
#[derive(Debug, Clone, Default)]
struct SheetState {
    dnp: bool,
    exclude_from_bom: bool,
    exclude_from_board: bool,
    exclude_from_simulation: bool,
    variants: Vec<(String, Vec<RawVariant>)>,
}

/// A top-level sheet of a project: its file (relative to the project folder), the root UUID
/// its instance paths start with when the project names one, and its display name.
#[derive(Debug, Clone, Default)]
pub(crate) struct RootSheet {
    pub(crate) file: String,
    pub(crate) uuid: Option<String>,
    pub(crate) name: Option<String>,
}

/// What a project adds to the text of its sheets: its name and its text variables.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectText {
    pub(crate) name: Option<String>,
    pub(crate) variables: BTreeMap<String, String>,
    /// The project's variants in order: name and description.
    pub(crate) variants: Vec<Variant>,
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
    let mut read = read_sheet_raw(file_name, text, diagnostics, &HashMap::new(), &mut 0)?;
    let roots = root_map(&[(read.uuid.clone(), "/".to_owned())]);
    resolve_instances(&mut read.sheet, &read.links, &roots, |_| true);
    let instance = SheetInstance {
        path: "/".to_owned(),
        ..SheetInstance::default()
    };
    apply_legacy_instances(
        std::slice::from_mut(&mut read.sheet),
        &[instance],
        std::slice::from_ref(&read.links),
    );
    std::mem::take(&mut read.links.notes).report(SKIPPED, file_name, diagnostics);
    Ok(read)
}

/// Reads one sheet file. `legacy_units` holds, by symbol uuid, the units that KiCad 6 root
/// `symbol_instances` lists already read give its symbols. `placed` counts the body items of all
/// sheets, against [`MAX_PLACED_ITEMS`].
fn read_sheet_raw(
    file_name: &str,
    text: &str,
    diagnostics: &mut Vec<Diagnostic>,
    legacy_units: &HashMap<String, BTreeSet<u32>>,
    placed: &mut usize,
) -> Result<SheetRead, Error> {
    let first = diagnostics.len();
    let mut root = sexpr::parse_file(file_name, text, TRAILING, diagnostics)?;
    if !root.is("kicad_sch") {
        return Err(Error::NotKicad {
            expected: "kicad_sch",
            found: root.head().unwrap_or("").to_owned(),
        });
    }
    if text.contains("{slash}") {
        normalize_ids(&mut root);
    }
    let lib = SymbolLibrary::index(root.child("lib_symbols"), diagnostics);
    let legacy = legacy_instances(&root);
    // Most child sheets have no instance list of their own. Reuse the root's index
    // instead of cloning every symbol UUID and unit set for every child file.
    let mut units = std::borrow::Cow::Borrowed(legacy_units);
    if !legacy.is_empty() {
        add_legacy_units(units.to_mut(), &legacy);
    }
    let mut reader = SheetReader {
        lib,
        diagnostics,
        sheet: Sheet::default(),
        children: Vec::new(),
        links: Links {
            legacy,
            ..Links::default()
        },
        version: file_version(&root),
        legacy_units: units,
        expanded: 0,
        placed,
        unit_one_overrides: unit_one_overrides(&root),
        symbol: String::new(),
    };
    reader.sheet.file_name = file_name.to_owned();
    reader.sheet.name = file_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(file_name)
        .trim_end_matches(".kicad_sch")
        .to_owned();
    reader.read(&root);
    if let Some(si) = root.child("sheet_instances") {
        reader.links.sheet_pages = si
            .children("path")
            .filter_map(|p| Some((p.arg_str(0)?.to_owned(), p.value("page")?.to_owned())))
            .collect();
    }
    reader.links.notes.locate(text);
    notes::in_file(
        file_name,
        reader.diagnostics.get_mut(first..).unwrap_or_default(),
    );
    Ok(SheetRead {
        sheet: reader.sheet,
        children: reader.children,
        uuid: root.value("uuid").map(str::to_owned),
        version: root.value("version").map(str::to_owned),
        generator: root.value("generator").map(str::to_owned),
        links: reader.links,
    })
}

/// The KiCad 6 root `symbol_instances` list of a file.
fn legacy_instances(root: &Node) -> Vec<LegacyInstance> {
    let version = file_version(root);
    root.child("symbol_instances")
        .into_iter()
        .flat_map(|si| si.children("path"))
        .filter_map(|p| {
            Some(LegacyInstance {
                path: p.arg_str(0)?.to_owned(),
                reference: common::unescape_text(p.value("reference")?),
                unit: p.number("unit").filter(|u| *u >= 1.0).map(|u| u as u32),
                // These lists predate format 20250318: `~` means "empty" (KiCad applies only
                // non-empty instance values).
                value: legacy_empty(
                    p.value("value")
                        .map(|v| new_overbars(v, version))
                        .as_deref(),
                ),
                footprint: legacy_empty(p.value("footprint")),
            })
        })
        .collect()
}

/// A KiCad 6 instance value: `~` and a missing value are empty.
fn legacy_empty(value: Option<&str>) -> String {
    match value {
        None | Some("~") => String::new(),
        Some(v) => common::unescape_text(v),
    }
}

/// Adds the units of `legacy` to `units`, by symbol uuid (the path's last segment).
fn add_legacy_units(units: &mut HashMap<String, BTreeSet<u32>>, legacy: &[LegacyInstance]) {
    for entry in legacy {
        if let (Some(unit), Some((_, uuid))) = (entry.unit, entry.path.rsplit_once('/')) {
            units.entry(uuid.to_owned()).or_default().insert(unit);
        }
    }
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

fn read_schematic_dyn(
    root_name: &str,
    root_text: &str,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<Design, Error> {
    let root = normalize_path(root_name);
    read_loaded(root_name, &mut |name| {
        Ok(if name == root {
            Some(root_text.to_owned())
        } else {
            load(name)
        })
    })
}

/// Reads the schematic whose root is the file `root_name`.
fn read_loaded(
    root_name: &str,
    load: &mut dyn FnMut(&str) -> std::io::Result<Option<String>>,
) -> Result<Design, Error> {
    let mut files = crate::SheetLoader::new(load);
    let roots = [RootSheet {
        file: root_name.to_owned(),
        ..RootSheet::default()
    }];
    let project = ProjectText::default();
    let read = read_hierarchy(root_name, &roots, &project, true, &mut |name| {
        files.load(name)
    });
    if let Some((file, e)) = files.root_error.take() {
        return Err(Error::Io(file, e));
    }
    let mut design = read?;
    files.correct(&mut design.diagnostics);
    Ok(design)
}

/// Reads the sheets of `roots` and, when `follow` is set, every sheet below them, then builds
/// the instances and resolves per-instance data against the roots' UUIDs.
///
/// Fails with the first root's error when it cannot be read; a missing first root is reported
/// as [`Error::Io`] with [`std::io::ErrorKind::NotFound`].
pub(crate) fn read_hierarchy(
    design_name: &str,
    roots: &[RootSheet],
    project: &ProjectText,
    follow: bool,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<Design, Error> {
    let mut design = Design::new(SourceFormat::KiCad, design_name);
    let mut reads: Vec<SheetRead> = Vec::new();
    let mut root_ids: Vec<(Option<String>, String)> = Vec::new();
    // Index into `reads` of each root, with its instance path prefix.
    let mut root_reads: Vec<(usize, String)> = Vec::new();
    let mut files = SheetFiles::default();
    let folder = folder_of(design_name);
    let mut placed = 0;
    // Units that KiCad 6 root instance lists give symbols in the sheets below them.
    let mut legacy_units: HashMap<String, BTreeSet<u32>> = HashMap::new();
    for root in roots {
        let file = normalize_path(&root.file);
        let text = match files.open(&file, load) {
            SheetFile::New(text) => text,
            SheetFile::Known => continue,
            SheetFile::Missing => {
                design.diagnostics.push(
                    Diagnostic::warning(
                        crate::MISSING_ROOT,
                        format!("top-level sheet {file} not found"),
                    )
                    .in_file(file),
                );
                continue;
            }
        };
        let mut read = match read_sheet_raw(
            &file,
            &text,
            &mut design.diagnostics,
            &legacy_units,
            &mut placed,
        ) {
            Ok(read) => read,
            Err(e) if reads.is_empty() => return Err(e),
            Err(e) => {
                design.diagnostics.push(unreadable_sheet(&file, &text, &e));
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
        add_legacy_units(&mut legacy_units, &read.links.legacy);
        root_reads.push((reads.len(), prefix.clone()));
        root_ids.push((uuid, prefix));
        let mut queue = vec![read];
        while let Some(mut read) = queue.pop() {
            let dir = parent_dir(&read.sheet.file_name).to_owned();
            let mut children = Vec::new();
            for ss in &mut read.sheet.sheet_symbols {
                if ss.file_name.is_empty() {
                    continue;
                }
                ss.file_name = resolve_path(&folder, &dir, &ss.file_name);
                children.push(ss.file_name.clone());
            }
            reads.push(read);
            if !follow {
                continue;
            }
            for child in children {
                match files.open(&child, load) {
                    SheetFile::Known => {}
                    SheetFile::New(text) => {
                        match read_sheet_raw(
                            &child,
                            &text,
                            &mut design.diagnostics,
                            &legacy_units,
                            &mut placed,
                        ) {
                            Ok(read) => queue.push(read),
                            Err(e) => {
                                design.diagnostics.push(unreadable_sheet(&child, &text, &e));
                            }
                        }
                    }
                    SheetFile::Missing => design.diagnostics.push(missing_sheet(&child)),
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
    let mut links = Vec::with_capacity(reads.len());
    let mut sheets = Vec::with_capacity(reads.len());
    for read in reads {
        sheets.push(read.sheet);
        links.push(read.links);
    }
    files.settle(&mut sheets, &mut design.diagnostics);
    let mut schematic = Schematic {
        sheets,
        ..Schematic::default()
    };
    // All sheet references are already relative to the same root. Falling
    // back to a basename can substitute a different sheet for a missing one.
    let complete = match schematic.try_build_instances_by_path() {
        Ok(()) => follow,
        Err(error) => {
            design.diagnostics.push(Diagnostic::error(
                "kicad.sch.instance-limit",
                error.to_string(),
            ));
            false
        }
    };
    if complete {
        report_cycles(&schematic, &mut design.diagnostics);
    }
    // The model keeps instance paths unique, so the path of a further root can differ from the
    // prefix predicted by its name. A root that another sheet places has no root instance.
    let mut root_paths: Vec<Option<&str>> = vec![None; schematic.sheets.len()];
    for inst in schematic.instances.iter().filter(|i| i.parent.is_none()) {
        root_paths[inst.sheet].get_or_insert(&inst.path);
    }
    for ((read, prefix), (_, known)) in root_reads.iter_mut().zip(&mut root_ids) {
        if let Some(path) = root_paths[*read] {
            path.clone_into(prefix);
            path.clone_into(known);
        }
    }
    root_reads.retain(|(read, _)| root_paths[*read].is_some());
    let roots = root_map(&root_ids);
    // A sheet file may retain references for placements since removed from this project.
    // Only a fully expanded hierarchy can distinguish those from unseen placements.
    let placements: HashMap<_, _> = schematic
        .instances
        .iter()
        .enumerate()
        .map(|(i, inst)| ((inst.sheet, inst.path.as_str()), i))
        .collect();
    for (i, (sheet, link)) in schematic.sheets.iter_mut().zip(&links).enumerate() {
        resolve_instances(sheet, link, &roots, |path| {
            !complete || placements.contains_key(&(i, path))
        });
    }
    apply_legacy_instances(&mut schematic.sheets, &schematic.instances, &links);
    design.variants = read_variants(&schematic, &links, &roots, &placements, &project.variants);
    number_pages(&mut schematic, &links, &roots, &root_reads);
    propagate_sheet_states(&mut schematic, &links);
    let project_name = project.name.clone().unwrap_or_else(|| {
        let base = design_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(design_name);
        base.rsplit_once('.')
            .map_or(base, |(stem, _)| stem)
            .to_owned()
    });
    expand_text_variables(
        &mut schematic,
        &project_name,
        &project.variables,
        &mut links,
    );
    for (sheet, link) in schematic.sheets.iter().zip(links) {
        link.notes
            .report(SKIPPED, &sheet.file_name, &mut design.diagnostics);
    }
    design.schematic = Some(schematic);
    Ok(design)
}

/// The sheet files a hierarchy has asked for. Names that differ only in case are one file on
/// some disks and two on others, so what the loader gives for each decides.
#[derive(Default)]
struct SheetFiles {
    /// Every name asked for, exactly as resolved.
    seen: HashSet<String>,
    /// By lower-case name, the files read: a hash of the text and the name first used for it.
    read: HashMap<String, Vec<(u64, String)>>,
    /// Further spellings of files already read, each with the name first used.
    aliases: HashMap<String, String>,
    /// Names without a file of their own that match a file read but for case.
    loose: Vec<String>,
}

/// What [`SheetFiles::open`] found.
enum SheetFile<T> {
    /// The content of a file not read before.
    New(T),
    /// A file asked for before, perhaps in another spelling.
    Known,
    Missing,
}

impl SheetFiles {
    fn open<T: std::hash::Hash>(
        &mut self,
        name: &str,
        load: &mut dyn FnMut(&str) -> Option<T>,
    ) -> SheetFile<T> {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        if !self.seen.insert(name.to_owned()) {
            return SheetFile::Known;
        }
        let read = self.read.entry(name.to_ascii_lowercase()).or_default();
        let Some(text) = load(name) else {
            if read.is_empty() {
                return SheetFile::Missing;
            }
            self.loose.push(name.to_owned());
            return SheetFile::Known;
        };
        let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(&text);
        if let Some((_, first)) = read.iter().find(|(h, _)| *h == hash) {
            self.aliases.insert(name.to_owned(), first.clone());
            return SheetFile::Known;
        }
        read.push((hash, name.to_owned()));
        SheetFile::New(text)
    }

    /// Once every file is read: where several sheets differ only in case, sheet symbols get the
    /// name their file was read by, and names that match none exactly are missing. Elsewhere
    /// the names stay as written, since the model matches them whatever their case.
    fn settle(self, sheets: &mut [Sheet], diagnostics: &mut Vec<Diagnostic>) {
        let several = |name: &str| {
            let read = self.read.get(&name.to_ascii_lowercase());
            read.is_some_and(|r| r.len() > 1)
        };
        for symbol in sheets.iter_mut().flat_map(|s| &mut s.sheet_symbols) {
            if let Some(first) = self.aliases.get(&symbol.file_name)
                && several(first)
            {
                symbol.file_name.clone_from(first);
            }
        }
        for name in self.loose.iter().filter(|n| several(n)) {
            diagnostics.push(missing_sheet(name));
        }
    }
}

/// Reports the sheet symbols that place a sheet inside itself: their file was read, but the
/// expanded hierarchy has nothing below them.
fn report_cycles(schematic: &Schematic, diagnostics: &mut Vec<Diagnostic>) {
    let fold = |name: &str| name.to_ascii_lowercase();
    let exact: HashSet<&str> = schematic
        .sheets
        .iter()
        .map(|s| s.file_name.as_str())
        .collect();
    // Case does not matter where one sheet only fits, as in the model.
    let mut folded: HashMap<String, usize> = HashMap::new();
    for name in &exact {
        *folded.entry(fold(name)).or_default() += 1;
    }
    let read = |name: &str| {
        !name.is_empty() && (exact.contains(name) || folded.get(&fold(name)) == Some(&1))
    };
    let symbols: Vec<Vec<usize>> = schematic
        .sheets
        .iter()
        .map(|s| {
            let symbols = s.sheet_symbols.iter().enumerate();
            let symbols = symbols.filter(|(_, symbol)| read(&symbol.file_name));
            symbols.map(|(i, _)| i).collect()
        })
        .collect();
    let placed: HashSet<(usize, usize)> = schematic
        .instances
        .iter()
        .filter_map(|i| i.parent.zip(i.symbol))
        .collect();
    let mut reported = HashSet::new();
    for (index, inst) in schematic.instances.iter().enumerate() {
        for &symbol in &symbols[inst.sheet] {
            if placed.contains(&(index, symbol)) || !reported.insert((inst.sheet, symbol)) {
                continue;
            }
            let sheet = &schematic.sheets[inst.sheet];
            let symbol = &sheet.sheet_symbols[symbol];
            diagnostics.push(
                Diagnostic::warning(
                    "kicad.sch.sheet-cycle",
                    format!(
                        "sheet {} in {} places {}, which contains it; left out there",
                        symbol.name, sheet.file_name, symbol.file_name
                    ),
                )
                .in_file(sheet.file_name.as_str())
                .about(symbol.name.as_str()),
            );
        }
    }
}

/// Diagnostic code for a child sheet that is not there.
pub(crate) const MISSING_SHEET: &str = "kicad.sch.missing-sheet";

fn missing_sheet(name: &str) -> Diagnostic {
    Diagnostic::warning(MISSING_SHEET, format!("child sheet {name} not found")).in_file(name)
}

fn unreadable_sheet(file: &str, text: &str, error: &Error) -> Diagnostic {
    let note = Diagnostic::error(crate::UNREADABLE_SHEET, format!("{file}: {error}")).in_file(file);
    match error {
        Error::Syntax(e) => note.on_line(sexpr::line_at(text, e.offset)),
        Error::NotKicad { .. } | Error::Io(..) => note,
    }
}

/// Root UUID → model path prefix (`/` for the first root, for further top-level sheets the path
/// of their instance).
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

/// Resolves `name`, written in a sheet stored in folder `dir`, to a root-relative path. `project` is the
/// folder that `${KIPRJMOD}` names.
pub(crate) fn resolve_path(project: &str, dir: &str, name: &str) -> String {
    let name = name.replace('\\', "/");
    let (dir, name) = match name.strip_prefix("${KIPRJMOD}/") {
        Some(rest) => (project, rest),
        None => (dir, name.as_str()),
    };
    let absolute = name.starts_with('/') || name.as_bytes().get(1) == Some(&b':');
    if absolute || dir.is_empty() {
        normalize_path(name)
    } else {
        normalize_path(&format!("{dir}/{name}"))
    }
}

/// Removes `.` segments and folds `name/..` pairs; leading `..` segments stay.
pub(crate) fn normalize_path(path: &str) -> String {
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

/// The folder of a design named `name`, from which its sheets are resolved.
pub(crate) fn folder_of(name: &str) -> String {
    parent_dir(&normalize_path(name)).to_owned()
}

/// Adds the files of `roots` and of all sheets below them to `out`, each once, by the rules of
/// [`read_hierarchy`]. `children` gives the files that a sheet names. Two names that differ only in case are one
/// file when both name the same sheets.
pub(crate) fn sheet_paths(
    folder: &str,
    roots: &[RootSheet],
    children: &mut dyn FnMut(&str) -> Option<Vec<String>>,
    out: &mut crate::ProjectFiles,
) {
    let mut files = SheetFiles::default();
    let roots = roots.iter().rev().map(|r| normalize_path(&r.file));
    let mut queue: Vec<String> = roots.collect();
    while let Some(file) = queue.pop() {
        // As in `SheetLoader`: a source that answers by the file's name alone has no end.
        if out.sheets.len() >= crate::MAX_SHEET_FILES
            || file.split('/').count() > crate::MAX_SHEET_FOLDERS
        {
            continue;
        }
        match files.open(&file, children) {
            SheetFile::Known => {}
            SheetFile::Missing => out.missing.push(file),
            SheetFile::New(names) => {
                let dir = parent_dir(&file);
                let names = names.iter().rev().filter(|n| !n.is_empty());
                queue.extend(names.map(|name| resolve_path(folder, dir, name)));
                out.sheets.push(file);
            }
        }
    }
}

/// The files of the sheets that the `.kicad_sch` file `text` places, as it names them: from its own folder,
/// or with `${KIPRJMOD}`. Nothing for another file or one that is not well-formed.
///
/// ```
/// let text = r#"(kicad_sch (sheet (property "Sheetname" "Power") (property "Sheetfile" "sub/power.kicad_sch")))"#;
/// assert_eq!(kicad_tools::sch::sheet_files(text), ["sub/power.kicad_sch"]);
/// ```
pub fn sheet_files(text: &str) -> Vec<String> {
    let names = sheet_names(text).unwrap_or_default().into_iter();
    names
        .map(|(_, name)| name)
        .filter(|name| !name.is_empty())
        .collect()
}

/// The names of the sheets below a `.kicad_sch`, with the places of their quoted texts. `None` when it
/// is no such file.
pub(crate) fn sheet_names(text: &str) -> Option<Vec<(std::ops::Range<usize>, String)>> {
    if sexpr::root_keyword(text) != "kicad_sch" {
        return None;
    }
    let mut out = Vec::new();
    for (sheet, _) in sexpr::root_lists(text)
        .ok()?
        .lists
        .iter()
        .filter(|(_, n)| n.is("sheet"))
    {
        for (field, node) in sexpr::root_lists(&text[sheet.clone()]).ok()?.lists {
            let name = node.arg_str(0);
            if !node.is("property") || !matches!(name, Some("Sheetfile" | "Sheet file")) {
                continue;
            }
            let start = sheet.start + field.start;
            let atoms = sexpr::root_lists(&text[start..sheet.start + field.end])
                .ok()?
                .atoms;
            if let (Some(file), Some((range, _))) = (node.arg_str(1), atoms.get(2)) {
                out.push((start + range.start..start + range.end, file.to_owned()));
            }
        }
    }
    Some(out)
}

/// Reads a hierarchical schematic from disk, following child sheets.
///
/// # Errors
///
/// Fails when the root file cannot be read or is not a KiCad schematic.
///
/// # Examples
///
/// ```
/// let design = kicad_tools::read_schematic("docs/samples/sensor-module.kicad_sch".as_ref())?;
/// let schematic = design.schematic.expect("a schematic");
/// assert_eq!(schematic.instances.len(), 1);
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_schematic(path: &Path) -> Result<Design, Error> {
    let (mut folder, name) = crate::folder_and_name(path);
    read_from(&name, &mut folder).map_err(|e| crate::with_full_path(path, e))
}

pub(crate) fn read_from(name: &str, files: &mut dyn SourceFiles) -> Result<Design, Error> {
    let mut decoder = crate::project::Decoder::default();
    let mut design = read_loaded(name, &mut |file| {
        let bytes = files.read(file)?;
        Ok(bytes.map(|bytes| decoder.owned(file, bytes)))
    })?;
    decoder.report(&mut design.diagnostics);
    Ok(design)
}

/// Reads a `.kicad_sym` library. Each symbol is placed at the origin with unit 1, its
/// other units in `other_units`; its properties become fields at their library positions.
///
/// # Errors
///
/// Fails when the text is not a KiCad symbol library.
///
/// # Examples
///
/// ```
/// let path = "docs/samples/parts.kicad_sym";
/// let design = kicad_tools::read_symbol_library(path, &std::fs::read_to_string(path)?)?;
/// for symbol in &design.symbols {
///     println!("{}: {} pins", symbol.lib_id, symbol.pins.len());
/// }
/// # assert_eq!(design.symbols.len(), 7);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_symbol_library(file_name: &str, text: &str) -> Result<Design, Error> {
    let mut design = Design::new(SourceFormat::KiCad, file_name);
    let mut root = sexpr::parse_file(file_name, text, TRAILING, &mut design.diagnostics)?;
    if !root.is("kicad_symbol_lib") {
        return Err(Error::NotKicad {
            expected: "kicad_symbol_lib",
            found: root.head().unwrap_or("").to_owned(),
        });
    }
    if text.contains("{slash}") {
        normalize_ids(&mut root);
    }
    design.source.version = root.value("version").map(str::to_owned);
    design.source.generator = root.value("generator").map(str::to_owned);
    let mut lib = SymbolLibrary::index(Some(&root), &mut design.diagnostics);
    let names = std::mem::take(&mut lib.names);
    let mut placed = 0;
    let mut reader = SheetReader {
        lib,
        diagnostics: &mut design.diagnostics,
        sheet: Sheet::default(),
        children: Vec::new(),
        links: Links::default(),
        version: file_version(&root),
        legacy_units: std::borrow::Cow::Owned(HashMap::new()),
        expanded: 0,
        placed: &mut placed,
        unit_one_overrides: HashMap::new(),
        symbol: String::new(),
    };
    let mut symbols = Vec::new();
    for name in names {
        // A derived symbol is a full copy of its parent, so a small file can describe a huge
        // library. Past the budget a symbol keeps its own fields only.
        let full = reader.expanded < MAX_EXPANDED_ITEMS;
        let Some(node) = reader.lib.node(name) else {
            continue;
        };
        name.clone_into(&mut reader.symbol);
        reader.check(node);
        reader.note_settings(node);
        let def = if full {
            reader.lib.resolve(name, reader.diagnostics)
        } else {
            reader.note(UNSUPPORTED, LIBRARY_BUDGET, node);
            reader.lib.own(name).map(Rc::new)
        };
        let Some(def) = def else {
            continue;
        };
        let mut sym = SchSymbol {
            lib_id: name.to_owned(),
            unit: 1,
            unit_count: def.unit_count,
            power: def.power.is_some(),
            exclude_from_bom: def.exclude_from_bom,
            exclude_from_board: def.exclude_from_board,
            custom: with_library(BTreeMap::new(), &def.custom),
            ..SchSymbol::default()
        };
        let xf = SymbolXform::default();
        let selection = PinSelection::default();
        if full {
            reader.instantiate(&def, &mut sym, xf, 1, 1, &selection);
            reader.charge(&sym.graphics, &sym.pins);
            reader.expanded += sym.text_boxes.len();
            let units = def.units.iter().map(|&(_, (unit, _))| unit);
            let units: BTreeSet<u32> = units.filter(|&u| u > 1).collect();
            if !reader.add_other_units(&def, &mut sym, xf, &units, 1, &selection) {
                reader.note(UNSUPPORTED, EXPANSION_BUDGET, node);
            }
        }
        // Properties of the symbol, then those it inherits from its parents.
        for &p in def.properties.iter() {
            let Some((private, key, value)) = reader.property(p) else {
                continue;
            };
            let mut t = field_text(p, &value, reader.version);
            t.position = xf.apply(t.position);
            t.visible &= !private;
            xf.place_field(&mut t);
            apply_property(&mut sym, key, &value);
            sym.fields.push(Field {
                name: key.to_owned(),
                text: t,
                role: FieldRole::from_name(key),
                show_name: p.flag("show_name"),
            });
        }
        reader.expanded += custom_items(sym.custom.as_deref());
        for f in &sym.fields {
            reader.expanded += 1 + text_items(&f.text.text);
        }
        symbols.push(sym);
    }
    let unmerged = reader.lib.unmerged;
    let mut notes = std::mem::take(&mut reader.links.notes);
    if unmerged > 0 {
        notes.add(UNSUPPORTED, INHERITANCE_BUDGET, unmerged, None, || None);
    }
    notes.locate(text);
    notes.report(SKIPPED, file_name, &mut design.diagnostics);
    notes::in_file(file_name, &mut design.diagnostics);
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

mod library;
mod simulation;
use library::{SymbolDefinition, SymbolLibrary};
pub(crate) use library::{normalize_definition, normalize_ids, property_parts};
pub use simulation::simulation;

/// Reads one sheet. Library symbols are looked up in the parsed file, not copied.
struct SheetReader<'d, 's> {
    lib: SymbolLibrary<'s>,
    diagnostics: &'d mut Vec<Diagnostic>,
    sheet: Sheet,
    children: Vec<String>,
    links: Links,
    /// The file-format version; [`LATEST`] when the file names none.
    version: u32,
    /// Units that KiCad 6 root instance lists give symbols, by symbol uuid.
    legacy_units: std::borrow::Cow<'d, HashMap<String, BTreeSet<u32>>>,
    /// Pins and unit-body items made so far from this file, against
    /// [`MAX_EXPANDED_ITEMS`].
    expanded: usize,
    /// Body items of the symbols placed so far in all sheets, against [`MAX_PLACED_ITEMS`].
    placed: &'d mut usize,
    /// The `pin_map_override` of each unit-1 placement on this sheet, by reference, for the
    /// other units that delegate to it.
    unit_one_overrides: HashMap<&'s str, &'s Node<'s>>,
    /// The name of the symbol being read, for the notes: its reference on a sheet.
    symbol: String,
}

/// Head keywords of a sheet that carry nothing to draw or connect.
const SHEET_METADATA: &[&str] = &[
    "version",
    "generator",
    "generator_version",
    "host",
    "uuid",
    "paper",
    "page",
    "title_block",
    "lib_symbols",
    "sheet_instances",
    "symbol_instances",
    "embedded_fonts",
    "embedded_files",
    "group",
];

impl<'s> SheetReader<'_, 's> {
    /// Counts one item the model cannot carry; reported once per kind at the end.
    fn note(&mut self, code: &'static str, what: &str, node: &Node) {
        let symbol = self.symbol.as_str();
        self.links.notes.add(code, what, 1, Some(node), || {
            (!symbol.is_empty()).then(|| symbol.to_owned())
        });
    }

    /// Notes what a library symbol has that [`SchSymbol`] has no place for.
    fn note_settings(&mut self, symbol: &Node) {
        let item = symbol.arg_str(0).unwrap_or("");
        for unit in symbol.children("symbol") {
            let (_, style) = sub_symbol_unit(unit.arg_str(0).unwrap_or(""), item);
            if style > 1 {
                self.note(UNSUPPORTED, "body style after the first (not kept)", unit);
            }
            for pin in unit.children("pin") {
                if let Some(other) = pin.child("alternate") {
                    let what = "pin with alternate functions (not kept)";
                    self.note(UNSUPPORTED, what, other);
                }
            }
        }
        if let Some(maps) = symbol.child("pin_maps") {
            self.note(UNSUPPORTED, "pin maps of a symbol (not kept)", maps);
        }
    }

    /// Notes the values in `node` that are no KiCad values.
    fn check(&mut self, node: &Node) {
        faults::find(node, &mut |fault, what, node| {
            let code = match fault {
                Fault::Number => INVALID_NUMBER,
                Fault::Value => UNKNOWN_VALUE,
            };
            self.note(code, what, node);
        });
    }

    fn read(&mut self, root: &Node) {
        if let Some(p) = root.child("paper") {
            self.sheet.paper = paper_size(p);
            if self.sheet.paper.is_none() && p.arg_str(0) == Some("User") {
                self.note(
                    UNSUPPORTED,
                    "page size that is missing or not positive (ignored)",
                    p,
                );
            }
            if let Some(size) = self.sheet.paper {
                self.sheet.paper_origin = Point::new(0, -size.height);
            }
        }
        if let Some(tb) = root.child("title_block") {
            self.sheet.title_block.extend(common::title_block(tb));
        }
        // Rule areas with fitting flags, applied once every symbol and sheet is read.
        let mut rule_areas: Vec<(Vec<Point>, Exclusions)> = Vec::new();
        for symbol in root.child("lib_symbols").into_iter().flat_map(Node::lists) {
            self.symbol.push_str(symbol.arg_str(0).unwrap_or(""));
            self.check(symbol);
            self.symbol.clear();
        }
        for n in root.lists() {
            if n.is("symbol") {
                let mut fields = n.children("property").filter_map(property_parts);
                let reference = fields.find(|(_, key, _)| *key == "Reference");
                self.symbol.push_str(reference.map_or("", |(_, _, v)| v));
            }
            if !n.is("lib_symbols") {
                self.check(n);
            }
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
                    let mut t = sheet_text(n, self.version);
                    // KiCad keeps free text upright: 180° reads as 0°, 270° as 90°.
                    t.rotation = if (t.rotation.rem_euclid(180.0) - 90.0).abs() < 1.0 {
                        90.0
                    } else {
                        0.0
                    };
                    // A text with a link is a hyperlink.
                    match n
                        .child("effects")
                        .and_then(|e| e.value("href"))
                        .filter(|u| !u.is_empty())
                    {
                        Some(url) => self.sheet.hyperlinks.push(SchHyperlink {
                            text: t,
                            url: url.to_owned(),
                        }),
                        None => self.sheet.texts.push(t),
                    }
                }
                "text_box" => {
                    self.text_box(n, false);
                }
                "table" => self.table(n),
                "rule_area" => {
                    if let Some(poly) = n.child("polyline") {
                        let pts = common::pts(poly);
                        let excluded = |name: &str| {
                            n.child(name)
                                .is_some_and(|b| matches!(b.arg_str(0), Some("no" | "false")))
                        };
                        // These (from 20250610) apply to everything inside.
                        let flags = [
                            n.flag("dnp"),
                            excluded("in_bom"),
                            excluded("on_board"),
                            n.flag("exclude_from_sim"),
                        ];
                        if pts.len() >= 3 && flags.contains(&true) {
                            rule_areas.push((pts.clone(), flags));
                        }
                        if pts.len() >= 3 {
                            let fill = self.fill(poly);
                            let region = Polygon::simple(Contour::from_points(&pts));
                            self.sheet.areas.push(SchArea {
                                kind: SchAreaKind::RuleArea,
                                graphic: SchGraphic {
                                    shape: Shape::Polygon(region.clone()),
                                    stroke: common::stroke(poly),
                                    fill,
                                },
                                region,
                                parameters: BTreeMap::new(),
                                collapsed: false,
                            });
                        }
                    }
                }
                head @ ("polyline" | "rectangle" | "circle" | "arc" | "bezier" | "ellipse"
                | "ellipse_arc") => {
                    let shape = sch_shape(n, false, self.version);
                    if shape.is_none() {
                        self.note(SKIPPED, &format!("{head} without its points"), n);
                    }
                    if let Some(shape) = shape {
                        let mut stroke = common::stroke(n);
                        if common::is_open(&shape) {
                            common::line_endings(n, &mut stroke, false);
                        }
                        // KiCad 6 drew sheet graphic lines dashed by default.
                        if n.is("polyline")
                            && self.version <= DASHED_DEFAULT_UNTIL
                            && n.child("stroke")
                                .and_then(|s| s.value("type"))
                                .is_none_or(|t| t == "default")
                        {
                            stroke.dash = Dash::Dash;
                        }
                        let fill = self.fill(n);
                        self.sheet.graphics.push(SchGraphic {
                            shape,
                            stroke,
                            fill,
                        });
                    }
                }
                "sheet" => self.read_sheet_symbol(n),
                "image" => self.read_image(n),
                "bus_alias" => {
                    if let Some(name) = n.arg_str(0) {
                        let members = n
                            .child("members")
                            .map(|m| {
                                m.items()
                                    .iter()
                                    .skip(1)
                                    .filter_map(Node::as_str)
                                    .map(|m| common::unescape_text(&new_overbars(m, self.version)))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let name = common::unescape_text(&new_overbars(name, self.version));
                        self.sheet.bus_aliases.insert(name, members);
                    }
                }
                head if SHEET_METADATA.contains(&head) => {}
                other => self.note(SKIPPED, other, n),
            }
            self.symbol.clear();
        }
        for (outline, flags) in &rule_areas {
            self.apply_rule_area(outline, *flags);
        }
    }

    /// Gives the symbols and sheet symbols inside a rule area its fitting flags `[dnp,
    /// excluded from BOM, excluded from board]`, combined as in
    /// KiCad from an item's own flag and those of the rule areas containing it. An item is inside when
    /// its bounding box (a symbol's body and pins, a sheet's box) meets the area,
    /// as in KiCad. A sheet passes the
    /// flags to everything below it.
    fn apply_rule_area(&mut self, outline: &[Point], flags: Exclusions) {
        for sym in &mut self.sheet.symbols {
            let mut bbox = BBox::EMPTY;
            for g in &sym.graphics {
                bbox.union(&g.shape.bbox());
            }
            for pin in &sym.pins {
                bbox.include(pin.position);
                bbox.include(pin.body_end());
            }
            if bbox.is_empty() {
                bbox.include(sym.position);
            }
            if polygon_meets_box(outline, &bbox) {
                let own = [
                    &mut sym.do_not_populate,
                    &mut sym.exclude_from_bom,
                    &mut sym.exclude_from_board,
                    &mut sym.exclude_from_simulation,
                ];
                for (flag, area) in own.into_iter().zip(flags) {
                    *flag |= area;
                }
            }
        }
        for (index, sheet) in self.sheet.sheet_symbols.iter().enumerate() {
            let mut bbox = BBox::EMPTY;
            bbox.include(sheet.position);
            bbox.include(Point::new(
                sheet.position.x.saturating_add(sheet.size.width),
                sheet.position.y.saturating_sub(sheet.size.height),
            ));
            if !polygon_meets_box(outline, &bbox) {
                continue;
            }
            let states = &mut self.links.sheet_states;
            let at = match states.binary_search_by_key(&index, |(i, _)| *i) {
                Ok(at) => at,
                Err(at) => {
                    states.insert(at, (index, SheetState::default()));
                    at
                }
            };
            let state = &mut states[at].1;
            state.dnp |= flags[0];
            state.exclude_from_bom |= flags[1];
            state.exclude_from_board |= flags[2];
            state.exclude_from_simulation |= flags[3];
        }
    }

    /// Reads a fill, counting the hatch patterns the model cannot draw.
    fn fill(&mut self, n: &Node) -> Fill {
        if let Some(t) = n.child("fill").and_then(|f| f.value("type"))
            && t.ends_with("hatch")
        {
            self.note(UNSUPPORTED, &format!("{t} fill (drawn unfilled)"), n);
        }
        common::sch_fill(n)
    }

    fn label(&mut self, n: &Node, kind: LabelKind) {
        let mut text = sheet_text(n, self.version);
        text.rotation = label_direction(n, text.rotation);
        let mut graphics = Vec::new();
        let shape = if kind == LabelKind::Directive {
            // A directive label (net-class flag) is a stem and a flag, already in sheet
            // coordinates; nothing else is drawn for it.
            graphics = directive_flag(
                text.position,
                text.rotation,
                n.value("shape").unwrap_or("round"),
                common::length(n, "length").unwrap_or(DIRECTIVE_PIN_LENGTH),
            );
            LabelShape::None
        } else if kind == LabelKind::Local {
            // KiCad local labels have no outline; a power shape here would read as a power name.
            LabelShape::None
        } else {
            label_shape(n.value("shape")).unwrap_or(LabelShape::None)
        };
        // A directive label's fields (net class, component class, …) are what it shows, and
        // its parameters.
        let mut parameters = BTreeMap::new();
        for p in n.children("property") {
            let (Some(k), Some(v)) = (p.arg_str(0), p.arg_str(1)) else {
                continue;
            };
            if kind == LabelKind::Directive && !is_intersheet_refs(k) {
                parameters.insert(k.to_owned(), common::unescape_text(v));
            }
            if is_intersheet_refs(k) || v.is_empty() {
                continue;
            }
            let t = sch_text(p, &shown_value(p, k, v), self.version);
            if t.visible {
                self.sheet.texts.push(t);
            }
        }
        self.sheet.labels.push(NetLabel {
            kind,
            shape,
            text,
            graphics,
            length: common::length(n, "length"),
            parameters,
            uid: n.value("uuid").map(str::to_owned),
            custom: custom_properties(n),
        });
    }

    /// Reads a text box (or a table cell) into [`Sheet::text_boxes`]: the text is anchored by
    /// its justification inside the box, after the margins. A cell's lines belong to its table,
    /// so a cell has no outline. Returns the box as `(min, max)`.
    fn text_box(&mut self, n: &Node, cell: bool) -> Option<(Point, Point)> {
        let (start, end) = text_box_corners(n)?;
        let t = sheet_text(n, self.version);
        let mut stroke = common::stroke(n);
        if cell {
            stroke.width = -1;
        }
        let fill = self.fill(n);
        let margins = text_box_margins(n, t.style.height, false);
        let b = anchored_text_box(start, end, margins, t, stroke, fill);
        let rect = (b.min, b.max);
        self.sheet.text_boxes.push(b);
        Some(rect)
    }

    /// Reads a table: its cells as text boxes, its border and its row and column separators.
    fn table(&mut self, n: &Node) {
        let common::TableLines {
            external,
            header,
            rows,
            cols,
        } = common::table_lines(n);
        let border = n.child("border").map(common::stroke).unwrap_or_default();
        let separator = n
            .child("separators")
            .map(common::stroke)
            .unwrap_or_default();
        let mut cells = Vec::new();
        for cell in common::table_cells(n) {
            if let Some(rect) = self.text_box(cell, true) {
                cells.push(rect);
            }
        }
        let Some((Point { x: left, y: bottom }, Point { x: right, y: top })) =
            common::extent(&cells)
        else {
            return;
        };
        let mut line = |start: Point, end: Point, stroke: Stroke| {
            self.sheet.graphics.push(SchGraphic {
                shape: Shape::Line { start, end },
                stroke,
                fill: Fill::None,
            });
        };
        for &(min, max) in &cells {
            if rows && max.y < top {
                line(Point::new(min.x, max.y), max, separator);
            } else if header && !rows && max.y == top && min.y > bottom {
                line(min, Point::new(max.x, min.y), border);
            }
            if cols && min.x > left {
                line(min, Point::new(min.x, max.y), separator);
            }
        }
        if external {
            self.sheet.graphics.push(SchGraphic {
                shape: Shape::Rect {
                    min: Point::new(left, bottom),
                    max: Point::new(right, top),
                    corner_radius: 0,
                },
                stroke: border,
                fill: Fill::None,
            });
        }
    }

    fn read_sheet_symbol(&mut self, n: &Node) {
        let (position, _) = common::at(n);
        let size = n
            .child("size")
            .map(|s| {
                Size::new(
                    common::board_mm(s.arg_f64(0).unwrap_or(0.0)),
                    common::board_mm(s.arg_f64(1).unwrap_or(0.0)),
                )
            })
            .unwrap_or_default();
        let mut name = String::new();
        let mut file_name = String::new();
        let (mut name_text, mut file_text) = (None, None);
        let mut fields = Vec::new();
        for p in n.children("property") {
            let v = p.arg_str(1).unwrap_or("");
            let t = sch_text(p, v, self.version);
            match p.arg_str(0) {
                Some("Sheetname" | "Sheet name") => {
                    let v = new_overbars(v, self.version);
                    name = common::unescape_text(&v);
                    name_text = Some(sch_text(p, &v, self.version));
                }
                Some("Sheetfile" | "Sheet file") => {
                    file_name = v.to_owned();
                    file_text = Some(t);
                }
                key => {
                    if t.visible && !v.is_empty() {
                        let shown = shown_value(p, key.unwrap_or(""), v);
                        fields.push(sch_text(p, &shown, self.version));
                    }
                }
            }
        }
        let pins = n
            .children("pin")
            .map(|p| {
                let shape = label_shape(p.arg_str(1))
                    .filter(|s| *s != LabelShape::PowerCircle)
                    .unwrap_or(LabelShape::Passive);
                // KiCad gives the side of the sheet the pin sits on; the label extends inwards.
                let name = new_overbars(p.arg_str(0).unwrap_or(""), self.version);
                let mut text = sch_text(p, &name, self.version);
                text.rotation = normalize_degrees(text.rotation + 180.0);
                NetLabel {
                    kind: LabelKind::SheetPin,
                    shape,
                    text,
                    graphics: Vec::new(),
                    length: None,
                    parameters: BTreeMap::new(),
                    uid: p.value("uuid").map(str::to_owned),
                    custom: custom_properties(p),
                }
            })
            .collect();
        if !file_name.is_empty() {
            self.children.push(file_name.clone());
        }
        let pages: Vec<(String, String)> = n
            .child("instances")
            .into_iter()
            .flat_map(|i| i.children("project"))
            .flat_map(|p| p.children("path"))
            .filter_map(|p| Some((p.arg_str(0)?.to_owned(), p.value("page")?.to_owned())))
            .collect();
        if !pages.is_empty() {
            self.links
                .pages
                .push((self.sheet.sheet_symbols.len(), pages));
        }
        // A sheet's fitting states apply to every part below it.
        let state = SheetState {
            dnp: n.flag("dnp"),
            exclude_from_bom: n
                .child("in_bom")
                .is_some_and(|b| matches!(b.arg_str(0), Some("no" | "false"))),
            exclude_from_board: n
                .child("on_board")
                .is_some_and(|b| matches!(b.arg_str(0), Some("no" | "false"))),
            exclude_from_simulation: n.flag("exclude_from_sim"),
            variants: n
                .child("instances")
                .into_iter()
                .flat_map(|i| i.children("project"))
                .flat_map(|p| p.children("path"))
                .filter_map(|p| {
                    let variants: Vec<RawVariant> =
                        p.children("variant").map(|v| self.raw_variant(v)).collect();
                    (!variants.is_empty())
                        .then(|| (p.arg_str(0).unwrap_or("").to_owned(), variants))
                })
                .collect(),
        };
        if state.dnp
            || state.exclude_from_bom
            || state.exclude_from_board
            || state.exclude_from_simulation
            || !state.variants.is_empty()
        {
            self.links
                .sheet_states
                .push((self.sheet.sheet_symbols.len(), state));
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
        // KiCad replaces a zero or non-normal scale by 1.
        let scale = n.number("scale").filter(|s| s.is_normal()).unwrap_or(1.0);
        let scale = if scale > 0.0 {
            scale
        } else {
            self.note(
                UNSUPPORTED,
                "image with a negative scale (drawn unscaled)",
                n,
            );
            1.0
        };
        // KiCad 11 `(rotate a)` turns the image clockwise on its Y-down sheet; the model
        // turns it counter-clockwise about its centre and keeps the unturned box.
        let rotation = n
            .number("rotate")
            .filter(|r| r.is_finite())
            .map_or(0.0, |r| normalize_degrees(-r));
        let opacity = n
            .number("opacity")
            .filter(|o| o.is_finite())
            .map_or(1.0, |o| o.clamp(0.0, 1.0));
        let Some(data_node) = n.child("data") else {
            return;
        };
        let b64: String = data_node
            .items()
            .iter()
            .skip(1)
            .filter_map(Node::as_str)
            .flat_map(str::split_ascii_whitespace)
            .collect();
        let Ok(data) = BASE64.decode(b64.as_bytes()) else {
            self.diagnostics.push(
                Diagnostic::warning(
                    "kicad.sch.invalid-image",
                    "embedded image is not valid base64",
                )
                .at(center),
            );
            return;
        };
        let info = image_info(&data);
        let (w, h) = if let Some((w, h)) = info.pixels {
            let ppi = info.ppi(self.version);
            let size = |px: u32| common::board_mm(f64::from(px) / ppi * 25.4 * scale);
            (size(w), size(h))
        } else {
            self.note(UNSUPPORTED, "image of unknown size (drawn 10 mm square)", n);
            (mm(10.0), mm(10.0))
        };
        self.sheet.images.push(SchImage {
            min: Point::new(center.x - w / 2, center.y - h / 2),
            max: Point::new(center.x + w / 2, center.y + h / 2),
            mime: info.mime.to_owned(),
            data,
            rotation,
            opacity,
        });
    }

    /// Splits `(property [private] "name" "value" …)`. Before format 20250318 a value of `~`
    /// meant "empty".
    fn property<'n>(&self, p: &'n Node) -> Option<(bool, &'n str, String)> {
        let (private, key, value) = property_parts(p)?;
        Some((private, key, field_value(key, value, self.version)))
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
        let def = self
            .lib
            .resolve(&lib_name, self.diagnostics)
            .unwrap_or_else(|| {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "kicad.sch.missing-lib-symbol",
                        format!("symbol {lib_name} is not embedded in the schematic"),
                    )
                    .about(lib_name.as_str())
                    .at(origin),
                );
                Rc::default()
            });
        // Every placement copies its body, so a small file can describe a huge sheet. Past the
        // budget a symbol keeps its own fields and properties only.
        let full = *self.placed < MAX_PLACED_ITEMS;
        let empty = BTreeMap::new();
        let library = if full { def.custom.as_ref() } else { &empty };
        let power = def.power;
        let mut sym = SchSymbol {
            lib_id,
            position: origin,
            rotation,
            // Rotate first, then mirror in sheet axes: KiCad's `mirror x` flips Y.
            mirror_x: xf.mirror_x,
            mirror_y: xf.mirror_y,
            unit,
            // A placed symbol is included unless it says otherwise, whatever its library
            // symbol states (`SYMBOL` defaults).
            exclude_from_bom: n
                .child("in_bom")
                .is_some_and(|b| matches!(b.arg_str(0), Some("no" | "false"))),
            exclude_from_board: n
                .child("on_board")
                .is_some_and(|b| matches!(b.arg_str(0), Some("no" | "false"))),
            do_not_populate: n.flag("dnp"),
            exclude_from_simulation: n.flag("exclude_from_sim"),
            uid: n.value("uuid").map(str::to_owned),
            power: power.is_some(),
            custom: with_library(custom_properties(n), library),
            ..SchSymbol::default()
        };
        let mut selection = self.pin_selection(&def, n);
        if let Some(library) = own_definition(n) {
            let base = self.lib.resolve(&library, self.diagnostics);
            selection.base = Some(base.map(|def| def.pin_custom.clone()).unwrap_or_default());
        }
        self.note_pin_properties(&def, &selection, n);
        if full {
            self.instantiate(&def, &mut sym, xf, unit, style, &selection);
            let texts = sym.fields.iter().map(|f| &f.text);
            let texts = texts.chain(sym.text_boxes.iter().map(|b| &b.text));
            *self.placed += body_items(&sym.graphics, &sym.pins)
                + pin_items(&sym.pins)
                + custom_items(sym.custom.as_deref())
                + texts.map(|t| 1 + text_items(&t.text)).sum::<usize>();
        } else {
            sym.unit_count = def.unit_count;
            self.note(UNSUPPORTED, PLACED_BUDGET, n);
        }
        // Before KiCad 7 a power symbol's net came from its hidden power-input pin, and KiCad
        // still renames the value of such an old symbol to that pin's name when loading it.
        let legacy_power_name = if self.version < POWER_VALUE_FIX_BEFORE && power.is_some() {
            sym.pins
                .first()
                .filter(|p| {
                    p.electrical == PinElectrical::PowerIn && p.hidden && !p.name.is_empty()
                })
                .map(|p| p.name.clone())
        } else {
            None
        };

        for p in n.children("property") {
            let Some((private, k, v)) = self.property(p) else {
                continue;
            };
            let mut t = field_text(p, &v, self.version);
            if p.child("at").is_none() {
                t.position = origin;
            }
            t.visible &= !private;
            xf.place_field(&mut t);
            apply_property(&mut sym, k, &v);
            sym.fields.push(Field {
                name: k.to_owned(),
                text: t,
                role: FieldRole::from_name(k),
                show_name: p.flag("show_name"),
            });
        }
        if let Some(name) = legacy_power_name {
            if name != sym.value {
                self.note(
                    UNSUPPORTED,
                    "legacy power symbol value replaced by its pin name",
                    n,
                );
            }
            set_field(&mut sym, "Value", &name);
            sym.properties.insert("Value".to_owned(), name.clone());
            sym.value = name;
            self.links.fixed_power.insert(self.sheet.symbols.len());
        }
        let paths: Vec<RawInstance> = n
            .child("instances")
            .into_iter()
            .flat_map(|i| i.children("project"))
            .flat_map(|p| p.children("path"))
            .filter_map(|path| {
                Some(RawInstance {
                    path: path.arg_str(0)?.to_owned(),
                    // A unit or variant override can be useful by itself.
                    reference: path.value("reference").map(common::unescape_text),
                    unit: path.number("unit").filter(|u| *u >= 1.0).map(|u| u as u32),
                    variants: path
                        .children("variant")
                        .map(|v| self.raw_variant(v))
                        .collect(),
                })
            })
            .collect();
        // Other units that instances of this symbol show: their bodies come along, placed
        // like the symbol.
        let mut other_units: BTreeSet<u32> = paths.iter().filter_map(|p| p.unit).collect();
        if let Some(units) = sym.uid.as_ref().and_then(|u| self.legacy_units.get(u)) {
            other_units.extend(units);
        }
        if full && !self.add_other_units(&def, &mut sym, xf, &other_units, style, &selection) {
            self.note(UNSUPPORTED, EXPANSION_BUDGET, n);
        }
        if !paths.is_empty() {
            self.links.instances.push((self.sheet.symbols.len(), paths));
        }
        // A power symbol names a net through its power-input pin: a global one everywhere, a
        // local one (`(power local)`) on its sheet only. Flags such as PWR_FLAG have a
        // power-output pin and name nothing.
        // Every power-input pin of a power symbol takes the value net;
        // pins stacked at one place give one label.
        let Some(local) = power else {
            self.sheet.symbols.push(sym);
            return;
        };
        let mut power_pins = HashSet::new();
        for p in &sym.pins {
            let at = p.position;
            if p.electrical != PinElectrical::PowerIn || !power_pins.insert(at) {
                continue;
            }
            let mut text = Text {
                text: sym.value.clone(),
                position: at,
                rotation: 0.0,
                style: TextStyle::default(),
                visible: false,
            };
            text.style.h_align = HAlign::Center;
            self.links
                .power_labels
                .push((self.sheet.symbols.len(), self.sheet.labels.len()));
            self.sheet.labels.push(NetLabel {
                kind: if local {
                    LabelKind::Local
                } else {
                    LabelKind::Power
                },
                // A power shape on a local label marks a local power symbol, which names its
                // net ahead of a local label (as in KiCad).
                shape: if local {
                    LabelShape::PowerBar
                } else {
                    LabelShape::None
                },
                text,
                graphics: Vec::new(),
                length: None,
                parameters: BTreeMap::new(),
                // The symbol has the identifier and the properties.
                uid: None,
                custom: BTreeMap::new(),
            });
        }
        self.sheet.symbols.push(sym);
    }

    /// Reads one `(variant (name …) (dnp …) (in_bom …) (on_board …) (field …)
    /// (symbol_override …))`. Until format 20260306 KiCad stored the BOM exclusion itself under
    /// `in_bom`; from then on `in_bom` means "in the BOM".
    fn raw_variant(&self, v: &Node) -> RawVariant {
        let flag = |name: &str| {
            v.child(name)
                .map(|c| c.arg_str(0).is_none_or(|x| matches!(x, "yes" | "true")))
        };
        let in_bom = flag("in_bom");
        RawVariant {
            name: v.value("name").unwrap_or("").to_owned(),
            dnp: flag("dnp"),
            exclude_from_bom: if self.version >= VARIANT_IN_BOM_FIXED {
                in_bom.map(|b| !b)
            } else {
                in_bom
            },
            exclude_from_board: flag("on_board").map(|b| !b),
            exclude_from_simulation: flag("exclude_from_sim"),
            fields: v
                .children("field")
                .filter_map(|f| {
                    Some((
                        f.value("name")?.to_owned(),
                        common::unescape_text(f.value("value").unwrap_or("")),
                    ))
                })
                .collect(),
            symbol: v.value("symbol_override").map(str::to_owned),
        }
    }

    /// Resolve the logical pin functions and physical pad assignments for this placement.
    /// A library association requires an exact footprint ID. A missing named map falls
    /// back to that association. Identity mode ignores both associations and edits.
    fn pin_selection<'a>(&mut self, def: &SymbolDefinition<'s>, n: &'a Node) -> PinSelection<'a>
    where
        's: 'a,
    {
        let mut selection = PinSelection {
            alternates: n
                .children("pin")
                .filter_map(|p| Some((p.arg_str(0)?, p.value("alternate")?)))
                .collect(),
            custom: placed_pin_properties(n),
            ..PinSelection::default()
        };
        let mut requested = n.child("pin_map_override");
        if requested.and_then(|r| r.value("mode")) == Some("delegate") {
            // Units 2..N of a part follow unit 1's override (`DELEGATE_TO_UNIT_1`); without
            // a unit-1 sibling of the same reference on this sheet, or when that one delegates
            // too, the library default applies.
            requested = instance_references(n)
                .find_map(|r| self.unit_one_overrides.get(r).copied())
                .filter(|r| r.value("mode") != Some("delegate"));
        }
        let mode = requested
            .and_then(|r| r.value("mode"))
            .unwrap_or("library_default");
        match mode {
            "identity" => return selection,
            "named_map" | "library_default" => {}
            _ => {
                self.note(
                    UNSUPPORTED,
                    "unknown pin_map_override mode (using pin numbers)",
                    n,
                );
                return selection;
            }
        }
        let lookup = |id: &str| def.pin_maps.get(id).copied();
        let mut active = None;
        if mode == "named_map" {
            active = requested.and_then(|r| r.value("map")).and_then(lookup);
            if active.is_none() {
                self.note(
                    UNSUPPORTED,
                    "missing named pin map (using library default)",
                    n,
                );
            }
        }
        if active.is_none()
            && let Some(associations) = def.associations
            && let Some(id) = n
                .children("property")
                .filter_map(property_parts)
                .find_map(|(_, key, v)| (key == "Footprint").then_some(v))
        {
            active = associations
                .children("footprint")
                .find(|fp| fp.arg_str(0) == Some(id))
                .and_then(|fp| fp.value("map"))
                .and_then(lookup);
        }
        if let Some(map) = active {
            selection.pads.extend(
                map.children("entry")
                    .filter_map(|e| Some((e.arg_str(0)?, e.arg_str(1)?))),
            );
        }
        if let Some(requested) = requested {
            // KiCad takes the first edit for a pin.
            for edit in requested.items().iter().rev().filter(|n| n.is("edit")) {
                if let (Some(pin), Some(pad)) = (edit.arg_str(0), edit.arg_str(1)) {
                    selection.pads.insert(pin, pad);
                }
            }
        }
        selection
    }

    /// Notes the custom properties of placed pins that KiCad 11 does not take over from the file.
    fn note_pin_properties(&mut self, def: &SymbolDefinition, selection: &PinSelection, n: &Node) {
        let lost = |(number, own): (&&str, &BTreeMap<String, String>)| {
            let used = def.pin_custom.get(*number);
            own.iter()
                .any(|(k, v)| used.and_then(|used| used.get(k)) != Some(v))
        };
        let lost = selection.custom.iter().filter(|(k, v)| lost((k, v)));
        let count = lost.count();
        if count == 0 {
            return;
        }
        let what = "placed pin with custom properties that its library pin does not have (KiCad drops them when it \
                    opens the file)";
        let mut references = instance_references(n);
        self.links
            .notes
            .add(PIN_PROPERTIES, what, count, Some(n), || {
                references.next().map(str::to_owned)
            });
    }

    /// Counts a body against [`MAX_EXPANDED_ITEMS`]: its graphics by their points, and long
    /// pin texts; [`Self::push_pin`] has counted the pins.
    fn charge(&mut self, graphics: &[SchGraphic], pins: &[Pin]) {
        self.expanded += body_items(graphics, pins);
    }

    /// Adds the bodies of `units` to `sym`, placed like the symbol itself. `false`: the budget did not
    /// suffice for all.
    fn add_other_units(
        &mut self,
        def: &SymbolDefinition<'s>,
        sym: &mut SchSymbol,
        xf: SymbolXform,
        units: &BTreeSet<u32>,
        style: u32,
        selection: &PinSelection,
    ) -> bool {
        for &other in units {
            if other == sym.unit || other > sym.unit_count {
                continue;
            }
            if self.expanded >= MAX_EXPANDED_ITEMS || *self.placed >= MAX_PLACED_ITEMS {
                return false;
            }
            let mut body = SchSymbol::default();
            self.instantiate(def, &mut body, xf, other, style, selection);
            self.charge(&body.graphics, &body.pins);
            *self.placed += body_items(&body.graphics, &body.pins) + pin_items(&body.pins);
            sym.other_units.push(UnitBody {
                unit: other,
                graphics: body.graphics,
                pins: body.pins,
            });
        }
        true
    }

    /// Adds the body graphics and pins of a resolved library symbol to `sym`.
    fn instantiate(
        &mut self,
        def: &SymbolDefinition<'s>,
        sym: &mut SchSymbol,
        xf: SymbolXform,
        unit: u32,
        style: u32,
        selection: &PinSelection,
    ) {
        let pin_names = def.pin_names;
        let show_names = !pin_names.is_some_and(|p| p.flag("hide"));
        let name_offset = pin_names
            .and_then(|p| p.number("offset"))
            .map_or(mm(0.508), common::board_mm);
        let show_numbers = !def.pin_numbers.is_some_and(|p| p.flag("hide"));
        sym.unit_count = def.unit_count;
        for &(u, (u_unit, u_style)) in def.units.iter() {
            if u_unit != 0 && u_unit != unit || u_style != 0 && u_style != style {
                continue;
            }
            for item in u.lists() {
                let private = item
                    .arg(0)
                    .is_some_and(|a| matches!(a, Node::Atom("private")));
                match item.head().unwrap_or("") {
                    "pin" => {
                        let pin = read_pin(
                            item,
                            xf,
                            PinOptions {
                                show_names,
                                show_numbers,
                                name_offset,
                                version: self.version,
                            },
                            selection,
                        );
                        match pin {
                            Some(pin) => self.push_pin(sym, item, pin, &selection.pads),
                            None => self.note(SKIPPED, "symbol pin without a position", item),
                        }
                    }
                    // Private items are shown in the symbol editor only.
                    _ if private => {}
                    "text" => {
                        let text = new_overbars(item.arg_str(0).unwrap_or(""), self.version);
                        let mut t = sch_text(item, &text, self.version);
                        // Library text angles are tenths of a degree.
                        t.rotation /= 10.0;
                        t.position = xf.apply(t.position);
                        t.style.mirrored = false;
                        xf.place_field(&mut t);
                        if t.visible {
                            sym.fields.push(Field {
                                name: String::new(),
                                text: t,
                                role: FieldRole::Other,
                                show_name: false,
                            });
                        }
                    }
                    "symbol"
                    | "property"
                    | "pin_names"
                    | "pin_numbers"
                    | "pin_maps"
                    | "associated_footprints"
                    | "power"
                    | "exclude_from_sim"
                    | "in_bom"
                    | "on_board"
                    | "in_pos_files"
                    | "duplicate_pin_numbers_are_jumpers"
                    | "jumper_pin_groups"
                    | "embedded_fonts"
                    | "embedded_files"
                    | "extends"
                    | "body_styles"
                    | "unit_name"
                    | "keywords"
                    | CUSTOM_PROPERTY
                    | "fp_filters" => {}
                    head @ ("polyline" | "rectangle" | "circle" | "arc" | "bezier" | "ellipse"
                    | "ellipse_arc") => {
                        let shape = sch_shape(item, true, self.version);
                        if shape.is_none() {
                            self.note(SKIPPED, &format!("symbol {head} without its points"), item);
                        }
                        if let Some(shape) = shape {
                            let fill = self.fill(item);
                            let mut stroke = common::stroke(item);
                            if common::is_open(&shape) {
                                common::line_endings(item, &mut stroke, false);
                            }
                            sym.graphics.push(SchGraphic {
                                shape: xf.shape(&shape),
                                stroke,
                                fill,
                            });
                        }
                    }
                    "text_box" => {
                        if let Some(b) = self.symbol_text_box(item, xf) {
                            sym.text_boxes.push(b);
                        }
                    }
                    other => self.note(SKIPPED, &format!("symbol {other}"), item),
                }
            }
        }
    }
}

impl SheetReader<'_, '_> {
    /// Adds a pin to `sym`. A stacked number such as `[1,2,5-6]` (format 20250901) is one
    /// drawn pin standing for several pads: it becomes one pin per number at the same place,
    /// the first with the name and the stack that the sheet shows, the others drawing no text. KiCad expands the
    /// notation wherever it finds it, whatever the file's version (existing files use it in
    /// older versions), so the reader does too.
    fn push_pin(
        &mut self,
        sym: &mut SchSymbol,
        node: &Node,
        mut pin: Pin,
        pads: &HashMap<&str, &str>,
    ) {
        let each = 1 + custom_items(pin.custom.as_deref());
        self.expanded = self.expanded.saturating_add(each);
        let numbers = expand_stacked_pin_number(&pin.number);
        // Look up the complete logical number before expanding stacks. A mapped
        // stack is one drawn pin driving several physical pads.
        if let Some(&target) = pads.get(pin.number.as_str())
            && target != pin.number
        {
            let pads = expand_stacked_pin_number(target).unwrap_or_else(|| {
                if target.starts_with('[') {
                    self.note(
                        UNSUPPORTED,
                        "malformed stacked pad mapping (kept as written)",
                        node,
                    );
                }
                vec![target.to_owned()]
            });
            pin.pad_numbers = if self.expanded.saturating_add(pads.len()) > MAX_EXPANDED_ITEMS {
                self.note(UNSUPPORTED, EXPANSION_BUDGET, node);
                vec![target.to_owned()]
            } else {
                self.expanded += pads.len().saturating_sub(1);
                pads
            };
            if let (Some(stack), Some(numbers)) = (&mut pin.stack, &numbers) {
                set_numbers(stack, &pin.number, numbers);
            }
            sym.pins.push(pin);
            return;
        }
        if !pin.number.starts_with('[') {
            pin.stack = None;
            sym.pins.push(pin);
            return;
        }
        let Some(numbers) = numbers else {
            pin.stack = None;
            self.note(
                UNSUPPORTED,
                "malformed stacked pin number (kept as written)",
                node,
            );
            sym.pins.push(pin);
            return;
        };
        // The file's budget bounds the expansion over all pins and placements.
        let extra = numbers.len().saturating_sub(1).saturating_mul(each);
        if self.expanded.saturating_add(extra) > MAX_EXPANDED_ITEMS {
            self.note(UNSUPPORTED, EXPANSION_BUDGET, node);
            pin.stack = None;
            sym.pins.push(pin);
            return;
        }
        let mut stack = pin.stack.take();
        if let Some(stack) = &mut stack {
            set_numbers(stack, &pin.number, &numbers);
        }
        self.expanded += extra;
        // The complete list can be thousands of characters. Cloning it with
        // every generated pin just to overwrite it would be quadratic.
        pin.number.clear();
        sym.pins.reserve(numbers.len());
        for (i, number) in numbers.into_iter().enumerate() {
            let mut p = pin.clone();
            p.number = number;
            if i == 0 {
                p.stack = stack.take();
            } else {
                p.show_name = false;
                p.show_number = false;
            }
            sym.pins.push(p);
        }
    }

    /// A library text box placed with its symbol: the box's corners move with the symbol, each
    /// margin stays with the edge it belongs to, and the text turns and flips its
    /// justification as symbol fields do, so that it reads horizontally or upwards.
    fn symbol_text_box(&mut self, n: &Node, xf: SymbolXform) -> Option<SchTextBox> {
        let (a, b) = text_box_corners(n)?;
        let mut t = sheet_text(n, self.version);
        xf.place_field(&mut t);
        let lib = text_box_margins(n, t.style.height, true);
        let mut margins = BoxMargins::default();
        for (value, (dx, dy)) in [
            (lib.left, (-1.0, 0.0)),
            (lib.right, (1.0, 0.0)),
            (lib.top, (0.0, 1.0)),
            (lib.bottom, (0.0, -1.0)),
        ] {
            let (vx, vy) = xf.vector(dx, dy);
            let edge = if vx.abs() > vy.abs() {
                if vx < 0.0 {
                    &mut margins.left
                } else {
                    &mut margins.right
                }
            } else if vy > 0.0 {
                &mut margins.top
            } else {
                &mut margins.bottom
            };
            *edge = value;
        }
        let stroke = common::stroke(n);
        let fill = self.fill(n);
        Some(anchored_text_box(
            xf.apply(a),
            xf.apply(b),
            margins,
            t,
            stroke,
            fill,
        ))
    }
}

/// Unit and body style of a sub-symbol named `<item>_<unit>_<style>`.
pub(crate) fn sub_symbol_unit(name: &str, item: &str) -> (u32, u32) {
    if let Some(rest) = name.strip_prefix(item).and_then(|r| r.strip_prefix('_'))
        && let Some((u, s)) = rest.split_once('_')
        && let (Ok(u), Ok(s)) = (u.parse(), s.parse())
    {
        return (u, s);
    }
    unit_of(name)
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

/// Choices on a symbol placement, indexed by logical pin number.
#[derive(Default)]
struct PinSelection<'a> {
    alternates: HashMap<&'a str, &'a str>,
    pads: HashMap<&'a str, &'a str>,
    /// The custom properties of the placed pins.
    custom: HashMap<&'a str, BTreeMap<String, String>>,
    /// Set when the part has a copy of its library symbol for itself: the custom properties of the pins of the library
    /// symbol, or none when the schematic does not have that any more.
    base: Option<Rc<PinProperties>>,
}

impl PinSelection<'_> {
    /// The custom properties of the pin `number`, whose drawn library pin has `used`.
    fn custom_of(
        &self,
        number: &str,
        used: BTreeMap<String, String>,
    ) -> Option<Box<CustomProperties>> {
        let placed = self.custom.get(number);
        if used.is_empty() && placed.is_none() {
            return None;
        }
        let none = BTreeMap::new();
        let base = self.base.as_ref();
        let base = base.map(|pins| pins.get(number).unwrap_or(&none));
        let custom = pin_sides(placed.unwrap_or(&none), used, base);
        (custom != CustomProperties::default()).then(|| Box::new(custom))
    }
}

/// The custom properties of library pins by their numbers.
pub(crate) type PinProperties = HashMap<String, BTreeMap<String, String>>;

/// The library symbol of a part that has a copy of it for itself (`lib_name`).
pub(crate) fn own_definition(n: &Node) -> Option<String> {
    let library = n.value("lib_id").unwrap_or("");
    let own = n.value("lib_name").is_some_and(|name| name != library);
    own.then(|| library.to_owned())
}

pub(crate) fn placed_pin_properties<'n>(
    n: &'n Node<'_>,
) -> HashMap<&'n str, BTreeMap<String, String>> {
    n.children("pin")
        .filter(|p| p.child(CUSTOM_PROPERTY).is_some())
        .filter_map(|p| Some((p.arg_str(0)?, custom_properties(p))))
        .collect()
}

/// Tells what a placed pin states itself from what it has from its library.
///
/// KiCad 11 has one set of properties for both. It takes those of the library pin in the schematic (`used`), and writes a
/// copy of them to the placed pin. A pin that differs from its library gets a library symbol of its own (`lib_name`). Then
/// `base` has the properties in the library symbol, or none when the schematic does not have that any more.
pub(crate) fn pin_sides(
    placed: &BTreeMap<String, String>,
    used: BTreeMap<String, String>,
    base: Option<&BTreeMap<String, String>>,
) -> CustomProperties {
    fn subject(k: &str) -> &str {
        k.strip_suffix(EVIDENCE).unwrap_or(k)
    }

    if base.is_none() && (placed.is_empty() || *placed == used) {
        return CustomProperties {
            own: BTreeMap::new(),
            library: used,
        };
    }
    let library = match base {
        None => used.clone(),
        // A missing value was taken off this part. Its evidence, however, can be absent just
        // because the part overrides the value. A reset needs the library's evidence too.
        Some(base) => {
            let base = base.iter().filter(|(k, _)| {
                used.contains_key(*k)
                    || k.strip_suffix(EVIDENCE)
                        .is_some_and(|v| used.contains_key(v))
            });
            base.map(|(k, v)| (k.clone(), v.clone())).collect()
        }
    };
    let mut all = used;
    for (k, v) in placed {
        if all.get(k) != Some(v) {
            all.insert(k.clone(), v.clone());
        }
    }
    // A value and its evidence stay together.
    let differ = all.iter().filter(|(k, v)| library.get(*k) != Some(v));
    let absent = library.keys().filter(|k| !all.contains_key(*k));
    let keys = differ.map(|(k, _)| k).chain(absent);
    let own: BTreeSet<_> = keys.map(|k| subject(k).to_owned()).collect();
    all.retain(|k, _| own.contains(subject(k)));
    CustomProperties { own: all, library }
}

/// What the key of the evidence for a property ends with.
pub(crate) const EVIDENCE: &str = "__meta";

/// How a symbol shows its pins, and how the file spells an empty name.
#[derive(Debug, Clone, Copy)]
struct PinOptions {
    show_names: bool,
    show_numbers: bool,
    name_offset: Coord,
    /// The file's format: `~` is a literal name from [`LITERAL_TILDE`] on, not "empty".
    version: u32,
}

/// `None` for a word that is no type of pin.
pub(crate) fn pin_electrical(token: &str) -> Option<PinElectrical> {
    Some(match token {
        "input" => PinElectrical::Input,
        "output" => PinElectrical::Output,
        "bidirectional" => PinElectrical::Bidirectional,
        "tri_state" => PinElectrical::TriState,
        "unspecified" => PinElectrical::Unspecified,
        "power_in" => PinElectrical::PowerIn,
        "power_out" => PinElectrical::PowerOut,
        "open_collector" => PinElectrical::OpenCollector,
        "open_emitter" => PinElectrical::OpenEmitter,
        // `unconnected` is the name before format 20210123.
        "no_connect" | "unconnected" => PinElectrical::NoConnect,
        "free" => PinElectrical::Free,
        "passive" => PinElectrical::Passive,
        _ => return None,
    })
}

/// `None` for a word that is no shape of pin.
pub(crate) fn pin_decoration(token: &str) -> Option<PinDecoration> {
    Some(match token {
        "inverted" => PinDecoration::Inverted,
        "clock" => PinDecoration::Clock,
        "inverted_clock" => PinDecoration::InvertedClock,
        "input_low" => PinDecoration::InputLow,
        "output_low" => PinDecoration::OutputLow,
        // A clock wedge inside with an active-low triangle outside, and the falling-edge
        // wedge outside the body.
        "clock_low" => PinDecoration::ClockLow,
        "edge_clock_high" => PinDecoration::FallingEdgeClock,
        "non_logic" => PinDecoration::NonLogic,
        "line" => PinDecoration::Line,
        _ => return None,
    })
}

fn read_pin(
    n: &Node,
    xf: SymbolXform,
    options: PinOptions,
    selection: &PinSelection,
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
    let text = |node: Option<&Node>| {
        let s = node.and_then(|x| x.arg_str(0)).unwrap_or("");
        if options.version < LITERAL_TILDE && s == "~" {
            String::new()
        } else {
            s.to_owned()
        }
    };
    let name_node = n.child("name");
    let number_node = n.child("number");
    let number = text(number_node);
    let mut name = text(name_node);
    let electrical_of = |word: Option<&str>| {
        word.and_then(pin_electrical)
            .unwrap_or(PinElectrical::Passive)
    };
    let decoration_of =
        |word: Option<&str>| word.and_then(pin_decoration).unwrap_or(PinDecoration::Line);
    let mut electrical = electrical_of(n.arg_str(0));
    let mut decoration = decoration_of(n.arg_str(1));
    // An alternate function chosen on the placed symbol replaces name, type and shape.
    if let Some(&chosen) = selection.alternates.get(number.as_str())
        && let Some(alt) = n
            .children("alternate")
            .find(|a| a.arg_str(0) == Some(chosen))
    {
        name = chosen.to_owned();
        electrical = electrical_of(alt.arg_str(1));
        decoration = decoration_of(alt.arg_str(2));
    }
    if let std::borrow::Cow::Owned(new) = new_overbars(&name, options.version) {
        name = new;
    }
    let pin_text = |node: Option<&Node>| {
        node.map_or((mm(1.27), true), |x| {
            let (style, visible) = common::effects(x, u64::MAX);
            (style.height, visible)
        })
    };
    let stack = number.starts_with('[').then(|| {
        // The side where KiCad puts a column of numbers: above a level pin, left of an upright one.
        let side = |(_, dy): (f64, f64)| {
            if dy.abs() < 0.5 {
                (0.0, 1.0)
            } else {
                (-1.0, 0.0)
            }
        };
        let (x, y) = side((c, s));
        let (placed_x, placed_y) = xf.vector(x, y);
        let (now_x, now_y) = side(xf.vector(c, s));
        Box::new(PinStack {
            display: stack_display(n.value("number_display").unwrap_or("all")),
            icon_on_name: n.flag("stack_icon_on_name"),
            flipped: placed_x * now_x + placed_y * now_y < -0.5,
            ..PinStack::default()
        })
    });
    let (name_size, name_visible) = pin_text(name_node);
    let (number_size, number_visible) = pin_text(number_node);
    let custom = selection.custom_of(&number, custom_properties(n));
    Some(Pin {
        number,
        pad_numbers: Vec::new(),
        name,
        description: String::new(),
        position,
        // A zero-length pin has no body end to point at: its direction is the written angle
        // through the symbol's transform.
        direction: if body == position {
            let (x, y) = xf.vector(c, s);
            Point::from_f64(x * 1e6, y * 1e6).angle_from(Point::ZERO)
        } else {
            body.angle_from(position)
        },
        length,
        electrical,
        decoration,
        hidden: n.flag("hide"),
        hidden_net: None,
        show_name: options.show_names && name_visible,
        show_number: options.show_numbers && number_visible,
        name_offset: options.name_offset,
        name_size,
        number_size,
        color: None,
        decoration_width: None,
        stack,
        custom,
    })
}

/// How much of a stacked number a pin shows (format 20261123).
fn stack_display(word: &str) -> StackDisplay {
    match word {
        "first" => StackDisplay::First,
        "first_and_icon" => StackDisplay::FirstAndIcon,
        "first_and_count" => StackDisplay::FirstAndCount,
        "icon_only" => StackDisplay::IconOnly,
        _ => StackDisplay::All,
    }
}

/// Fills in what `stack` shows of the valid stacked number `written`, which stands for `numbers`.
fn set_numbers(stack: &mut PinStack, written: &str, numbers: &[String]) {
    let inner = written.strip_prefix('[').and_then(|w| w.strip_suffix(']'));
    stack.items = stacked_items(inner.unwrap_or(written));
    stack.count = numbers.len();
    // Digits at the end count by their value.
    let order = |n: &&String| {
        let prefix = n.trim_end_matches(|c: char| c.is_ascii_digit());
        let digits = n.strip_prefix(prefix).unwrap_or_default();
        (prefix.to_owned(), digits.parse::<u64>().unwrap_or(0))
    };
    stack.lowest = numbers
        .iter()
        .min_by_key(order)
        .cloned()
        .unwrap_or_default();
}

/// The items between the commas of a stacked number, without their escapes and outer blanks.
fn stacked_items(inner: &str) -> Vec<String> {
    let mut items = vec![String::new()];
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        let escaped = c == '\\' && chars.peek().is_some_and(|&n| is_stack_sign(n));
        if c == ',' {
            items.push(String::new());
        } else if let Some(item) = items.last_mut() {
            item.push(if escaped {
                chars.next().unwrap_or(c)
            } else {
                c
            });
        }
    }
    let items = items.iter().map(|i| i.trim().to_owned());
    items.filter(|i| !i.is_empty()).collect()
}

/// Whether a backslash can stand before `c` in a stacked number.
fn is_stack_sign(c: char) -> bool {
    matches!(c, '[' | ']' | ',' | '-' | '\\')
}

/// Expands a stacked pin number such as `[1,2,5-6]` or `[A1-A3,B\,2]` as KiCad
/// does: comma-separated items, `A1-A4` ranges sharing a prefix, and
/// a backslash escaping `[`, `]`, `,`, `-` or a backslash. `None` when the notation is malformed or
/// expands to more than [`MAX_STACKED_PINS`] numbers.
pub(crate) fn expand_stacked_pin_number(number: &str) -> Option<Vec<String>> {
    fn split(s: &str) -> Option<(&str, u64)> {
        let s = s.trim();
        let prefix = s.trim_end_matches(|c: char| c.is_ascii_digit());
        Some((prefix, s[prefix.len()..].parse().ok()?))
    }

    let inner = number.strip_prefix('[')?.strip_suffix(']')?;
    // Consume one item at a time so excessive lists stop at the expansion
    // limit without allocating a character buffer per remaining item.
    let mut out = Vec::new();
    let mut item = String::new();
    let mut chars = inner.chars().peekable();
    while chars.peek().is_some() {
        item.clear();
        let mut dash = None;
        while let Some(c) = chars.next() {
            if c == '\\' && chars.peek().is_some_and(|&n| is_stack_sign(n)) {
                item.push(chars.next()?);
            } else if c == ',' {
                break;
            } else {
                if c == '-' && dash.is_none() {
                    dash = Some(item.len());
                }
                item.push(c);
            }
        }
        if item.trim().is_empty() {
            continue;
        }
        let Some(dash) = dash else {
            if out.len() == MAX_STACKED_PINS {
                return None;
            }
            out.push(item.trim().to_owned());
            continue;
        };
        let (prefix, start) = split(&item[..dash])?;
        let (end_prefix, end) = split(&item[dash + 1..])?;
        if prefix != end_prefix
            || start > end
            || end - start >= (MAX_STACKED_PINS - out.len()) as u64
        {
            return None;
        }
        out.extend((start..=end).map(|v| format!("{prefix}{v}")));
    }
    (!out.is_empty()).then_some(out)
}

/// Applies a KiCad 6 root `symbol_instances` list (`/<sheet uuid>…/<symbol uuid>` →
/// reference, unit, value, footprint). In those files the symbols' own properties may hold
/// library defaults: the first instance of a symbol sets its designator, and non-empty values
/// and footprints replace the properties (and the power net a power symbol names).
fn apply_legacy_instances(sheets: &mut [Sheet], instances: &[SheetInstance], links: &[Links]) {
    let Some(root) = links.first().filter(|l| !l.legacy.is_empty()) else {
        return;
    };
    let by_path: HashMap<&str, usize> = instances
        .iter()
        .map(|i| (i.path.as_str(), i.sheet))
        .collect();
    let mut by_uid: HashMap<usize, HashMap<String, usize>> = HashMap::new();
    let mut updates = Vec::new();
    for entry in &root.legacy {
        let Some((prefix, uuid)) = entry.path.rsplit_once('/') else {
            continue;
        };
        let inst_path = if prefix.is_empty() { "/" } else { prefix };
        let Some(&sheet) = by_path.get(inst_path) else {
            continue;
        };
        let index = by_uid.entry(sheet).or_insert_with(|| {
            sheets[sheet]
                .symbols
                .iter()
                .enumerate()
                .filter_map(|(i, s)| Some((s.uid.clone()?, i)))
                .collect()
        });
        if let Some(&sym) = index.get(uuid) {
            updates.push((sheet, sym, inst_path.to_owned(), entry));
        }
    }
    let mut done = HashSet::new();
    for (sheet, index, path, entry) in updates {
        let sym = &mut sheets[sheet].symbols[index];
        match entry.unit {
            Some(unit) if unit != sym.unit => {
                sym.instance_units.insert(path.clone(), unit);
            }
            Some(_) => {
                sym.instance_units.remove(&path);
            }
            None => {}
        }
        sym.instance_designators
            .insert(path, entry.reference.clone());
        if done.insert((sheet, index)) {
            set_designator(sym, &entry.reference);
            let fixed = links
                .get(sheet)
                .is_some_and(|l| l.fixed_power.contains(&index));
            if !entry.value.is_empty() && !fixed {
                set_field(sym, "Value", &entry.value);
                sym.value.clone_from(&entry.value);
                sym.properties
                    .insert("Value".to_owned(), entry.value.clone());
            }
            if !entry.footprint.is_empty() {
                set_field(sym, "Footprint", &entry.footprint);
                sym.footprint = Some(entry.footprint.clone());
                sym.properties
                    .insert("Footprint".to_owned(), entry.footprint.clone());
            }
        }
    }
    // Power symbols name their net by the value just set.
    for (sheet, l) in sheets.iter_mut().zip(links) {
        for &(sym, label) in &l.power_labels {
            if let (Some(s), Some(l)) = (sheet.symbols.get(sym), sheet.labels.get_mut(label)) {
                l.text.text.clone_from(&s.value);
            }
        }
    }
}

/// Overrides by parent instance index, variant name, then symbol index in the sheet.
type Overrides<'a> = HashMap<(usize, &'a str), BTreeMap<usize, &'a RawVariant>>;

/// The fitting states imposed by ancestor sheets, and whether any ancestor has data for the variant. Instances are parent-first,
/// so each placement only needs to combine its own settings with one inherited result.
fn sheet_states(
    schematic: &Schematic,
    links: &[Links],
    variant: Option<(&str, &Overrides)>,
) -> Vec<(Exclusions, bool)> {
    let mut states = Vec::with_capacity(schematic.instances.len());
    for inst in &schematic.instances {
        let (Some(parent), Some(symbol)) = (inst.parent, inst.symbol) else {
            states.push((Exclusions::default(), false));
            continue;
        };
        let (mut out, mut touched) = states[parent];
        // Links are recorded in sheet-symbol order, including only non-default settings.
        let settings = &links[schematic.instances[parent].sheet].sheet_states;
        if let Ok(i) = settings.binary_search_by_key(&symbol, |(i, _)| *i) {
            let state = &settings[i].1;
            let base = [
                state.dnp,
                state.exclude_from_bom,
                state.exclude_from_board,
                state.exclude_from_simulation,
            ];
            let raw =
                variant.and_then(|(name, by_sheet)| by_sheet.get(&(parent, name))?.get(&symbol));
            touched |= raw.is_some();
            let own = raw.map_or(base, |v| {
                [
                    v.dnp.unwrap_or(base[0]),
                    v.exclude_from_bom.unwrap_or(base[1]),
                    v.exclude_from_board.unwrap_or(base[2]),
                    v.exclude_from_simulation.unwrap_or(base[3]),
                ]
            });
            for (o, x) in out.iter_mut().zip(own) {
                *o |= x;
            }
        }
        states.push((out, touched));
    }
    states
}

/// Builds the design's variants: the project's (name and description, in its order), then
/// any other variant name the instance data uses. A part gets an entry in a variant when its
/// symbol instance, or a sheet above it, has data for that variant; the entry holds the
/// effective states (the symbol's own, or the variant's, combined with the sheets' above),
/// field overrides and the `symbol_override` as an alternate part.
fn read_variants(
    schematic: &Schematic,
    links: &[Links],
    roots: &HashMap<String, String>,
    placements: &HashMap<(usize, &str), usize>,
    project: &[Variant],
) -> Vec<Variant> {
    // The same file may contain paths for unrelated projects or deleted placements.
    // Resolve each path with overrides once, before discovering any variant names.
    let mut variants = project.to_vec();
    let mut known: HashSet<_> = project.iter().map(|v| v.name.as_str()).collect();
    let mut parts = Overrides::new();
    let mut sheets = Overrides::new();
    for (sheet, link) in links.iter().enumerate() {
        let symbols = link
            .instances
            .iter()
            .flat_map(|(i, raws)| raws.iter().map(move |r| (false, *i, &r.path, &r.variants)));
        let children = link.sheet_states.iter().flat_map(|(i, state)| {
            state
                .variants
                .iter()
                .map(move |(path, vs)| (true, *i, path, vs))
        });
        for (child, symbol, path, changes) in symbols.chain(children) {
            if changes.is_empty() {
                continue;
            }
            let Some(path) = model_path(path, roots) else {
                continue;
            };
            let Some(&instance) = placements.get(&(sheet, path.as_str())) else {
                continue;
            };
            let overrides = if child { &mut sheets } else { &mut parts };
            for raw in changes.iter().filter(|v| !v.name.is_empty()) {
                let name = raw.name.as_str();
                if known.insert(name) {
                    variants.push(Variant::new(name));
                }
                overrides
                    .entry((instance, name))
                    .or_default()
                    .entry(symbol)
                    .or_insert(raw);
            }
        }
    }
    if parts.is_empty() && sheets.is_empty() {
        return variants;
    }
    for variant in &mut variants {
        let name = variant.name.clone();
        let states = sheet_states(schematic, links, Some((&name, &sheets)));
        for (ii, inst) in schematic.instances.iter().enumerate() {
            let sheet = &schematic.sheets[inst.sheet];
            let raws = parts.get(&(ii, name.as_str()));
            let (above, touched) = states[ii];
            if raws.is_none() && !touched {
                continue;
            }
            for (si, sym) in sheet.symbols.iter().enumerate() {
                let raw = raws.and_then(|r| r.get(&si).copied());
                if raw.is_none() && !touched {
                    continue;
                }
                let des = sym.designator_in(&inst.path);
                if des.is_empty() || des.starts_with('#') || sym.power {
                    continue;
                }
                let own = [
                    sym.do_not_populate,
                    sym.exclude_from_bom,
                    sym.exclude_from_board,
                ];
                let own = raw.map_or(own, |v| {
                    [
                        v.dnp.unwrap_or(own[0]),
                        v.exclude_from_bom.unwrap_or(own[1]),
                        v.exclude_from_board.unwrap_or(own[2]),
                    ]
                });
                let part = variant.part_mut(des);
                // The units of one part share its states.
                for (slot, (o, a)) in [
                    &mut part.dnp,
                    &mut part.exclude_from_bom,
                    &mut part.exclude_from_board,
                ]
                .into_iter()
                .zip(own.into_iter().zip(above))
                {
                    *slot = Some(slot.unwrap_or(false) | o | a);
                }
                if let Some(raw) = raw {
                    part.fields
                        .extend(raw.fields.iter().map(|(k, v)| (k.clone(), v.clone())));
                    if let Some(lib_id) = &raw.symbol {
                        part.alternate = Some(AlternatePart {
                            lib_id: lib_id.clone(),
                            library: lib_id.split_once(':').map(|(l, _)| l.to_owned()),
                            ..AlternatePart::default()
                        });
                    }
                }
            }
        }
    }
    variants
}

/// Applies the fitting states of sheets (`dnp`, `in_bom no`, `on_board no`) to the symbols
/// below them, as KiCad does per instance. A symbol takes a state itself
/// when every instance of its sheet lies below a sheet with that state; when only some do, the
/// instances that differ get their own entry in `SchSymbol::instance_states` (KS16), which has no place for the simulation.
fn propagate_sheet_states(schematic: &mut Schematic, links: &[Links]) {
    if links.iter().all(|l| l.sheet_states.is_empty()) {
        return;
    }
    let states = sheet_states(schematic, links, None);
    let mut per_sheet: Vec<Option<[(usize, usize); 4]>> = vec![None; schematic.sheets.len()];
    for (inst, (s, _)) in schematic.instances.iter().zip(&states) {
        let counts = per_sheet[inst.sheet].get_or_insert([(0, 0); 4]);
        for (c, &s) in counts.iter_mut().zip(s) {
            c.0 += usize::from(s);
            c.1 += 1;
        }
    }
    for (sheet, counts) in schematic.sheets.iter_mut().zip(&per_sheet) {
        let Some(counts) = counts else {
            continue;
        };
        for sym in &mut sheet.symbols {
            let flags = [
                &mut sym.do_not_populate,
                &mut sym.exclude_from_bom,
                &mut sym.exclude_from_board,
                &mut sym.exclude_from_simulation,
            ];
            for (flag, (with, all)) in flags.into_iter().zip(counts) {
                *flag |= with == all;
            }
        }
    }
    for (inst, (s, _)) in schematic.instances.iter().zip(&states) {
        for sym in &mut schematic.sheets[inst.sheet].symbols {
            let own = [
                sym.do_not_populate,
                sym.exclude_from_bom,
                sym.exclude_from_board,
            ];
            if own.iter().zip(s).all(|(o, s)| *o || !*s) {
                continue;
            }
            sym.instance_states.insert(
                inst.path.clone(),
                PartStates {
                    dnp: own[0] | s[0],
                    exclude_from_bom: own[1] | s[1],
                    exclude_from_board: own[2] | s[2],
                },
            );
        }
    }
}

/// Fills the `sheet_count` title block key of every sheet, and `sheet_number` for sheets used
/// once, from the page numbers KiCad stores with the sheet symbols and the root.
/// Reused pages are retained per placement rather than as a sheet-wide number.
fn number_pages(
    schematic: &mut Schematic,
    links: &[Links],
    roots: &HashMap<String, String>,
    root_reads: &[(usize, String)],
) {
    let mut pages: HashMap<String, String> = HashMap::new();
    for (sheet, l) in links.iter().enumerate() {
        for (ss, list) in &l.pages {
            let Some(uid) = schematic.sheets[sheet]
                .sheet_symbols
                .get(*ss)
                .and_then(|s| s.uid.as_deref())
            else {
                continue;
            };
            for (path, page) in list {
                if let Some(parent) = model_path(path, roots) {
                    pages.insert(join_path(&parent, uid), page.clone());
                }
            }
        }
    }
    for (read, prefix) in root_reads {
        for (path, page) in &links[*read].sheet_pages {
            let path = path.trim_end_matches('/');
            if path.is_empty() {
                pages.insert(prefix.clone(), page.clone());
            } else if prefix == "/" {
                // KiCad 6 roots list every sheet, by paths without the root UUID.
                pages.entry(path.to_owned()).or_insert_with(|| page.clone());
            }
        }
    }
    let total = schematic.instances.len();
    let mut uses: HashMap<usize, Vec<&str>> = HashMap::new();
    for inst in &schematic.instances {
        uses.entry(inst.sheet).or_default().push(&inst.path);
    }
    for (i, sheet) in schematic.sheets.iter_mut().enumerate() {
        sheet
            .title_block
            .insert("sheet_count".to_owned(), total.to_string());
        if let Some([path]) = uses.get(&i).map(Vec::as_slice)
            && let Some(number) = pages.get(*path)
        {
            sheet
                .title_block
                .insert("sheet_number".to_owned(), number.clone());
        }
    }
    // Instances are built parent first. Keep the UUID path for lookups and
    // the human-readable hierarchy for the drawing sheet. A parent name may
    // occur in many paths, so bound the total amount of expanded display text.
    let mut remaining = 16 * 1024 * 1024usize;
    for inst in &schematic.instances {
        let Some(parent) = inst.parent else {
            continue;
        };
        let parent = &schematic.instances[parent];
        let prefix = if parent.parent.is_none() {
            "/"
        } else {
            schematic.sheets[parent.sheet].display_path_in(&parent.path)
        };
        let length = prefix.len() + inst.name.len() + 1;
        let display = if length <= remaining && prefix.starts_with('/') {
            remaining -= length;
            format!("{prefix}{}/", inst.name)
        } else {
            String::new()
        };
        let page = (uses[&inst.sheet].len() > 1)
            .then(|| pages.remove(&inst.path))
            .flatten();
        schematic.sheets[inst.sheet].set_instance_page(&inst.path, display, page);
    }
}

/// The value of a text variable on a sheet with the title block `tb`, in the file `file`.
fn sheet_var<'a, 'p: 'a>(
    tb: &'a BTreeMap<String, String>,
    file: &'a str,
    project: &dyn Fn(&str) -> Option<&'p str>,
    name: &str,
) -> Option<&'a str> {
    match name {
        "#" => tb.get("sheet_number").map(String::as_str),
        "##" => tb.get("sheet_count").map(String::as_str),
        "FILENAME" => Some(file),
        // Files leave out the title block fields that are not set, so these are known and blank.
        _ => common::title_block_var(tb, name)
            .filter(|value| !value.is_empty())
            .or_else(|| project(name))
            .or_else(|| common::is_title_block_var(name).then_some("")),
    }
}

/// Expands the texts of a schematic within one budget.
struct Expansion {
    /// What texts may still grow by, in bytes.
    left: usize,
    /// The work of all texts, and the texts left as written because of a limit.
    work: common::Expansion,
}

impl Expansion {
    fn expand<'a>(&mut self, text: &mut String, lookup: &dyn Fn(&str) -> Option<&'a str>) {
        if self.left == 0 {
            self.work.too_large += usize::from(text.contains("${"));
            return;
        }
        if let Some(new) = common::expand_vars(text, lookup, &mut self.work) {
            let grown = new.len().saturating_sub(text.len());
            self.left = self.left.saturating_sub(grown);
            *text = new;
        }
    }
}

/// Resolves text variables where the answer does not depend on the sheet instance: project
/// variables (`.kicad_pro` `text_variables`), `${PROJECTNAME}`, the title block (`${TITLE}`,
/// `${REVISION}`, `${ISSUE_DATE}`, `${COMPANY}`, `${COMMENT1}`…), `${FILENAME}`, `${##}` and,
/// for a sheet used once, `${#}` in title blocks, free text and text boxes; and in symbol
/// fields, the symbol's own fields by name first. Unknown variables (`${SHEETNAME}`,
/// `${INTERSHEET_REFS}`, …) stay as written for an instance-aware consumer, and so does
/// `${REFERENCE}` of a symbol whose instances have different designators.
/// Labels are not changed: their text is the net name.
fn expand_text_variables(
    schematic: &mut Schematic,
    project_name: &str,
    variables: &BTreeMap<String, String>,
    links: &mut [Links],
) {
    let mut texts = Expansion {
        left: MAX_EXPANDED_TEXTS,
        work: common::Expansion::default(),
    };
    let project = |name: &str| -> Option<&str> {
        if name == "PROJECTNAME" {
            return Some(project_name);
        }
        variables.get(name).map(String::as_str)
    };
    for (sheet, link) in schematic.sheets.iter_mut().zip(links) {
        let file = sheet
            .file_name
            .rsplit('/')
            .next()
            .unwrap_or(&sheet.file_name);
        // Its fields see each other as written; a field that names itself ends after a few rounds.
        let written = sheet.title_block.clone();
        let tb = &written;
        let written_vars = |name: &str| sheet_var(tb, file, &project, name);
        for value in sheet.title_block.values_mut() {
            texts.expand(value, &written_vars);
        }
        let tb = &sheet.title_block;
        let sheet_vars = |name: &str| sheet_var(tb, file, &project, name);
        let drawn = sheet
            .texts
            .iter_mut()
            .chain(sheet.hyperlinks.iter_mut().map(|h| &mut h.text))
            .chain(sheet.text_boxes.iter_mut().map(|b| &mut b.text));
        for t in drawn {
            texts.expand(&mut t.text, &sheet_vars);
        }
        for sym in &mut sheet.symbols {
            let properties = &sym.properties;
            // The drawing knows the instance, and fills the designator in there.
            let mut designators = sym.instance_designators.values();
            let first = designators.next();
            let several = designators.any(|d| Some(d) != first);
            let lookup = |name: &str| -> Option<&str> {
                if several && name.eq_ignore_ascii_case("REFERENCE") {
                    return None;
                }
                properties
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.as_str())
                    .or_else(|| sheet_vars(name))
            };
            let drawn = sym
                .fields
                .iter_mut()
                .map(|f| &mut f.text)
                .chain(sym.text_boxes.iter_mut().map(|b| &mut b.text));
            for t in drawn {
                texts.expand(&mut t.text, &lookup);
            }
        }
        let too_large = std::mem::take(&mut texts.work.too_large);
        if too_large > 0 {
            let what = "text variable expansion too large";
            link.notes.add(UNSUPPORTED, what, too_large, None, || None);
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
fn resolve_instances(
    sheet: &mut Sheet,
    links: &Links,
    roots: &HashMap<String, String>,
    active: impl Fn(&str) -> bool,
) {
    for (index, paths) in &links.instances {
        let Some(sym) = sheet.symbols.get_mut(*index) else {
            continue;
        };
        // A path listed twice takes its last entry for both reference and unit, as KiCad
        // replaces the instance of that path.
        let mut first = None;
        for raw in paths {
            let Some(path) = model_path(&raw.path, roots).filter(|path| active(path)) else {
                continue;
            };
            match raw.unit {
                Some(unit) if unit != sym.unit => {
                    sym.instance_units.insert(path.clone(), unit);
                }
                Some(_) => {
                    sym.instance_units.remove(&path);
                }
                None => {}
            }
            if let Some(reference) = &raw.reference {
                first.get_or_insert_with(|| path.clone());
                sym.instance_designators.insert(path, reference.clone());
            }
        }
        if let Some(reference) = first.and_then(|path| sym.instance_designators.get(&path)) {
            let reference = reference.clone();
            set_designator(sym, &reference);
        }
    }
}

fn set_designator(sym: &mut SchSymbol, reference: &str) {
    sym.designator = reference.to_owned();
    sym.properties
        .insert("Reference".to_owned(), reference.to_owned());
    set_field(sym, "Reference", reference);
}

/// KiCad updates its own named field only. A user field called `Comment`
/// or `Designator` can share a model role but is independent of the override.
/// The drawing code adds the label when `Field::show_name` is set.
fn set_field(sym: &mut SchSymbol, name: &str, value: &str) {
    for f in &mut sym.fields {
        if f.name == name {
            value.clone_into(&mut f.text.text);
        }
    }
}

/// The two corners of a text box as parsed (`start`/`end`, or `at` plus `size`, where a size
/// may be negative).
fn text_box_corners(n: &Node) -> Option<(Point, Point)> {
    if let (Some(s), Some(e)) = (common::point(n, "start"), common::point(n, "end")) {
        return Some((s, e));
    }
    let (at, _) = common::at(n);
    let size = n.child("size")?;
    let size = Point::new(
        common::board_mm(size.arg_f64(0)?),
        -common::board_mm(size.arg_f64(1)?),
    );
    Some((at, at + size))
}

/// A text box's `(margins l t r b)`, or KiCad's margin for files written before margins were
/// saved: for a symbol (`lib`) text box 0.8 times the text height, for a
/// sheet text box half the border width plus three quarters of the text height.
fn text_box_margins(n: &Node, text_height: Coord, lib: bool) -> BoxMargins {
    if let Some(m) = n.child("margins") {
        let v = |i| common::board_mm(m.arg_f64(i).unwrap_or(0.0));
        return BoxMargins {
            left: v(0),
            top: v(1),
            right: v(2),
            bottom: v(3),
        };
    }
    if lib {
        return BoxMargins::uniform((text_height as f64 * 0.8).round() as Coord);
    }
    let width = n
        .child("stroke")
        .and_then(|s| common::length(s, "width"))
        .unwrap_or(DEFAULT_LINE_WIDTH);
    BoxMargins::uniform(
        (width as f64 / 2.0).round() as Coord + (text_height as f64 * 0.75).round() as Coord,
    )
}

/// A text box with corners `a` and `b` (any order) whose text is anchored by its justification
/// inside the margins, as KiCad places it. Text reads horizontally
/// or upwards (0° or 90°).
fn anchored_text_box(
    a: Point,
    b: Point,
    margins: BoxMargins,
    mut t: Text,
    stroke: Stroke,
    fill: Fill,
) -> SchTextBox {
    let (min, max) = (
        Point::new(a.x.min(b.x), a.y.min(b.y)),
        Point::new(a.x.max(b.x), a.y.max(b.y)),
    );
    let BoxMargins {
        left,
        top,
        right,
        bottom,
    } = margins;
    let vertical = (t.rotation.rem_euclid(180.0) - 90.0).abs() < 1.0;
    let mid = Point::new(min.x + (max.x - min.x) / 2, min.y + (max.y - min.y) / 2);
    // Y-up: the box's top edge is `max.y`.
    t.position = if vertical {
        Point::new(
            match t.style.v_align {
                VAlign::Top => min.x + left,
                VAlign::Middle => mid.x,
                VAlign::Bottom => max.x - right,
            },
            match t.style.h_align {
                HAlign::Left => min.y + bottom,
                HAlign::Center => mid.y,
                HAlign::Right => max.y - top,
            },
        )
    } else {
        Point::new(
            match t.style.h_align {
                HAlign::Left => min.x + left,
                HAlign::Center => mid.x,
                HAlign::Right => max.x - right,
            },
            match t.style.v_align {
                VAlign::Top => max.y - top,
                VAlign::Middle => mid.y,
                VAlign::Bottom => min.y + bottom,
            },
        )
    };
    t.rotation = if vertical { 90.0 } else { 0.0 };
    SchTextBox {
        min,
        max,
        margins,
        text: t,
        stroke,
        fill,
    }
}

/// Diagnostic code for item kinds the reader skips.
const SKIPPED: &str = "kicad.sch.skipped";
/// Diagnostic code for numbers that are replaced because they do not parse or are too large.
const INVALID_NUMBER: &str = "kicad.sch.invalid-number";
/// Diagnostic code for words that are replaced because KiCad has none such.
const UNKNOWN_VALUE: &str = "kicad.sch.unknown-value";
/// Diagnostic code for details of read items the model cannot carry.
const UNSUPPORTED: &str = "kicad.sch.unsupported";
/// Diagnostic code for custom properties of a placed pin that KiCad 11.0.0-rc1 does not read.
const PIN_PROPERTIES: &str = "kicad.sch.pin-properties-dropped";
/// Diagnostic code for text after the end of the document.
const TRAILING: &str = "kicad.sch.trailing-text";
/// The version assumed for a file that names none: the newest rules apply.
const LATEST: u32 = u32::MAX;
/// From this format on, a variant's `in_bom` means "in the BOM" (before, it held the
/// exclusion).
const VARIANT_IN_BOM_FIXED: u32 = 20_260_306;
/// From this format on, `~` is a literal name or value, not "empty".
pub(crate) const LITERAL_TILDE: u32 = 20_250_318;
/// Before this format, KiCad renames a legacy power symbol's value to its hidden power pin's
/// name when loading.
const POWER_VALUE_FIX_BEFORE: u32 = 20_230_221;
/// Most pins one stacked pin number may expand to; longer lists stay as written.
const MAX_STACKED_PINS: usize = 4096;
/// Most pins and other-unit body items one file may produce, so that stacked pin numbers
/// and unit bodies, each bounded on its own, cannot multiply a small file into gigabytes.
/// Past it a stacked pin stays one pin with its number as written, and further unit bodies
/// are left out. In a symbol library every body and field counts, and past it a symbol is read
/// without its body.
pub(crate) const MAX_EXPANDED_ITEMS: usize = 1 << 19;
/// Most body items (points of drawings, pins and pads, texts) that the placed symbols of a
/// schematic may have together, all its sheets counted. Several times what large real designs draw, and
/// a few hundred megabytes.
const MAX_PLACED_ITEMS: usize = 1 << 21;
/// Most bytes that text variables may add to a schematic. Each text has its own limit
/// ([`common::MAX_EXPANDED_TEXT`]), but many texts can name one long variable.
const MAX_EXPANDED_TEXTS: usize = 16 << 20;
/// Bytes of text that count as one item of [`MAX_EXPANDED_ITEMS`], about the size of a point or
/// a short text; shorter texts count with their pin or field.
const TEXT_ITEM: usize = 64;
/// The note for symbols of a library past [`MAX_EXPANDED_ITEMS`].
const LIBRARY_BUDGET: &str = "symbol bodies over the file's budget omitted";
/// The note for derived symbols of a library past [`MAX_EXPANDED_ITEMS`] inherited fields.
const INHERITANCE_BUDGET: &str = "inherited symbol fields over the file's budget omitted";
/// The note for [`MAX_PLACED_ITEMS`].
const PLACED_BUDGET: &str = "placed symbol bodies over the schematic's budget omitted";
/// The note for [`MAX_EXPANDED_ITEMS`].
const EXPANSION_BUDGET: &str = "pin and unit expansion over the file's budget (stacked pins kept as written, unit bodies omitted)";
/// Up to this format (KiCad 6), library arcs over 180° are redrawn the short way round.
pub(crate) const LEGACY_ARC_FIX_UNTIL: u32 = 20_230_121;
/// Library arcs over this many degrees are redrawn; the degree above half a turn allows for a
/// middle point rounded to 0.1 µm or 0.1 mil.
const LEGACY_ARC_OVER: f64 = 181.0;
/// Up to this format, sheet graphic lines of the default style were dashed.
const DASHED_DEFAULT_UNTIL: u32 = 20_211_123;
/// Up to this format, embedded images were sized at 300 pixels per inch.
const IMAGE_300_PPI_UNTIL: u32 = 20_230_121;
/// From this format on, an image's density is used unrounded (pixels per centimetre).
const IMAGE_EXACT_PPI_FROM: u32 = 20_260_623;
/// KiCad's default schematic line width, 6 mil.
const DEFAULT_LINE_WIDTH: Coord = 152_400;

/// Base64 as KiCad writes it, also accepting payloads without padding.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The `(version N)` of a file; [`LATEST`] when absent.
pub(crate) fn file_version(root: &Node) -> u32 {
    root.number("version")
        .filter(|v| *v >= 0.0 && *v < f64::from(u32::MAX))
        .map_or(LATEST, |v| v as u32)
}

/// What a text adds to [`MAX_EXPANDED_ITEMS`] beside its pin or field.
fn text_items(text: &str) -> usize {
    text.len() / TEXT_ITEM
}

/// The items of a body without its pins: its graphics by their points, and long pin names.
fn body_items(graphics: &[SchGraphic], pins: &[Pin]) -> usize {
    let points = |g: &SchGraphic| match &g.shape {
        Shape::Polyline { points } => points.len().max(1),
        Shape::Polygon(p) => p.outline.segments.len().max(1),
        _ => 1,
    };
    graphics.iter().map(points).sum::<usize>()
        + pins.iter().map(|p| text_items(&p.name)).sum::<usize>()
}

/// The pins, the pads each is mapped to and their custom properties.
fn pin_items(pins: &[Pin]) -> usize {
    let custom = |p: &Pin| custom_items(p.custom.as_deref());
    pins.iter()
        .map(|p| 1 + p.pad_numbers.len() + custom(p))
        .sum()
}

/// What custom properties add to a budget, since every placement copies those of its library symbol.
fn custom_items(custom: Option<&CustomProperties>) -> usize {
    let sides = custom.into_iter().flat_map(|c| [&c.own, &c.library]);
    let texts = sides
        .flatten()
        .map(|(k, v)| 1 + text_items(k) + text_items(v));
    texts.sum()
}

/// A property that KiCad keeps on an item without drawing it (format 20261130 and before).
pub(crate) const CUSTOM_PROPERTY: &str = "custom_property";

/// The custom properties of an item. KiCad keeps the last of two with one key.
pub(crate) fn custom_properties(n: &Node) -> BTreeMap<String, String> {
    let pairs = n.children(CUSTOM_PROPERTY);
    let pairs = pairs.filter_map(|p| Some((p.arg_str(0)?.to_owned(), p.arg_str(1)?.to_owned())));
    pairs.collect()
}

fn with_library(
    own: BTreeMap<String, String>,
    library: &BTreeMap<String, String>,
) -> Option<Box<CustomProperties>> {
    let library = library.clone();
    (!own.is_empty() || !library.is_empty()).then(|| Box::new(CustomProperties { own, library }))
}

/// A text of the sheet: KiCad draws every schematic text and label (hidden flags and the
/// `mirror` justification are ignored).
fn sheet_text(n: &Node, version: u32) -> Text {
    let text = new_overbars(n.arg_str(0).unwrap_or(""), version);
    let mut t = sch_text(n, &text, version);
    t.visible = true;
    t
}

/// The direction a label points, as KiCad reads it: the angle kept
/// upright (180° reads as 0°, 270° as 90°), turned half round when the text is justified
/// right. A label drawn pointing left is written either way, `180` or `0` with `justify
/// right`. Angles off the right angles are kept.
fn label_direction(n: &Node, angle: f64) -> f64 {
    let a = normalize_degrees(angle);
    let quarter = (a / 90.0).round();
    if (a - quarter * 90.0).abs() > 1e-6 {
        return angle;
    }
    let upright = if quarter as i64 % 2 == 0 { 0.0 } else { 90.0 };
    let right = n
        .child("effects")
        .and_then(|e| e.child("justify"))
        .is_some_and(|j| j.has_atom("right"));
    if right { upright + 180.0 } else { upright }
}

/// [`common::text`] without the `mirror` justification, which schematics ignore.
fn sch_text(n: &Node, content: &str, version: u32) -> Text {
    let mut t = common::text(n, content, u64::from(version));
    t.style.mirrored = false;
    t
}

/// Before this format, `~CS~` drew an overbar over `CS`; from it on, `~{CS}` does.
const FIRST_NEW_OVERBARS: u32 = 20_210_606;

/// `text` with the overbars of a file older than [`FIRST_NEW_OVERBARS`] in the later notation.
pub(crate) fn new_overbars(text: &str, version: u32) -> std::borrow::Cow<'_, str> {
    if version < FIRST_NEW_OVERBARS && text.contains('~') {
        common::convert_overbars(text).into()
    } else {
        text.into()
    }
}

/// Whether a label's field holds the pages the label appears on, which KiCad fills in itself.
/// KiCad 6 spelled the name out.
fn is_intersheet_refs(name: &str) -> bool {
    matches!(name, "Intersheetrefs" | "Intersheet References")
}

/// What a field of a label or a sheet shows: its value, after its name when it says so. These
/// fields become plain texts, which have no flag for it.
fn shown_value<'a>(p: &Node, name: &str, value: &'a str) -> std::borrow::Cow<'a, str> {
    if p.flag("show_name") {
        format!("{name}: {value}").into()
    } else {
        value.into()
    }
}

/// The text of a symbol field: the value alone, already unescaped. A field that shows its
/// name (`show_name`) says so in `Field::show_name`; the drawing adds the name (KS17).
fn field_text(p: &Node, value: &str, version: u32) -> Text {
    let (position, rotation) = common::at(p);
    let (mut style, visible) = common::effects(p, u64::from(version));
    style.mirrored = false;
    let text = value.to_owned();
    Text {
        text,
        position,
        rotation,
        style,
        visible,
    }
}

/// Only slashes have a legacy escape in a library ID. Other braces are literal.
pub(crate) fn symbol_id(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.contains("{slash}") {
        raw.replace("{slash}", "/").into()
    } else {
        raw.into()
    }
}

/// The value can name a net. Other fields can hold a `~` in a path or address.
pub(crate) fn field_value(name: &str, raw: &str, version: u32) -> String {
    if name == "Value" {
        property_value(&new_overbars(raw, version), version)
    } else {
        property_value(raw, version)
    }
}

/// KiCad treats a lone `~` as an empty field in files older than 20250318.
pub(crate) fn property_value(s: &str, version: u32) -> String {
    if version < LITERAL_TILDE && s == "~" {
        String::new()
    } else {
        common::unescape_text(s)
    }
}

/// Records a symbol property: the designator, value and footprint it names, the canonical
/// `description` / `datasheet` keys, and the property under its own name.
fn apply_property(sym: &mut SchSymbol, key: &str, value: &str) {
    match key {
        "Reference" => sym.designator = value.to_owned(),
        "Value" => sym.value = value.to_owned(),
        // As written, library prefix included (`Lib:Name`); the board reader keeps the
        // library apart (`Component.footprint` = `Name`, `Component.library` = `Lib`).
        "Footprint" if !value.is_empty() => sym.footprint = Some(value.to_owned()),
        _ => {}
    }
    let canonical = match key {
        // `ki_description` is the name before format 20230620.
        "Description" | "ki_description" => Some("description"),
        "Datasheet" => Some("datasheet"),
        _ => None,
    };
    if let Some(c) = canonical
        && !value.is_empty()
        && value != "~"
    {
        sym.properties.insert(c.to_owned(), value.to_owned());
    }
    sym.properties.insert(key.to_owned(), value.to_owned());
}

/// KiCad's default stem length of a directive label, 100 mil.
const DIRECTIVE_PIN_LENGTH: Coord = 2_540_000;
/// The size of a directive label's flag, 20 mil. The flags are given in it.
const DIRECTIVE_FLAG: f64 = 508_000.0;

/// The stem and the flag of a directive label at `anchor` (KT-SCH-2.4): a line, then a closed
/// figure `length` away, up for the direction 0, left for 90, down for 180, right for 270.
fn directive_flag(anchor: Point, angle: f64, shape: &str, length: Coord) -> Vec<SchGraphic> {
    // Half sizes along and across the stem, and the corners in them; none for a circle.
    let (along, across, corners, fill): (f64, f64, &[(f64, f64)], Fill) = match shape {
        "round" => (1.0, 1.0, &[], Fill::None),
        "dot" => (0.7, 0.7, &[], Fill::Outline),
        "diamond" => {
            let tips = &[(-1.0, 0.0), (0.0, 1.0), (1.0, 0.0), (0.0, -1.0)];
            (1.0, 2.0, tips, Fill::None)
        }
        "rectangle" => {
            let corners = &[(-1.0, -1.0), (-1.0, 1.0), (1.0, 1.0), (1.0, -1.0)];
            (0.8, 1.6, corners, Fill::None)
        }
        _ => return Vec::new(),
    };
    let (along, across) = (along * DIRECTIVE_FLAG, across * DIRECTIVE_FLAG);
    let direction = (angle / 90.0).round() * 90.0;
    let centre = length as f64;
    // A point by its distance along the stem and to the right of it.
    let at = |forward: f64, right: f64| {
        anchor + Point::from_f64(right, forward).rotated(Point::ZERO, direction)
    };
    let stem = Shape::Polyline {
        points: vec![anchor, at(centre - along, 0.0)],
    };
    let flag = if corners.is_empty() {
        Shape::Circle {
            center: at(centre, 0.0),
            radius: along.round() as Coord,
        }
    } else {
        let closed = corners.iter().chain(corners.first());
        Shape::Polyline {
            points: closed
                .map(|&(a, b)| at(centre + a * along, b * across))
                .collect(),
        }
    };
    let stroke = Stroke {
        width: DEFAULT_LINE_WIDTH,
        ..Stroke::default()
    };
    [(stem, Fill::None), (flag, fill)]
        .map(|(shape, fill)| SchGraphic {
            shape,
            stroke,
            fill,
        })
        .into()
}

/// The outline of a label, global label or sheet pin.
pub(crate) fn label_shape(token: Option<&str>) -> Option<LabelShape> {
    Some(match token? {
        "input" => LabelShape::Input,
        "output" => LabelShape::Output,
        "bidirectional" => LabelShape::Bidirectional,
        "tri_state" => LabelShape::TriState,
        "passive" => LabelShape::Passive,
        "dot" => LabelShape::PowerCircle,
        _ => return None,
    })
}

/// Whether an item of a library symbol is one of its drawings: one that the reader gives as a graphic.
pub(crate) fn draws(item: &Node, version: u32) -> bool {
    let private = item
        .arg(0)
        .is_some_and(|a| matches!(a, Node::Atom("private")));
    let kind = item.head().is_some_and(|head| DRAWINGS.contains(&head));
    kind && !private && sch_shape(item, true, version).is_some()
}

/// The items of a library symbol that are drawings.
const DRAWINGS: [&str; 7] = [
    "polyline",
    "rectangle",
    "circle",
    "arc",
    "bezier",
    "ellipse",
    "ellipse_arc",
];

/// The shape of a schematic drawing in the parsed (Y-flipped) frame. Adds what only
/// schematics have to [`common::shape`]: pre-6.0 library arcs given by centre and end points,
/// ellipses and elliptical arcs, and KiCad 7's fix of KiCad 6 library arcs. `lib` says whether
/// the file frame is a library symbol's (Y-up); `version` is the file's format.
fn sch_shape(n: &Node, lib: bool, version: u32) -> Option<Shape> {
    match n.head()? {
        // KiCad 6 libraries (up to 20230121) may carry the midpoint of an arc on the wrong
        // side: KiCad 7+ draws such an arc of more than 180° the short way between the same
        // ends. For half a turn neither way is shorter, and rounded coordinates give a little
        // more than 180°, so the middle point decides there.
        "arc" if lib && version <= LEGACY_ARC_FIX_UNTIL && n.child("mid").is_some() => {
            match common::shape(n)? {
                Shape::Arc {
                    center,
                    radius,
                    start_angle,
                    sweep,
                } if sweep.abs() > LEGACY_ARC_OVER => Some(Shape::Arc {
                    center,
                    radius,
                    start_angle,
                    sweep: sweep - sweep.signum() * 360.0,
                }),
                other => Some(other),
            }
        }
        "arc" if n.child("mid").is_none() => {
            let Some(center) = n.child("radius").and_then(|r| common::point(r, "at")) else {
                return common::shape(n);
            };
            // `(radius (at …) (length …) (angles …))`: the arc runs between the end points on
            // the side that spans at most half a turn.
            let start = common::point(n, "start")?;
            let end = common::point(n, "end")?;
            let turn = (end.angle_from(center) - start.angle_from(center)).rem_euclid(360.0);
            Some(Shape::arc_from_points(center, start, end, turn <= 180.0))
        }
        "ellipse" | "ellipse_arc" => {
            // KiCad keeps the angles in its Y-down frame, for sheet and library items alike:
            // +X turns towards +Y, clockwise on screen. The parsed frame
            // of a library item is that Y-down frame (the symbol transform flips it back); a
            // sheet item's parsed frame is the model's Y-up one, where the angle changes sign.
            let rotation = n
                .number("rotation_angle")
                .filter(|a| a.is_finite())
                .unwrap_or(0.0);
            let center = common::point(n, "center")?;
            let major = common::length(n, "major_radius")?.max(0);
            let minor = common::length(n, "minor_radius")?.max(0);
            if n.is("ellipse") {
                return Some(Shape::Ellipse {
                    center,
                    radius_x: major,
                    radius_y: minor,
                    rotation: normalize_degrees(if lib { rotation } else { -rotation }),
                });
            }
            let angle = |name| n.number(name).filter(|a: &f64| a.is_finite());
            Some(Shape::Polyline {
                points: common::ellipse_arc_points(
                    center,
                    (major, minor),
                    rotation,
                    (
                        angle("start_angle").unwrap_or(0.0),
                        angle("end_angle").unwrap_or(360.0),
                    ),
                    if lib { 1.0 } else { -1.0 },
                ),
            })
        }
        _ => common::shape(n),
    }
}

fn wire(n: &Node) -> Wire {
    Wire {
        points: common::pts(n),
        stroke: common::stroke(n),
    }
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
    let size = Size::new(common::board_mm(w), common::board_mm(h));
    (size.width > 0 && size.height > 0).then_some(size)
}

/// What the header of an embedded image says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageInfo {
    /// MIME type, `application/octet-stream` when unknown.
    pub mime: &'static str,
    /// Width and height in pixels.
    pub pixels: Option<(u32, u32)>,
    /// Resolution stored in the file.
    pub density: Option<Density>,
}

/// An image resolution as the file stores it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Density {
    /// Pixels per centimetre (PNG `pHYs` in pixels per metre / 100, JFIF unit 2).
    PerCm(f64),
    /// Pixels per inch, or per unit of an unspecified unit (JFIF units 1 and 0).
    PerInch(f64),
}

impl ImageInfo {
    /// The pixels per inch KiCad sizes the image with in a file of format `version`: 300 up to
    /// 20230121; then the image's own density, whose pixels per centimetre were truncated to
    /// an integer before 20260623; 300 when the image has none.
    pub fn ppi(&self, version: u32) -> f64 {
        const DEFAULT: f64 = 300.0;
        if version <= IMAGE_300_PPI_UNTIL {
            return DEFAULT;
        }
        let exact = match self.density {
            Some(Density::PerCm(d)) if d > 1.0 => (d * 2.54).round(),
            Some(Density::PerInch(d)) if d > 1.0 => d.round(),
            _ => DEFAULT,
        };
        if version >= IMAGE_EXACT_PPI_FROM {
            return exact;
        }
        match self.density {
            Some(Density::PerCm(d)) if d.trunc() > 1.0 => (d.trunc() * 2.54).round(),
            Some(Density::PerInch(d)) if d.trunc() > 1.0 => d.trunc(),
            _ => exact,
        }
    }
}

/// Reads the MIME type, pixel size and resolution of an image from its header.
pub fn image_info(data: &[u8]) -> ImageInfo {
    let mut info = ImageInfo {
        mime: "application/octet-stream",
        pixels: None,
        density: None,
    };
    let be16 = |b: &[u8]| u32::from(u16::from_be_bytes([b[0], b[1]]));
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 24 {
        info.mime = "image/png";
        info.pixels = Some((be32(&data[16..]), be32(&data[20..])));
        // Walk the chunks up to the image data looking for `pHYs`.
        let mut chunks = &data[8..];
        while let Some((head, rest)) = chunks.split_at_checked(8) {
            let Some((body, tail)) = rest.split_at_checked(be32(head) as usize) else {
                break;
            };
            match &head[4..] {
                b"pHYs" => {
                    if body.len() == 9 && body[8] == 1 {
                        info.density = Some(Density::PerCm(f64::from(be32(body)) / 100.0));
                    }
                    break;
                }
                b"IDAT" | b"IEND" => break,
                _ => {}
            }
            // Each chunk ends with a four-byte CRC outside the declared length.
            let Some(next) = tail.get(4..) else {
                break;
            };
            chunks = next;
        }
    } else if data.starts_with(&[0xFF, 0xD8]) {
        info.mime = "image/jpeg";
        // Walk the marker segments: JFIF density in APP0, size in the start of frame.
        let mut pos = 2;
        while let Some(&[0xFF, marker, h, l]) = data.get(pos..pos + 4) {
            let len = be16(&[h, l]) as usize;
            let body = data
                .get(pos + 4..(pos + 2 + len).min(data.len()))
                .unwrap_or(&[]);
            match marker {
                0xE0 if body.len() >= 12 && body.starts_with(b"JFIF\0") => {
                    let d = f64::from(be16(&body[8..]));
                    info.density = Some(match body[7] {
                        2 => Density::PerCm(d),
                        _ => Density::PerInch(d),
                    });
                }
                0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) && body.len() >= 5 => {
                    info.pixels = Some((be16(&body[3..]), be16(&body[1..])));
                    break;
                }
                0xD9 | 0xDA => break,
                _ => {}
            }
            pos += 2 + len;
        }
    } else if data.starts_with(b"BM") && data.len() >= 26 {
        let w = u32::from_le_bytes([data[18], data[19], data[20], data[21]]);
        let h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
        info.mime = "image/bmp";
        info.pixels = Some((w, h));
    } else if data.starts_with(b"GIF8") && data.len() >= 10 {
        info.mime = "image/gif";
        info.pixels = Some((
            u32::from(u16::from_le_bytes([data[6], data[7]])),
            u32::from(u16::from_le_bytes([data[8], data[9]])),
        ));
    }
    info
}

/// The references a placed symbol goes by: those of its instance paths, then its Reference
/// property.
pub(crate) fn instance_references<'n>(n: &'n Node<'n>) -> impl Iterator<Item = &'n str> {
    n.child("instances")
        .into_iter()
        .flat_map(|i| i.children("project"))
        .flat_map(|p| p.children("path"))
        .filter_map(|p| p.value("reference"))
        .chain(
            n.children("property")
                .filter_map(property_parts)
                .find_map(|(_, key, v)| (key == "Reference").then_some(v)),
        )
}

/// The `pin_map_override` of each placed unit-1 symbol of a sheet, by each of its references;
/// the first placement of a reference wins, as KiCad takes the first sibling it finds.
fn unit_one_overrides<'s>(root: &'s Node<'s>) -> HashMap<&'s str, &'s Node<'s>> {
    let mut out = HashMap::new();
    for n in root.children("symbol") {
        if n.number("unit").is_some_and(|u| u.round() as i64 != 1) {
            continue;
        }
        let Some(over) = n.child("pin_map_override") else {
            continue;
        };
        for reference in instance_references(n) {
            out.entry(reference).or_insert(over);
        }
    }
    out
}

/// Whether the polygon `outline` and the box meet: one contains a point of the other, or
/// their edges cross.
fn polygon_meets_box(outline: &[Point], bbox: &BBox) -> bool {
    if outline.len() < 3 || bbox.is_empty() {
        return false;
    }
    let inside_box = |p: &Point| {
        p.x >= bbox.min.x && p.x <= bbox.max.x && p.y >= bbox.min.y && p.y <= bbox.max.y
    };
    if outline.iter().any(inside_box) {
        return true;
    }
    let corners = [
        bbox.min,
        Point::new(bbox.max.x, bbox.min.y),
        bbox.max,
        Point::new(bbox.min.x, bbox.max.y),
    ];
    // Even-odd test of one corner; with no vertex inside the box, the box is either wholly
    // inside the polygon, or outside it unless an edge crosses it.
    let p = corners[0];
    let mut inside = false;
    for (i, &a) in outline.iter().enumerate() {
        let b = outline[(i + 1) % outline.len()];
        if (a.y > p.y) != (b.y > p.y) {
            let t = (p.y - a.y) as f64 / (b.y - a.y) as f64;
            if p.x as f64 <= a.x as f64 + t * (b.x - a.x) as f64 {
                inside = !inside;
            }
        }
    }
    if inside {
        return true;
    }
    let cross = |a: Point, b: Point, p: Point| {
        i128::from(b.x - a.x) * i128::from(p.y - a.y)
            - i128::from(b.y - a.y) * i128::from(p.x - a.x)
    };
    let crosses = |a: Point, b: Point, c: Point, d: Point| {
        let (d1, d2) = (cross(a, b, c), cross(a, b, d));
        let (d3, d4) = (cross(c, d, a), cross(c, d, b));
        let overlap = a.x.min(b.x) <= c.x.max(d.x)
            && c.x.min(d.x) <= a.x.max(b.x)
            && a.y.min(b.y) <= c.y.max(d.y)
            && c.y.min(d.y) <= a.y.max(b.y);
        overlap && d1.signum() * d2.signum() <= 0 && d3.signum() * d4.signum() <= 0
    };
    outline.iter().enumerate().any(|(i, &a)| {
        let b = outline[(i + 1) % outline.len()];
        (0..4).any(|k| crosses(a, b, corners[k], corners[(k + 1) % 4]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(rotation: f64, h: HAlign, v: VAlign) -> Text {
        let mut t = common::text(
            &sexpr::parse("(property \"Value\" \"1k\")").unwrap(),
            "1k",
            u64::MAX,
        );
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
    fn a_placement_past_the_budget_keeps_only_its_own_properties() {
        let text = r#"(kicad_sch (version 20261130)
            (lib_symbols (symbol "L:S" (custom_property "library" "large")))
            (symbol (lib_id "L:S") (custom_property "local" "first"))
            (symbol (lib_id "L:S") (custom_property "local" "second")))"#;
        let mut placed = MAX_PLACED_ITEMS - 1;
        let read = read_sheet_raw(
            "root.kicad_sch",
            text,
            &mut Vec::new(),
            &HashMap::new(),
            &mut placed,
        )
        .unwrap();
        let first = read.sheet.symbols[0].custom.as_ref().unwrap();
        let second = read.sheet.symbols[1].custom.as_ref().unwrap();
        assert_eq!(first.library["library"], "large");
        assert!(second.library.is_empty());
        assert_eq!(second.own["local"], "second");
    }

    #[test]
    fn unit_names() {
        assert_eq!(unit_of("Device:R_1_1"), (1, 1));
        assert_eq!(unit_of("My_Part_2_0"), (2, 0));
        assert_eq!(unit_of("R"), (0, 0));
    }

    #[test]
    fn stacked_pin_numbers_expand_like_kicad() {
        let expand = |s: &str| expand_stacked_pin_number(s);
        assert_eq!(expand("[1,2,5-6]").unwrap(), ["1", "2", "5", "6"]);
        assert_eq!(expand("[A1-A3, B7]").unwrap(), ["A1", "A2", "A3", "B7"]);
        // Escaped structural characters are literal; other backslashes stay as written.
        assert_eq!(expand(r"[X\-1,Y\,2,Z\B]").unwrap(), ["X-1", "Y,2", r"Z\B"]);
        // Malformed ranges and empty or oversized lists are kept as written.
        assert_eq!(expand("[A1-B3]"), None);
        assert_eq!(expand("[3-1]"), None);
        assert_eq!(expand("[,]"), None);
        assert_eq!(expand("[1-1000000000]"), None);
        assert_eq!(expand("1"), None);
        assert_eq!(
            expand(r"[α\-β1-α\-β3, Z\,4,]").unwrap(),
            ["α-β1", "α-β2", "α-β3", "Z,4"]
        );
        assert_eq!(expand("[1-4095,Z]").unwrap().len(), 4096);
        assert_eq!(expand("[1-4095,Z,Y]"), None);
    }
}
