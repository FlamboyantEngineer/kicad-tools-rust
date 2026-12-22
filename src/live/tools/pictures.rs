//! A tool that shows parts of the design as pictures. Single footprints go on a small board of their
//! own, which a KiCad without a window opens.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value as Json, json};

use crate::library::LibraryKind;
use crate::sexpr::{Node, parse, root_lists};
use crate::write::quote;

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Board, Document, Schematic, Server, find_cli, item_id, to_mm};
use super::board::named;
use super::files::Changes;
use super::items::{job, layers};
use super::librarian::Place;
use super::review::extent;
use super::schematic::Placed;
use super::{Args, Effect, Entry, Toolbox, invalid, library_id};

pub(super) const TOOLS: &[Entry] = &[Entry {
    name: "capture_image",
    description: "A picture of the board, of one sheet, or of one footprint alone, to look at. Drawings are SVG files, 3D views PNG files, in a temporary folder. Unsaved changes show; zone fills are as they were last filled. Measure with the data tools, not in pictures.",
    effect: Effect::Reads,
    properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "sheet": {"type": "string", "description": "A sheet's name or path. Default the first."},
            "footprint": {"type": "string", "description": "Show this footprint alone: a reference on the board, or a library's such as Resistor_SMD:R_0603_1608Metric."},
            "items": {"type": "array", "items": {"type": "string"}, "description": "Show the part around these references or ids."},
            "region": {"type": "array", "items": {"type": "number"}, "description": "[left, top, right, bottom] in mm. Default the whole board or sheet."},
            "margin": {"type": "number", "description": "In mm, around items and footprints. Default 3."},
            "layers": {"type": "array", "items": {"type": "string"}, "description": "Board layers, the lowest first. Default front copper, silkscreen and outline; for a footprint also mask, fab and courtyard."},
            "view": {"enum": ["drawing", "3d"], "description": "Default drawing. 3d shows the whole board or one footprint."},
            "side": {"enum": ["top", "bottom", "left", "right", "front", "back"], "description": "For 3d. Default top."},
            "rotation": {"type": "array", "items": {"type": "number"}, "description": "For 3d: [x, y, z] in degrees, such as [-45, 0, 45]."},
            "zoom": {"type": "number", "description": "For 3d. Default 1."}"#,
    required: &[],
    run: capture,
}];

/// A folder that is gone with this value, unless it is kept.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("kicad-tools-{}-{count}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder)
            .map_err(|e| invalid(format!("{}: {e}", folder.display())))?;
        Ok(Self(folder))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn io(path: &Path) -> impl Fn(std::io::Error) -> ApiError + '_ {
    move |e| invalid(format!("{}: {e}", path.display()))
}

/// `text` with the project's folder in place of its variable.
fn with_folder(text: &str, project: &Path) -> String {
    let project = project.to_string_lossy().replace('\\', "/");
    let project = quote(project.trim_end_matches('/'));
    text.replace("${KIPRJMOD}", &project[1..project.len() - 1])
}

/// A design in a temporary folder, open in a KiCad without a window that ends with this value.
pub(super) struct Copy {
    _server: Server,
    folder: Scratch,
    pub(super) document: Document,
}

impl Copy {
    /// Opens `file`, which is in `folder`.
    fn open(kicad: &Toolbox, folder: Scratch, file: &Path) -> Result<Self, ApiError> {
        let given = kicad.clients.first();
        let given = given.and_then(|c| c.program("kicad-cli").ok());
        let cli = given.filter(|p| p.is_file()).or_else(find_cli);
        let cli = cli.ok_or_else(|| ApiError::NotRunning("kicad-cli was not found".into()))?;
        let server = Server::start(&cli, Some(file))?;
        let board = file.extension().is_some_and(|e| e == "kicad_pcb");
        let document = if board {
            (*server.client().board()?).clone()
        } else {
            (*server.client().schematic()?).clone()
        };
        Ok(Self {
            _server: server,
            folder,
            document,
        })
    }

    fn board(kicad: &Toolbox, text: &str) -> Result<Self, ApiError> {
        let folder = Scratch::new()?;
        let file = folder.0.join("copy.kicad_pcb");
        std::fs::write(&file, text).map_err(io(&file))?;
        let project = file.with_extension("kicad_pro");
        std::fs::write(&project, "{}\n").map_err(io(&project))?;
        Self::open(kicad, folder, &file)
    }

    /// A copy of an open design to export from, when it needs one: without a window, KiCad
    /// 11.0.0-rc1 exports the design as it was when it was opened.
    pub(super) fn to_export(
        kicad: &Toolbox,
        document: &Document,
    ) -> Result<Option<Self>, ApiError> {
        // Only an editor has a selection.
        if !document.selection(&[]).is_err_and(|e| e.is_unsupported()) {
            return Ok(None);
        }
        let (project, name) = (document.folder(), document.project_name());
        let mut files = BTreeMap::new();
        let main = if super::is_board(document) {
            let main = PathBuf::from(format!("{name}.kicad_pcb"));
            files.insert(main.clone(), document.to_text()?);
            main
        } else {
            files = Schematic::new(document).files()?;
            PathBuf::from(format!("{name}.kicad_sch"))
        };
        for entry in project.read_dir().into_iter().flatten().flatten() {
            let file = PathBuf::from(entry.file_name());
            let ending = file.extension().and_then(|e| e.to_str());
            let table = ["sym-lib-table", "fp-lib-table"].map(Path::new);
            if ending == Some("kicad_wks")
                || file == Path::new(&format!("{name}.kicad_pro"))
                || table.contains(&file.as_path())
            {
                let from = entry.path();
                files.insert(file, std::fs::read_to_string(&from).map_err(io(&from))?);
            }
        }
        let folder = Scratch::new()?;
        let at = folder.0.join(inner_folder(files.keys()));
        for (file, text) in &files {
            if file.is_absolute() {
                // KiCad finds such a sheet where it is, as it was saved.
                if document.is_modified()? == Some(false) {
                    continue;
                }
                return Err(invalid(format!(
                    "{} is a sheet outside the project: save the schematic first",
                    file.display()
                )));
            }
            let file = at.join(file);
            let parent = file.parent().unwrap_or(&at);
            std::fs::create_dir_all(parent).map_err(io(parent))?;
            std::fs::write(&file, with_folder(text, &project)).map_err(io(&file))?;
        }
        Self::open(kicad, folder, &at.join(main)).map(Some)
    }
}

/// A folder deep enough that files named with `..` from it stay in the one it is in.
fn inner_folder<'a>(files: impl Iterator<Item = &'a PathBuf>) -> PathBuf {
    let up = |f: &PathBuf| {
        let parts = f.components();
        parts.filter(|c| *c == Component::ParentDir).count()
    };
    "p/".repeat(files.map(up).max().unwrap_or(0)).into()
}

/// One footprint on a board of its own, open in a KiCad without a window.
pub(super) struct Stage {
    copy: Copy,
    pub(super) board: Board,
    pub(super) footprint: Message,
    /// How far the outline is from the footprint's origin, in millimetres.
    reach: f64,
}

/// The largest distance from the origin that something is drawn at.
fn reach(node: &Node) -> f64 {
    if ["model", "property", "descr", "tags", "transform"]
        .iter()
        .any(|h| node.is(h))
    {
        return 0.0;
    }
    let ends = ["at", "start", "mid", "end", "center", "xy", "size"];
    let own = node.head().is_some_and(|h| ends.contains(&h));
    let own = [0, 1].map(|i| node.arg_f64(i).filter(|_| own).unwrap_or(0.0).abs());
    let inner = node.lists().map(reach).fold(0.0, f64::max);
    own[0].max(own[1]).max(inner)
}

/// A board with nothing but this footprint. `header` is a board whose settings and layers it gets.
fn board_with(
    header: &str,
    footprint: &str,
    [x, y]: [f64; 2],
    half: f64,
) -> Result<String, ApiError> {
    const DESIGN: [&str; 15] = [
        "footprint",
        "segment",
        "arc",
        "via",
        "zone",
        "group",
        "generated",
        "dimension",
        "image",
        "table",
        "target",
        "barcode",
        "point",
        "embedded_files",
        "title_block",
    ];
    let bad = |e: crate::sexpr::ParseError| invalid(e.to_string());
    let mut out = "(kicad_pcb\n".to_owned();
    for (range, node) in root_lists(header).map_err(bad)?.lists {
        let head = node.head().unwrap_or_default();
        if !DESIGN.contains(&head) && !head.starts_with("gr_") {
            out.extend(["\t", &header[range], "\n"]);
        }
    }
    let (l, t, r, b) = (x - half, y - half, x + half, y + half);
    out.extend([
        "\t",
        footprint,
        &format!("\n\t(gr_rect (start {l} {t}) (end {r} {b}) (stroke (width 0.05) (type solid)) (fill no) (layer \"Edge.Cuts\"))\n)\n"),
    ]);
    Ok(out)
}

/// A board for a library's footprint when no board is open.
const PLAIN: &str = r#"(kicad_pcb (version 20241229) (generator "kicad-tools")
    (general (thickness 1.6)) (paper "A4")
    (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (9 "F.Adhes" user) (11 "B.Adhes" user)
        (13 "F.Paste" user) (15 "B.Paste" user) (5 "F.SilkS" user) (7 "B.SilkS" user)
        (1 "F.Mask" user) (3 "B.Mask" user) (17 "Dwgs.User" user) (19 "Cmts.User" user)
        (25 "Edge.Cuts" user) (27 "Margin" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user)
        (35 "F.Fab" user) (33 "B.Fab" user))
    (setup (pad_to_mask_clearance 0)) (net 0 ""))"#;

impl Stage {
    pub(super) fn new(kicad: &Toolbox, args: &Args, name: &str) -> Result<Self, ApiError> {
        let open = kicad.board().ok();
        let header = match &open {
            Some(board) => board.to_text()?,
            None => PLAIN.to_owned(),
        };
        let bad = |e: crate::sexpr::ParseError| invalid(e.to_string());
        let (text, place) = if name.contains(':') {
            let (library, item) = library_id(name)?;
            let place = Place::new(kicad, args)?;
            let changes = Changes::default();
            let library = place.library(LibraryKind::Footprint, library, &changes)?;
            let file = library.join(format!("{item}.kicad_mod"));
            let text = changes.text(&file)?;
            let text = text.ok_or_else(|| invalid(format!("{} is missing", file.display())))?;
            let atoms = root_lists(&text).map_err(bad)?.atoms;
            let after = atoms.get(1).map_or(0, |(r, _)| r.end);
            // The name comes first, and then the place.
            let text = format!("{} (at 100 100){}", &text[..after], &text[after..]);
            (text, [100.0, 100.0])
        } else {
            let board = open.as_ref().ok_or_else(|| {
                ApiError::NotRunning("no board is open to find a reference on".into())
            })?;
            let all = board.footprints()?;
            let found = named(&all, &[name])?;
            let [footprint] = found[..] else {
                return Err(invalid(format!("{name} is more than one footprint")));
            };
            let at = footprint.message("position").map(point);
            let id = item_id(footprint);
            let lists = root_lists(&header).map_err(bad)?.lists;
            let mut lists = lists.into_iter();
            let own = lists.find(|(_, n)| n.is("footprint") && n.value("uuid") == Some(id));
            let (range, _) =
                own.ok_or_else(|| invalid(format!("the board's text does not have {name}")))?;
            (header[range].to_owned(), at.unwrap_or_default().map(to_mm))
        };
        // The project's folder is another one here.
        let project = open.as_ref().map(|b| b.folder());
        let project = project.or_else(|| Some(kicad.schematic().ok()?.folder()));
        let text = project.map_or_else(|| text.clone(), |p| with_folder(&text, &p));
        let reach = reach(&parse(&text).map_err(bad)?).clamp(1.0, 500.0) + 2.0;
        let whole = board_with(&header, &text, place, reach)?;
        let copy = Copy::board(kicad, &whole)?;
        let board = Board::new(copy.document.clone());
        let footprint = board.footprints()?.pop();
        let (_, footprint) =
            footprint.ok_or_else(|| invalid(format!("KiCad did not read {name}")))?;
        Ok(Self {
            copy,
            board,
            footprint,
            reach,
        })
    }

    /// A place for files that are gone with the board.
    pub(super) fn file(&self, name: &str) -> PathBuf {
        self.copy.folder.0.join(name)
    }

    pub(super) fn is_back(&self) -> bool {
        self.footprint.enumeration("layer") == "BL_B_Cu"
    }

    pub(super) fn origin(&self) -> [f64; 2] {
        let at = self.footprint.message("position").map(point);
        at.unwrap_or_default().map(to_mm)
    }
}

fn numbers<const N: usize>(args: &Args, key: &str) -> Result<Option<[f64; N]>, ApiError> {
    args.typed(key, &format!("a list of {N} numbers"), |v| {
        let list: Option<Vec<_>> = v.as_array()?.iter().map(Json::as_f64).collect();
        <[f64; N]>::try_from(list?).ok()
    })
}

fn around(mut boxes: impl Iterator<Item = [f64; 4]>) -> Option<[f64; 4]> {
    let first = boxes.next()?;
    Some(boxes.fold(first, |a, b| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    }))
}

fn capture(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let margin = args.number("margin")?.unwrap_or(3.0).max(0.0);
    let (items, region) = (args.texts("items")?, numbers::<4>(args, "region")?);
    let in_3d = match args.text("view")?.unwrap_or("drawing") {
        "drawing" => false,
        "3d" => true,
        _ => return Err(invalid("view is drawing or 3d")),
    };
    if in_3d && (region.is_some() || !items.is_empty()) {
        return Err(invalid("a 3d view shows the whole board or one footprint"));
    }
    let stage = args.text("footprint")?;
    let stage = stage.map(|f| Stage::new(kicad, args, f)).transpose()?;
    if stage.is_none() && !in_3d && args.text("document")? != Some("pcb") {
        let document = kicad.document(args)?;
        if !super::is_board(&document) {
            return sheet(kicad, args, &items, region, margin);
        }
    }
    let board = match &stage {
        Some(stage) => stage.board.clone(),
        None => kicad.board()?,
    };
    let copy = match &stage {
        Some(_) => None,
        None => Copy::to_export(kicad, &board)?,
    };
    let source = copy.as_ref().map_or(&*board, |c| &c.document);
    if in_3d {
        return render(source, args);
    }

    let region = match (region, &stage) {
        (Some(region), _) => Some(region),
        (None, Some(stage)) => {
            let [x, y] = stage.origin();
            let half = stage.reach - 2.0 + margin;
            Some([x - half, y - half, x + half, y + half])
        }
        (None, None) if items.is_empty() => {
            let ids = board.items(&["KOT_PCB_SHAPE"])?;
            let edge = ids
                .iter()
                .filter(|i| i.enumeration("layer") == "BL_Edge_Cuts");
            let ids: Vec<_> = edge.map(item_id).collect();
            around(board.bounds(&ids, false)?.into_iter().map(|(_, b)| b)).map(|b| grown(b, margin))
        }
        (None, None) => {
            let all = board.footprints()?;
            let mut ids = Vec::new();
            for item in &items {
                match named(&all, &[item]) {
                    Ok(found) => ids.extend(found.into_iter().map(item_id)),
                    Err(_) => ids.push(*item),
                }
            }
            let found = board.bounds(&ids, true)?;
            let found = around(found.into_iter().map(|(_, b)| b));
            Some(grown(
                found.ok_or_else(|| invalid("there are no such items"))?,
                margin,
            ))
        }
    };
    let mut names = layers(&board, &args.texts("layers")?)?;
    if names.is_empty() {
        let usual: &[&str] = if stage.is_some() {
            let back = stage.as_ref().is_some_and(Stage::is_back);
            if back {
                &[
                    "BL_B_Cu",
                    "BL_B_Mask",
                    "BL_B_SilkS",
                    "BL_B_Fab",
                    "BL_B_CrtYd",
                ]
            } else {
                &[
                    "BL_F_Cu",
                    "BL_F_Mask",
                    "BL_F_SilkS",
                    "BL_F_Fab",
                    "BL_F_CrtYd",
                ]
            }
        } else {
            &["BL_F_Cu", "BL_F_SilkS", "BL_Edge_Cuts"]
        };
        names = usual.iter().map(|l| (*l).to_owned()).collect();
    }
    let options = json!({ "plotSettings": { "layers": names, "plotPadNumbers": true,
        "sketchPadsOnFabLayers": stage.is_some(),
        "plotReferenceDesignators": true, "plotFootprintValues": true } });
    let folder = Scratch::new()?;
    let file = folder.0.join("board.svg");
    picture(source, "pcb_svg", &options, &file)?;
    finish(folder, &file, region)
}

fn grown([l, t, r, b]: [f64; 4], by: f64) -> [f64; 4] {
    [l - by, t - by, r + by, b + by]
}

/// Runs one of the exports of `export_file` with some options changed.
pub(super) fn picture(
    document: &Document,
    kind: &str,
    options: &Json,
    file: &Path,
) -> Result<Vec<PathBuf>, ApiError> {
    let bad = |e: super::super::proto::ProtoError| invalid(e.to_string());
    let (name, preset, _) = job(kind).ok_or_else(|| invalid("no such export"))?;
    let mut job = Message::from_json(name, &preset).map_err(bad)?;
    job.merge_json(options).map_err(bad)?;
    Ok(document.export(job, file)?.files)
}

fn render(board: &Document, args: &Args) -> Result<Json, ApiError> {
    let side = args.text("side")?.unwrap_or("top");
    if !["top", "bottom", "left", "right", "front", "back"].contains(&side) {
        return Err(invalid(format!("there is no side {side}")));
    }
    let mut options = json!({ "side": format!("RS_{}", side.to_uppercase()),
        "zoom": args.number("zoom")?.unwrap_or(1.0) });
    if let Some([x, y, z]) = numbers::<3>(args, "rotation")? {
        options["rotation"] = json!({ "xNm": x, "yNm": y, "zNm": z });
    }
    let folder = Scratch::new()?;
    let file = folder.0.join("board.png");
    picture(board, "render", &options, &file)?;
    finish(folder, &file, None)
}

fn sheet(
    kicad: &Toolbox,
    args: &Args,
    items: &[&str],
    region: Option<[f64; 4]>,
    margin: f64,
) -> Result<Json, ApiError> {
    let schematic: Schematic = kicad.schematic()?;
    let mut sheet = super::sheet(&schematic, args.text("sheet")?.unwrap_or("/"))?;
    let mut region = region;
    if region.is_none() && !items.is_empty() {
        let placed = Placed::read(kicad)?;
        let mut boxes = Vec::new();
        for item in items {
            // A part may have units on other sheets; the first one decides without a sheet.
            let units = placed.named(&[item]).unwrap_or_default();
            let mut units = units.into_iter().map(|i| &placed.symbols[i]);
            let given = args.text("sheet")?.is_some() || !boxes.is_empty();
            let unit = units.find(|(at, _)| !given || placed.sheets[*at].path == sheet.path);
            if let Some((at, symbol)) = unit {
                sheet = placed.sheets[*at].clone();
                boxes.extend(extent(symbol));
                continue;
            }
            let found = schematic.on(&sheet).items_by_id(&[item])?;
            boxes.extend(found.iter().filter_map(extent));
        }
        let found = around(boxes.into_iter());
        let found = found.ok_or_else(|| {
            invalid(format!(
                "sheet {} has no such symbols, sheets or labels",
                sheet.names
            ))
        })?;
        region = Some(grown(found, margin));
    }
    let copy = Copy::to_export(kicad, &schematic)?;
    let source = copy.as_ref().map_or(&*schematic, |c| &c.document);
    let folder = Scratch::new()?;
    let options = json!({ "plotSettings": { "plotAll": false, "plotPages": [sheet.page] } });
    let files = picture(source, "schematic_svg", &options, &folder.0)?;
    let file = files.into_iter().next();
    let file = file.ok_or_else(|| invalid("KiCad made no picture"))?;
    let mut out = finish(folder, &file, region)?;
    out["sheet"] = json!(sheet.names);
    Ok(out)
}

/// Cuts a drawing to a region and reports the file, which stays.
fn finish(folder: Scratch, file: &Path, region: Option<[f64; 4]>) -> Result<Json, ApiError> {
    let mut out = json!({ "image": file });
    if let Some(region) = region {
        let svg = std::fs::read_to_string(file).map_err(io(file))?;
        std::fs::write(file, cut(&svg, region)?).map_err(io(file))?;
        out["region"] = json!(region);
    }
    if !file.is_file() {
        return Err(invalid("KiCad made no picture"));
    }
    std::mem::forget(folder);
    Ok(out)
}

/// KiCad draws in the millimetres of the document, so another view box shows a part of it.
fn cut(svg: &str, [left, top, right, bottom]: [f64; 4]) -> Result<String, ApiError> {
    let (w, h) = (right - left, bottom - top);
    if !(w > 0.0 && h > 0.0) {
        return Err(invalid(
            "the region is empty: give left, top, right, bottom",
        ));
    }
    let start = svg.find("width=\"");
    let place = start.and_then(|start| {
        let view = start + svg[start..].find("viewBox=\"")? + "viewBox=\"".len();
        Some(start..view + svg[view..].find('"')? + 1)
    });
    let place = place.ok_or_else(|| invalid("KiCad's picture has no size"))?;
    let size = format!("width=\"{w}mm\" height=\"{h}mm\" viewBox=\"{left} {top} {w} {h}\"");
    Ok(format!(
        "{}{size}{}",
        &svg[..place.start],
        &svg[place.end..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drawing_is_cut_by_its_view_box() {
        let svg = "<svg\n  width=\"297mm\" height=\"210mm\" viewBox=\"0 0 297 210\">\n<path width=\"1\"/></svg>";
        assert_eq!(
            cut(svg, [10.0, 20.0, 30.0, 25.5]).unwrap(),
            "<svg\n  width=\"20mm\" height=\"5.5mm\" viewBox=\"10 20 20 5.5\">\n<path width=\"1\"/></svg>"
        );
        assert!(cut(svg, [10.0, 20.0, 10.0, 25.0]).is_err());
        assert!(cut("<svg/>", [0.0, 0.0, 1.0, 1.0]).is_err());
    }

    #[test]
    fn a_footprint_gets_a_board_with_the_same_settings_and_layers() {
        let board = include_str!("../../../docs/samples/sensor-module.kicad_pcb");
        let footprint =
            "(footprint \"x\" (layer \"F.Cu\") (pad \"1\" smd rect (at 3 -4) (size 1 1)))";
        assert_eq!(reach(&parse(footprint).unwrap()).to_string(), "4");
        let alone = board_with(board, footprint, [5.0, 5.0], 8.0).unwrap();
        let root = parse(&alone).unwrap();
        assert_eq!(root.children("footprint").count(), 1);
        assert!(root.child("layers").is_some() && root.child("setup").is_some());
        assert_eq!(
            root.children("segment").count() + root.children("gr_line").count(),
            0
        );
        assert!(alone.contains("(start -3 -3) (end 13 13)"));
        assert!(parse(&board_with(PLAIN, footprint, [0.0; 2], 1.0).unwrap()).is_ok());
    }

    #[test]
    fn a_copy_lies_deep_enough_for_the_files_above_it() {
        let of = |files: &[&str]| {
            let files: Vec<_> = files.iter().map(PathBuf::from).collect();
            inner_folder(files.iter())
        };
        assert_eq!(of(&["a.kicad_sch", "sub/b.kicad_sch"]), Path::new(""));
        assert_eq!(of(&["a", "../b", "../../c/d"]), Path::new("p/p"));
    }

    #[test]
    fn the_project_folder_fills_its_variable() {
        let text = with_folder(
            "(model \"${KIPRJMOD}/a.step\")",
            Path::new("C:\\my \"x\"\\"),
        );
        assert_eq!(text, "(model \"C:/my \\\"x\\\"/a.step\")");
    }
}
