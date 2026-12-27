//! A tool that shows parts of the design as pictures. Single footprints go on a small board of their
//! own, which a KiCad without a window opens.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value as Json, json};

use crate::library::LibraryKind;
use crate::library_project::{ChangeSet, Disk};
use crate::models::{UnpackedModel, unpack_models};
use crate::sch::sheet_names;
use crate::sexpr::{Node, parse, root_lists};
use crate::write::quote;

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Board, Document, Schematic, Server, find_cli, item_id, to_mm};
use super::board::named;
use super::files::plain;
use super::items::{job, layers};
use super::librarian::{Place, good_name, shown};
use super::review::extent;
use super::schematic::Placed;
use super::{Args, Effect, Entry, Toolbox, invalid, library_id};

pub(super) const TOOLS: &[Entry] = &[CAPTURE];

pub(super) const CAPTURE: Entry = Entry {
    name: "capture_image",
    description: "A picture of the board, of one sheet, or of one footprint alone, to look at. Drawings are SVG files, 3D views PNG files, in a temporary folder. Unsaved changes show; zone fills are as they were last filled. Measure with the data tools, not in pictures.",
    effect: Effect::Reads,
    properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "sheet": {"type": "string", "description": "A sheet's name or path. Default the first."},
            "footprint": {"type": "string", "description": "Show this footprint alone: a reference on the board, or a library's such as Resistor_SMD:R_0603_1608Metric."},
            "items": {"type": "array", "items": {"type": "string"}, "description": "Show the part around these references or ids."},
            "region": {"type": "array", "items": {"type": "number"}, "description": "[left, top, right, bottom] in mm. Default the whole board or sheet."},
            "margin": {"type": "number", "description": "In mm, around items, footprints and the board's outline in a drawing. Default 3."},
            "layers": {"type": "array", "items": {"type": "string"}, "description": "For drawings of boards and footprints: layers, the lowest first. Default front copper, silkscreen and outline; for a footprint also mask, fab and courtyard."},
            "view": {"enum": ["drawing", "3d"], "description": "Default drawing. 3d shows the whole board or one footprint."},
            "side": {"enum": ["top", "bottom", "left", "right", "front", "back"], "description": "For 3d. Default top."},
            "rotation": {"type": "array", "items": {"type": "number"}, "description": "For 3d: [x, y, z] in degrees, such as [-45, 0, 45]."},
            "zoom": {"type": "number", "description": "For 3d, above 0 and at most 100. Default 1."}"#,
    required: &[],
    run: capture,
};

/// A picture of a design.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// What `bytes` are.
    pub format: PictureFormat,
    /// The picture as a file has it.
    pub bytes: Vec<u8>,
    /// What the tool `capture_image` says of it, such as `region` and `sheet`.
    pub about: Json,
}

/// The format of a [`Picture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFormat {
    /// A drawing.
    Svg,
    /// A 3D view.
    Png,
}

impl Picture {
    /// The picture with `color`, such as `#fff`, behind a drawing. KiCad's have nothing there, which many
    /// programs show as black. A 3D view stays as it is.
    #[must_use]
    pub fn with_background(mut self, color: &str) -> Self {
        let Some(start) = self.bytes.windows(4).position(|w| w == b"<svg") else {
            return self;
        };
        let end = self.bytes[start..].iter().position(|b| *b == b'>');
        if let (PictureFormat::Svg, Some(end)) = (self.format, end) {
            let color = color
                .replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;");
            // Larger than any document of KiCad's.
            let paper = format!(
                r#"<rect x="-10000" y="-10000" width="20000" height="20000" fill="{color}"/>"#
            );
            let at = start + end + 1;
            self.bytes.splice(at..at, paper.into_bytes());
        }
        self
    }
}

/// A picture in a file of its folder, which is gone with this value.
pub(super) struct Shot {
    folder: Scratch,
    file: PathBuf,
    about: Json,
}

impl Shot {
    /// The picture itself.
    pub(super) fn read(self) -> Result<Picture, ApiError> {
        let is_svg = self.file.extension().is_some_and(|e| e == "svg");
        Ok(Picture {
            format: if is_svg {
                PictureFormat::Svg
            } else {
                PictureFormat::Png
            },
            bytes: std::fs::read(&self.file).map_err(io(&self.file))?,
            about: self.about,
        })
    }

    /// Leaves the file where it is and names it.
    fn keep(self) -> Json {
        let mut out = self.about;
        out["image"] = json!(shown(&self.file));
        #[expect(clippy::mem_forget, reason = "dropping it would delete the picture")]
        std::mem::forget(self.folder);
        out
    }
}

/// A folder that is gone with this value, unless it is kept.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        loop {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("kicad-tools-{}-{count}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(Self(folder)),
                // An earlier program with the same number left a picture there.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(&folder)(e)),
            }
        }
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

/// `path` as it is named from `folder`. Both are named from the same place.
fn from_folder(path: &Path, folder: &Path) -> PathBuf {
    let shared = path.components().zip(folder.components());
    let shared = shared.take_while(|(a, b)| a == b).count();
    let up = folder
        .components()
        .skip(shared)
        .map(|_| Component::ParentDir);
    up.chain(path.components().skip(shared)).collect()
}

/// The text of a sheet for a copy of the design. A sheet below it that is in the copy is named from the
/// folder of `file`: by the project's folder it would be the saved one.
fn with_sheets(
    text: &str,
    file: &Path,
    project: &Path,
    files: &BTreeMap<PathBuf, String>,
) -> String {
    let folder = file.parent().unwrap_or(Path::new(""));
    let mut out = text.to_owned();
    // From the last to the first, so that the places before stay.
    for (range, name) in sheet_names(text).unwrap_or_default().into_iter().rev() {
        let name = name.replace('\\', "/");
        let inside = name
            .strip_prefix("${KIPRJMOD}")
            .map(|n| n.trim_start_matches('/'));
        let inside = inside.or_else(|| Path::new(&name).strip_prefix(project).ok()?.to_str());
        let Some(inside) = inside.map(|i| plain(Path::new(i))) else {
            continue;
        };
        if files.contains_key(&inside) {
            let name = from_folder(&inside, folder);
            out.replace_range(range, &quote(&name.to_string_lossy().replace('\\', "/")));
        }
    }
    out
}

/// `footprint` with the whole path of each 3D model that it names from the project's folder.
fn with_models(footprint: &str, project: &Path) -> Result<String, ApiError> {
    let bad = |e: crate::sexpr::ParseError| invalid(e.to_string());
    let mut out = footprint.to_owned();
    for (range, node) in root_lists(footprint).map_err(bad)?.lists.into_iter().rev() {
        let Some(name) = node.arg_str(0).filter(|_| node.is("model")) else {
            continue;
        };
        let file = project.join(name);
        if name.is_empty() || Path::new(name).is_absolute() || !file.is_file() {
            continue;
        }
        let atoms = root_lists(&footprint[range.clone()]).map_err(bad)?.atoms;
        if let Some((place, _)) = atoms.get(1) {
            let file = quote(&file.to_string_lossy().replace('\\', "/"));
            out.replace_range(range.start + place.start..range.start + place.end, &file);
        }
    }
    Ok(out)
}

/// Files with the 3D models that a footprint holds, gone with this value. KiCad 11.0.0-rc1 can fail to read a
/// STEP model from inside a board.
struct ModelFiles {
    _folder: Scratch,
    models: Vec<UnpackedModel>,
}

/// `footprint` with files in place of the 3D models that it or `board` holds.
fn with_model_files(
    footprint: String,
    board: &str,
) -> Result<(String, Option<ModelFiles>), ApiError> {
    if !footprint.contains("kicad-embed://") {
        return Ok((footprint, None));
    }
    let bad = |e: crate::sexpr::ParseError| invalid(e.to_string());
    let mut small = "(kicad_pcb\n".to_owned();
    // A board keeps the data of its footprints' models beside them.
    for (range, node) in root_lists(board).map_err(bad)?.lists {
        if ["version", "embedded_files"].iter().any(|h| node.is(h)) {
            small.extend([&board[range], "\n"]);
        }
    }
    small.extend([&footprint, "\n)"]);
    let folder = Scratch::new()?;
    let unpacked = unpack_models(&small, &folder.0.to_string_lossy());
    let unpacked = unpacked.map_err(|e| invalid(e.to_string()))?;
    for model in &unpacked.models {
        let file = Path::new(&model.path);
        std::fs::write(file, &model.data).map_err(io(file))?;
    }
    let lists = root_lists(&unpacked.text).map_err(bad)?.lists;
    // The footprint is the last list there.
    let range = lists.last().map_or(0..0, |(range, _)| range.clone());
    let files = ModelFiles {
        _folder: folder,
        models: unpacked.models,
    };
    Ok((unpacked.text[range].to_owned(), Some(files)))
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
        let cli = cli.ok_or_else(|| {
            invalid("this needs the program kicad-cli of KiCad 11, which was not found")
        })?;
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
        for (name, text) in &files {
            if name.is_absolute() {
                // KiCad finds such a sheet where it is, as it was saved.
                if document.is_modified()? == Some(false) {
                    continue;
                }
                return Err(invalid(format!(
                    "{} is a sheet outside the project: save the schematic first",
                    name.display()
                )));
            }
            let file = at.join(name);
            let parent = file.parent().unwrap_or(&at);
            std::fs::create_dir_all(parent).map_err(io(parent))?;
            let text = with_sheets(text, name, &project, &files);
            std::fs::write(&file, with_folder(&text, &project)).map_err(io(&file))?;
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
    /// The board's text.
    text: String,
    /// The files of the models that the footprint holds, which every copy of the board needs.
    models: Option<Rc<ModelFiles>>,
}

/// The longest distance from a footprint's origin that something is drawn at, so that it fits
/// however the footprint is turned.
fn reach(footprint: &Node) -> f64 {
    let origin = pair(footprint, "at").unwrap_or_default();
    let all = footprint.lists().map(|item| match item.head() {
        // The outline of a zone has the places of the board.
        Some("zone") => farthest(item, origin),
        Some("pad") => {
            let long = |name: &str| pair(item, name).map_or(0.0, length);
            let offset = item.child("drill").and_then(|d| pair(d, "offset"));
            let own = item
                .child("primitives")
                .map_or(0.0, |p| p.lists().map(drawn).fold(0.0, f64::max));
            let half = f64::midpoint(long("size"), long("rect_delta"));
            long("at") + offset.map_or(0.0, length) + half.max(own)
        }
        _ => drawn(item),
    });
    all.fold(0.0, f64::max)
}

/// The longest distance from the origin that a shape reaches.
fn drawn(item: &Node) -> f64 {
    let head = item.head().unwrap_or_default();
    if !head.starts_with("fp_") && !head.starts_with("gr_") {
        return 0.0;
    }
    let far = |name: &str| pair(item, name).map_or(0.0, length);
    let apart = |a: &str, b: &str| match (pair(item, a), pair(item, b)) {
        (Some(a), Some(b)) => length([a[0] - b[0], a[1] - b[1]]),
        _ => 0.0,
    };
    let own = if head.ends_with("circle") {
        far("center") + apart("center", "end")
    } else if head.ends_with("arc") {
        if item.child("mid").is_some() {
            // Half an arc is nowhere farther from its middle than at its end.
            far("mid") + apart("mid", "start").max(apart("mid", "end"))
        } else {
            // Before KiCad 6 it started at the centre.
            far("start") + apart("start", "end")
        }
    } else {
        let [a, b] = ["start", "end"].map(|n| pair(item, n).unwrap_or_default());
        // The other two corners of a rectangle may be the far ones.
        let corners = length([0, 1].map(|i| a[i].abs().max(b[i].abs())));
        corners.max(farthest(item, [0.0; 2]))
    };
    let stroke = item.child("stroke").unwrap_or(item);
    own + stroke
        .number("width")
        .filter(|w| w.is_finite())
        .unwrap_or(0.0)
        / 2.0
}

/// The longest distance of the places in `item` from a point.
fn farthest(item: &Node, from: [f64; 2]) -> f64 {
    let inner = item.lists().map(|n| {
        if ["at", "xy", "start", "mid", "end"].iter().any(|h| n.is(h)) {
            both(n).map_or(0.0, |p| length([p[0] - from[0], p[1] - from[1]]))
        } else {
            farthest(n, from)
        }
    });
    inner.fold(0.0, f64::max)
}

fn length([x, y]: [f64; 2]) -> f64 {
    x.hypot(y)
}

fn both(list: &Node) -> Option<[f64; 2]> {
    let both = [list.arg_f64(0)?, list.arg_f64(1)?];
    both.iter().all(|n| n.is_finite()).then_some(both)
}

fn pair(node: &Node, name: &str) -> Option<[f64; 2]> {
    both(node.child(name)?)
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
            let library = place.library(LibraryKind::Footprint, library)?;
            let file = library.join(format!("{}.kicad_mod", good_name(item)?));
            let text = ChangeSet::new(&Disk).text(&file)?;
            let text = text.ok_or_else(|| invalid(format!("{} is missing", file.display())))?;
            let atoms = root_lists(&text);
            let atoms = atoms.map_err(|e| invalid(format!("{}: {e}", file.display())))?;
            let atoms = atoms.atoms;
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
        let text = match project.filter(|p| p.is_absolute()) {
            Some(project) => with_models(&with_folder(&text, &project), &project)?,
            None => text,
        };
        let reach = reach(&parse(&text).map_err(bad)?).clamp(1.0, 500.0) + 2.0;
        let (text, models) = with_model_files(text, &header)?;
        let whole = board_with(&header, &text, place, reach)?;
        Self::open(kicad, whole, reach, models.map(Rc::new))?
            .ok_or_else(|| invalid(format!("KiCad did not read {name}")))
    }

    /// `None` when KiCad finds no footprint on the board.
    fn open(
        kicad: &Toolbox,
        text: String,
        reach: f64,
        models: Option<Rc<ModelFiles>>,
    ) -> Result<Option<Self>, ApiError> {
        let copy = Copy::board(kicad, &text)?;
        let board = Board::new(copy.document.clone());
        let footprint = board.footprints()?.pop();
        Ok(footprint.map(|(_, footprint)| Self {
            copy,
            board,
            footprint,
            reach,
            text,
            models,
        }))
    }

    /// The same footprint with one of its `count` 3D models alone. `None` when the board's text does
    /// not have that many.
    pub(super) fn with_model(
        &self,
        kicad: &Toolbox,
        model: usize,
        count: usize,
    ) -> Result<Option<Self>, ApiError> {
        let bad = |e: crate::sexpr::ParseError| invalid(e.to_string());
        let lists = root_lists(&self.text).map_err(bad)?.lists;
        let Some((footprint, _)) = lists.into_iter().find(|(_, n)| n.is("footprint")) else {
            return Ok(None);
        };
        let lists = root_lists(&self.text[footprint.clone()])
            .map_err(bad)?
            .lists;
        let models: Vec<_> = lists.into_iter().filter(|(_, n)| n.is("model")).collect();
        if models.len() != count {
            return Ok(None);
        }
        let mut text = self.text.clone();
        for (at, (range, _)) in models.into_iter().enumerate().rev() {
            if at != model {
                text.replace_range(
                    footprint.start + range.start..footprint.start + range.end,
                    "",
                );
            }
        }
        Self::open(kicad, text, self.reach, self.models.clone())
    }

    /// The name of a 3D model as the footprint has it, from the one on this board.
    pub(super) fn model_name<'n>(&'n self, name: &'n str) -> &'n str {
        let mut files = self.models.iter().flat_map(|m| &m.models);
        let same = |path: &str| Path::new(path) == Path::new(name);
        files.find(|m| same(&m.path)).map_or(name, |m| &m.uri)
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
    take(kicad, args).map(Shot::keep)
}

pub(super) fn take(kicad: &Toolbox, args: &Args) -> Result<Shot, ApiError> {
    let margin = args.number("margin")?.unwrap_or(3.0);
    if !(0.0..=LARGEST).contains(&margin) {
        return Err(invalid(format!("margin is not from 0 to {LARGEST} mm")));
    }
    let (items, region) = (args.texts("items")?, args.region("region")?);
    if let Some([left, top, right, bottom]) = region {
        if !(right > left && bottom > top) {
            return Err(invalid(
                "the region is empty: give left, top, right, bottom",
            ));
        }
        if [left, top, right, bottom].iter().any(|n| n.abs() > LARGEST) {
            return Err(invalid(format!(
                "the region goes beyond {LARGEST} mm, where KiCad's documents end"
            )));
        }
    }
    let in_3d = match args.text("view")?.unwrap_or("drawing") {
        "drawing" => false,
        "3d" => true,
        _ => return Err(invalid("view is drawing or 3d")),
    };
    let document = args.text("document")?;
    if document.is_some_and(|d| d != "pcb" && d != "schematic") {
        return Err(invalid("document is pcb or schematic"));
    }
    let refuse = |keys: &[&str], what: &str| match keys.iter().find(|k| args.get(k).is_some()) {
        Some(key) => Err(invalid(format!("{key} does not go with {what}"))),
        None => Ok(()),
    };
    if in_3d {
        let what = "a 3d view, which shows the whole board or one footprint";
        refuse(&["region", "items", "layers", "margin", "sheet"], what)?;
        if document == Some("schematic") {
            return Err(invalid("a schematic has no 3d view"));
        }
        view_of(args)?;
    } else {
        refuse(&["side", "rotation", "zoom"], "a drawing: they are for 3d")?;
    }
    if args.get("footprint").is_some() {
        refuse(&["items", "sheet"], "footprint, which is shown alone")?;
        if document == Some("schematic") {
            return Err(invalid("a schematic has no footprint to show"));
        }
    } else if document == Some("pcb") {
        refuse(&["sheet"], "a board")?;
    }
    let stage = args.text("footprint")?;
    let stage = stage.map(|f| Stage::new(kicad, args, f)).transpose()?;
    if stage.is_none() && !in_3d && args.text("document")? != Some("pcb") {
        let document = kicad.document(args)?;
        if super::is_board(&document) {
            refuse(&["sheet"], "a board")?;
        } else {
            refuse(&["layers"], "a sheet")?;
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
            let ids: Vec<Vec<&str>> = items
                .iter()
                .map(|item| match named(&all, &[item]) {
                    Ok(found) => found.into_iter().map(item_id).collect(),
                    Err(_) => vec![*item],
                })
                .collect();
            let found = board.bounds(&ids.concat(), true)?;
            let missing = items.iter().zip(&ids).filter(|(_, ids)| {
                let mut boxes = found.iter();
                !boxes.any(|(id, _)| ids.contains(&id.as_str()))
            });
            let missing: Vec<_> = missing.map(|(item, _)| *item).collect();
            all_there(&missing, "the board")?;
            around(found.into_iter().map(|(_, b)| b)).map(|b| grown(b, margin))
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

/// KiCad keeps places in nanometres in 32 bits.
const LARGEST: f64 = 2147.0;

/// The most a 3D view is enlarged. It shows less than a tenth of a millimetre then.
const MAX_ZOOM: f64 = 100.0;

/// Refuses to show some of the items as if they were all.
fn all_there(missing: &[&str], place: &str) -> Result<(), ApiError> {
    if missing.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "{place} has nothing to show for {}",
        missing.join(", ")
    )))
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

/// The options of a 3D view.
fn view_of(args: &Args) -> Result<Json, ApiError> {
    let side = args.text("side")?.unwrap_or("top");
    if !["top", "bottom", "left", "right", "front", "back"].contains(&side) {
        return Err(invalid(format!("there is no side {side}")));
    }
    let zoom = args.number("zoom")?.unwrap_or(1.0);
    if !(zoom > 0.0 && zoom <= MAX_ZOOM) {
        return Err(invalid(format!(
            "zoom is not above 0 and at most {MAX_ZOOM}"
        )));
    }
    let mut options = json!({ "side": format!("RS_{}", side.to_uppercase()), "zoom": zoom });
    if let Some([x, y, z]) = numbers::<3>(args, "rotation")? {
        options["rotation"] = json!({ "xNm": x, "yNm": y, "zNm": z });
    }
    Ok(options)
}

fn render(board: &Document, args: &Args) -> Result<Shot, ApiError> {
    let folder = Scratch::new()?;
    let file = folder.0.join("board.png");
    picture(board, "render", &view_of(args)?, &file)?;
    finish(folder, &file, None)
}

fn sheet(
    kicad: &Toolbox,
    args: &Args,
    items: &[&str],
    region: Option<[f64; 4]>,
    margin: f64,
) -> Result<Shot, ApiError> {
    let schematic: Schematic = kicad.schematic()?;
    let mut sheet = super::sheet(&schematic, args.text("sheet")?.unwrap_or("/"))?;
    let mut region = region;
    if region.is_none() && !items.is_empty() {
        let placed = Placed::read(kicad)?;
        let mut boxes = Vec::new();
        let mut missing = Vec::new();
        for item in items {
            let before = boxes.len();
            // A part may have units on other sheets; the first one decides without a sheet.
            let units = placed.named(&[item]).unwrap_or_default();
            let mut units = units.into_iter().map(|i| &placed.symbols[i]);
            let given = args.text("sheet")?.is_some() || !boxes.is_empty();
            let unit = units.find(|(at, _)| !given || placed.sheets[*at].path == sheet.path);
            if let Some((at, symbol)) = unit {
                sheet = placed.sheets[*at].clone();
                boxes.extend(extent(symbol));
            } else {
                let found = schematic.on(&sheet).items_by_id(&[item])?;
                boxes.extend(found.iter().filter_map(extent));
            }
            if boxes.len() == before {
                missing.push(*item);
            }
        }
        all_there(&missing, &format!("sheet {}", sheet.names))?;
        region = around(boxes.into_iter()).map(|b| grown(b, margin));
    }
    // KiCad is asked for a page by its number alone.
    let sheets = schematic.sheets()?;
    let same = sheets.iter().filter(|s| s.page == sheet.page);
    let same: Vec<_> = same.map(|s| s.names.as_str()).collect();
    if same.len() > 1 {
        return Err(invalid(format!(
            "the sheets {} have the same page number {:?}, so KiCad cannot be asked for one of them: give each its own",
            same.join(" "),
            sheet.page
        )));
    }
    if sheets.len() > 1 && sheet.page.is_empty() {
        return Err(invalid(format!(
            "sheet {} has no page number to ask KiCad for it: give it one",
            sheet.names
        )));
    }
    let copy = Copy::to_export(kicad, &schematic)?;
    let source = copy.as_ref().map_or(&*schematic, |c| &c.document);
    let folder = Scratch::new()?;
    let options = if sheets.len() == 1 {
        json!({ "plotSettings": { "plotAll": true } })
    } else {
        json!({ "plotSettings": { "plotAll": false, "plotPages": [sheet.page] } })
    };
    let files = picture(source, "schematic_svg", &options, &folder.0)?;
    let file = match &files[..] {
        [file] => file,
        [] => return Err(invalid("KiCad made no picture")),
        _ => {
            return Err(invalid(format!(
                "KiCad made {} pictures for page {}: which one is sheet {} cannot be told",
                files.len(),
                sheet.page,
                sheet.names
            )));
        }
    };
    let mut out = finish(folder, file, region)?;
    out.about["sheet"] = json!(sheet.names);
    Ok(out)
}

/// Cuts a drawing to a region.
fn finish(folder: Scratch, file: &Path, region: Option<[f64; 4]>) -> Result<Shot, ApiError> {
    let mut about = json!({});
    if let Some(region) = region {
        let svg = std::fs::read_to_string(file).map_err(io(file))?;
        std::fs::write(file, cut(&svg, region)?).map_err(io(file))?;
        about["region"] = json!(region);
    }
    if !file.is_file() {
        return Err(invalid("KiCad made no picture"));
    }
    Ok(Shot {
        folder,
        file: file.to_owned(),
        about,
    })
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
        assert_eq!(
            reach(&parse(footprint).unwrap()).to_string(),
            (5.0 + 0.5_f64.sqrt()).to_string()
        );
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

    /// KT-TOOLS-8.3
    #[test]
    fn a_footprint_reaches_as_far_as_it_is_drawn() {
        for (item, far) in [
            // Its own place on the board does not count.
            ("(pad \"1\" smd rect (at 14 0) (size 8 6))", 19.0),
            (
                "(pad \"1\" thru_hole rect (at 0 3 90) (size 6 8) (drill 1 (offset 0 2)))",
                10.0,
            ),
            (
                "(pad \"1\" smd custom (at 10 0) (size 1 1) (primitives (gr_poly (pts (xy 0 0) (xy 3 4)))))",
                15.0,
            ),
            (
                "(fp_rect (start -10 -1) (end 1 10) (stroke (width 0.2)))",
                200_f64.sqrt() + 0.1,
            ),
            ("(fp_circle (center 0 10) (end 6 10))", 16.0),
            (
                "(fp_arc (start 5 0) (mid 0 5) (end -5 0))",
                5.0 + 50_f64.sqrt(),
            ),
            ("(fp_poly (pts (xy 0 0) (xy 3 4)) (width 2))", 6.0),
            ("(zone (polygon (pts (xy 100 100) (xy 103 104))))", 5.0),
            ("(fp_line (start nan 0) (end 3 4))", 5.0),
            ("(model \"x\" (offset (xyz 50 50 0)))", 0.0),
        ] {
            let text = format!("(footprint \"x\" (at 100 100 45) {item})");
            let found = reach(&parse(&text).unwrap());
            assert!((found - far).abs() < 1e-9, "{item}: {found}, not {far}");
        }
    }

    /// KT-TOOLS-5.3
    #[test]
    fn a_copy_names_its_own_sheets() {
        let files = ["a.kicad_sch", "sub/b.kicad_sch", "../c.kicad_sch"];
        let files = files.map(|f| (PathBuf::from(f), String::new())).into();
        let named = |name: &str, by: &str| {
            let text = format!(
                "(kicad_sch (sheet (at 1 1) (property \"Sheetfile\" \"{name}\" (at 0 0 0))))"
            );
            let text = with_sheets(&text, Path::new(by), Path::new("/work/p"), &files);
            sheet_names(&text).unwrap().remove(0).1
        };
        assert_eq!(
            named("${KIPRJMOD}/sub/b.kicad_sch", "a.kicad_sch"),
            "sub/b.kicad_sch"
        );
        assert_eq!(
            named("/work/p/sub/b.kicad_sch", "sub/x.kicad_sch"),
            "b.kicad_sch"
        );
        assert_eq!(
            named("${KIPRJMOD}/../c.kicad_sch", "sub/x.kicad_sch"),
            "../../c.kicad_sch"
        );
        for same in [
            "sub/b.kicad_sch",
            "/far/b.kicad_sch",
            "${KIPRJMOD}/none.kicad_sch",
        ] {
            assert_eq!(named(same, "a.kicad_sch"), same);
        }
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
