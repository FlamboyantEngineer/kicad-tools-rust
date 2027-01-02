//! Reads `.kicad_pcb` boards and `.kicad_mod` footprints.
//!
//! [`read_board`] fills `Design::board`. [`read_footprint`] and [`read_footprints`] fill
//! `Design::footprints`: each is a board with one component at the origin, which is also what
//! [`crate::write::footprint`] takes.
//!
//! KiCad's Y axis points down and the model's up, so every coordinate changes sign in Y. Pads,
//! drawings and texts of a footprint come out in board coordinates and point back at their component.
//!
//! A board read alone knows nothing of its project. [`crate::read_project`] adds net classes, length
//! rules and text variables. [`hidden_layers`] and
//! [`apply_ratsnest_settings`] read the view settings beside a project.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use ecad_model::board::{
    Board, BoardText, Component, ComponentId, Drill, Graphic, Islands, KeepOut, Model3d, NetId,
    NetInterner, Pad, PadCopper, PadJoin, PadKind, PadShape, PinLength, TextRole, Thermal, Track,
    ValueSource, Via, ViaMask, ViaProtection, Zone, ZoneSettings,
};
use ecad_model::fabrication::{LandFunction, LandRecord};
use ecad_model::geometry::{
    Color, Contour, Coord, Point, Point3, Polygon, Shape, Size, Stroke, normalize_degrees,
};
use ecad_model::layer::{DEFAULT_BOARD_THICKNESS, Layer, LayerInfo, LayerSpan, Side};
use ecad_model::{Design, Diagnostic, Owner, SourceFormat};

use crate::Error;
use crate::common::{self, LayerMap, Placement};
use crate::faults::{self, Fault};
use crate::notes::{self, Notes};
use crate::sch::ProjectText;
use crate::sexpr::{self, Node};

mod dimension;
mod hatch;
pub(crate) mod ratsnest;
mod stackup;

pub use ratsnest::{apply_ratsnest_settings, curved_ratsnest};
pub use stackup::{StackupChanged, StackupError, change_stackup, stackup_support};

/// Square nanometres in the unit of `island_area_min`.
const NM2_PER_MM2: f64 = 1e12;

/// The layers of `board` that KiCad's local project settings, the text of a `.kicad_prl`, hide. `None` when the
/// settings do not say in a form that is known, so that the caller's own choice stays.
///
/// Only the 128-bit mask of KiCad 9 and later is read; the bits of older ones have other meanings. This is a
/// view preference of one person, which reading a project does not ask for.
///
/// ```
/// use kicad_tools::pcb::hidden_layers;
///
/// let board = ecad_model::Board::new(2);
/// let settings = r#"{"board": {"visible_layers": "ffffffff_ffffffff_ffffffff_fffffffe"}}"#;
/// assert_eq!(hidden_layers(&board, settings), Some(vec![ecad_model::Layer::TOP_COPPER]));
/// assert_eq!(hidden_layers(&board, "{}"), None);
/// ```
pub fn hidden_layers(board: &Board, settings: &str) -> Option<Vec<Layer>> {
    let json = crate::json::Json::parse(settings)?;
    let value = json.path(&["board", "visible_layers"])?.as_str()?;
    let digits = value.replace('_', "");
    if digits.len() != 32 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bits = u128::from_str_radix(&digits, 16).ok()?;
    let mut layers = board.copper_layers();
    let others = board.layers.iter().map(|info| info.layer);
    layers.extend(others.filter(|l| !matches!(l, Layer::Copper(_))));
    layers.retain(|&layer| layer_bit(layer).is_some_and(|bit| bits & (1_u128 << bit) == 0));
    Some(layers)
}

/// KiCad's number of a layer from version 9 on, below 128.
fn layer_bit(layer: Layer) -> Option<u32> {
    let side = |side: Side, top: u32| top + 2 * u32::from(side == Side::Bottom);
    let bit = match layer {
        Layer::TOP_COPPER => 0,
        Layer::BOTTOM_COPPER => 2,
        Layer::Copper(n) => 2 * (u32::from(n) + 1),
        Layer::SolderMask(s) => side(s, 1),
        Layer::Silkscreen(s) => side(s, 5),
        Layer::Adhesive(s) => side(s, 9),
        Layer::SolderPaste(s) => side(s, 13),
        Layer::User(n @ 0..=3) => 17 + 2 * u32::from(n),
        Layer::BoardOutline => 25,
        Layer::Mechanical(0) => 27,
        Layer::Courtyard(Side::Bottom) => 29,
        Layer::Courtyard(Side::Top) => 31,
        Layer::Fabrication(Side::Bottom) => 33,
        Layer::Fabrication(Side::Top) => 35,
        Layer::Mechanical(n) => 37 + 2 * u32::from(n),
        Layer::User(_) | Layer::KeepOut | Layer::Drill => return None,
    };
    (bit < 128).then_some(bit)
}

/// What a reader does with a file. The default is what the readers without options do.
///
/// ```
/// use kicad_tools::ReadOptions;
///
/// let options = ReadOptions::default().without_embedded_models();
/// let path = "docs/samples/sensor-module.kicad_pcb";
/// let design = kicad_tools::read_board_with(path, &std::fs::read_to_string(path)?, &options)?;
/// assert!(design.board.is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadOptions {
    /// Whether 3D models that are stored in the file are unpacked, which can be most of the work and memory.
    /// Without it they keep their path, `kicad-embed://<name>`.
    pub embedded_models: bool,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            embedded_models: true,
        }
    }
}

impl ReadOptions {
    /// Leaves the 3D models that are stored in the file packed: for a parts list, a net check or a search.
    #[must_use]
    pub fn without_embedded_models(mut self) -> Self {
        self.embedded_models = false;
        self
    }
}

/// Reads a `.kicad_pcb` file.
///
/// # Errors
///
/// Fails when the text is not an S-expression or not a KiCad board.
///
/// # Examples
///
/// ```
/// let path = "docs/samples/sensor-module.kicad_pcb";
/// let design = kicad_tools::read_board(path, &std::fs::read_to_string(path)?)?;
/// let board = design.board.expect("a board");
/// assert_eq!(board.copper_layer_count, 2);
/// assert_eq!(board.outlines.len(), 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_board(file_name: &str, text: &str) -> Result<Design, Error> {
    read_board_with(file_name, text, &ReadOptions::default())
}

/// [`read_board`] with options.
///
/// # Errors
///
/// The same as [`read_board`].
pub fn read_board_with(
    file_name: &str,
    text: &str,
    options: &ReadOptions,
) -> Result<Design, Error> {
    let alone = Project::default();
    read_board_of(file_name, text, &alone, options).map(|(design, _)| design)
}

/// What a project adds to its board.
#[derive(Clone, Copy, Default)]
pub(crate) struct Project<'p> {
    /// Its name and text variables, which board texts may use.
    pub(crate) text: Option<&'p ProjectText>,
    /// The `.kicad_pro`.
    pub(crate) settings: Option<&'p crate::json::Json>,
    /// The text of the `.kicad_dru`.
    pub(crate) rules: Option<&'p str>,
}

/// KiCad's identifiers of a board's items that are not locked, each list beside the one of the same name in [`Board`].
#[derive(Debug, Default)]
#[cfg_attr(
    not(feature = "edit"),
    allow(dead_code, reason = "read for changes only")
)]
pub(crate) struct ItemIds {
    pub(crate) components: Vec<Option<String>>,
    pub(crate) tracks: Vec<Option<String>>,
    pub(crate) vias: Vec<Option<String>>,
}

/// An item's `uuid`, or `tstamp` in files of KiCad 7 and older.
fn uuid<'n>(n: &'n Node) -> Option<&'n str> {
    let id = n.value("uuid").or_else(|| n.value("tstamp"));
    id.filter(|id| !id.is_empty())
}

/// [`uuid`], or `None` when the item is locked.
fn item_id(n: &Node) -> Option<String> {
    uuid(n).filter(|_| !item_is_locked(n)).map(str::to_owned)
}

/// The identifiers of all members of locked groups, and of the groups in them: KiCad locks those too.
fn in_locked_groups(root: &Node) -> HashSet<String> {
    let members = |group: &Node| -> Vec<String> {
        let list = group.child("members");
        let items = list.into_iter().flat_map(Node::items).skip(1);
        items.filter_map(Node::as_str).map(str::to_owned).collect()
    };
    let groups: HashMap<&str, &Node> = root
        .children("group")
        .filter_map(|group| Some((group.value("uuid").or_else(|| group.value("id"))?, group)))
        .collect();
    let locked = root.children("group").filter(|g| item_is_locked(g));
    let mut open: Vec<String> = locked.flat_map(members).collect();
    let mut out = HashSet::new();
    while let Some(id) = open.pop() {
        if let Some(group) = groups.get(id.as_str()).filter(|_| !out.contains(&id)) {
            open.extend(members(group));
        }
        out.insert(id);
    }
    out
}

pub(crate) fn item_is_locked(n: &Node) -> bool {
    n.flag("locked") || n.has_atom("locked")
}

/// [`read_board`] with a project, and the identifiers of the items.
#[cfg_attr(
    not(feature = "live"),
    allow(dead_code, reason = "used by the live board only")
)]
pub(crate) fn read_board_and_ids(
    file_name: &str,
    text: &str,
    project: &ProjectText,
    settings: Option<&crate::json::Json>,
    dru: Option<&str>,
) -> Result<(Design, ItemIds), Error> {
    let project = Project {
        text: Some(project),
        settings,
        rules: dru,
    };
    read_board_of(file_name, text, &project, &ReadOptions::default())
}

pub(crate) fn read_board_of(
    file_name: &str,
    text: &str,
    project: &Project<'_>,
    options: &ReadOptions,
) -> Result<(Design, ItemIds), Error> {
    let mut design = Design::new(SourceFormat::KiCad, file_name);
    design.source.board_file = Some(file_name.to_owned());
    let root = sexpr::parse_file(file_name, text, TRAILING, &mut design.diagnostics)?;
    if !root.is("kicad_pcb") {
        return Err(Error::NotKicad {
            expected: "kicad_pcb",
            found: root.head().unwrap_or("").to_owned(),
        });
    }
    design.source.version = root.value("version").map(str::to_owned);
    design
        .source
        .board_version
        .clone_from(&design.source.version);
    design.source.generator = root.value("generator").map(str::to_owned);
    let mut reader = BoardReader::new(&root, &mut design.diagnostics);
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    reader.vars = Some(BoardVars {
        title_block: root
            .child("title_block")
            .map(common::title_block)
            .unwrap_or_default(),
        file_name: base.to_owned(),
        project_name: project
            .text
            .and_then(|p| p.name.clone())
            .unwrap_or_else(|| {
                base.rsplit_once('.')
                    .map_or(base, |(stem, _)| stem)
                    .to_owned()
            }),
        variables: project
            .text
            .map(|p| p.variables.clone())
            .unwrap_or_default(),
        stored: root
            .children("property")
            .filter_map(|p| Some((p.arg_str(0)?.to_owned(), p.arg_str(1)?.to_owned())))
            .collect(),
    });
    reader.read_root(&root);
    let mut ids = std::mem::take(&mut reader.ids);
    let locked = in_locked_groups(&root);
    let lists = [&mut ids.components, &mut ids.tracks, &mut ids.vias];
    for id in lists.into_iter().flatten() {
        id.take_if(|id| locked.contains(id));
    }
    let mut board = reader.finish(file_name, text);
    crate::embedded::resolve(
        &root,
        &mut board.components,
        options,
        &mut design.diagnostics,
    );
    crate::rules::finish_board(&mut board, file_name, project, &mut design.diagnostics);
    notes::in_file(file_name, &mut design.diagnostics);
    design.board = Some(board);
    Ok((design, ids))
}

/// Reads a `.kicad_mod` footprint into a board holding just that footprint at the origin.
///
/// A `kicad_footprint_lib` file must hold exactly one footprint; use [`read_footprints`] for
/// library files with several.
///
/// # Errors
///
/// Fails when the text is not an S-expression or not a KiCad footprint.
///
/// # Examples
///
/// ```
/// let path = "docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
/// let design = kicad_tools::read_footprint(path, &std::fs::read_to_string(path)?)?;
/// let board = &design.footprints[0];
/// assert_eq!(board.components.len(), 1);
/// assert!(board.pads.iter().any(|pad| pad.number == "17"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_footprint(file_name: &str, text: &str) -> Result<Design, Error> {
    read_footprint_file(file_name, text, &ReadOptions::default(), true)
}

/// Reads every footprint of a `.kicad_mod` file: a single `footprint` (or `module`), or each
/// entry of a `kicad_footprint_lib` library, in file order. Each footprint is its own board in
/// [`Design::footprints`], at the origin.
///
/// # Errors
///
/// Fails when the text is not an S-expression, not a KiCad footprint, or a library without
/// footprints.
pub fn read_footprints(file_name: &str, text: &str) -> Result<Design, Error> {
    read_footprints_with(file_name, text, &ReadOptions::default())
}

/// [`read_footprints`] with options.
///
/// # Errors
///
/// The same as [`read_footprints`].
pub fn read_footprints_with(
    file_name: &str,
    text: &str,
    options: &ReadOptions,
) -> Result<Design, Error> {
    read_footprint_file(file_name, text, options, false)
}

/// The footprints of a parsed board or footprint file, in file order. A standalone
/// `footprint` or KiCad 5 `module` yields the root itself.
pub fn footprint_nodes<'n>(root: &'n Node<'n>) -> impl Iterator<Item = &'n Node<'n>> {
    let board = root.is("kicad_pcb");
    let parent = (board || root.is("kicad_footprint_lib")).then_some(root);
    let entries = parent.into_iter().flat_map(Node::lists);
    let single = matches!(root.head(), Some("footprint" | "module")).then_some(root);
    entries
        .filter(move |n| n.is("footprint") || (board && n.is("module")))
        .chain(single)
}

fn read_footprint_file(
    file_name: &str,
    text: &str,
    options: &ReadOptions,
    single: bool,
) -> Result<Design, Error> {
    let mut design = Design::new(SourceFormat::KiCad, file_name);
    let root = sexpr::parse_file(file_name, text, TRAILING, &mut design.diagnostics)?;
    if root.is("kicad_pcb") {
        return Err(not_a_footprint(&root));
    }
    let entries = footprint_nodes(&root);
    // Two definitions already rule out a one-item library.
    let footprints: Vec<_> = if single {
        entries.take(2).collect()
    } else {
        entries.collect()
    };
    if footprints.is_empty() || (single && footprints.len() != 1) {
        return Err(not_a_footprint(&root));
    }
    read_definitions(&mut design, text, &root, &footprints, options);
    notes::in_file(file_name, &mut design.diagnostics);
    Ok(design)
}

fn not_a_footprint(root: &Node) -> Error {
    Error::NotKicad {
        expected: "footprint",
        found: root.head().unwrap_or("").to_owned(),
    }
}

/// Fills `design` with a board per footprint; `root` carries the version, the generator and
/// embedded files.
fn read_definitions<'n>(
    design: &mut Design,
    text: &str,
    root: &'n Node<'n>,
    footprints: &[&'n Node<'n>],
    options: &ReadOptions,
) {
    design.source.version = root.value("version").map(str::to_owned);
    design.source.generator = root.value("generator").map(str::to_owned);
    // One for all footprints of the file.
    let mut budget = Budget::default();
    for footprint in footprints {
        let mut reader = BoardReader::new(&Node::List(Vec::new()), &mut design.diagnostics);
        reader.budget = budget;
        reader.version = if root.child("version").is_none() && !root.is("kicad_footprint_lib") {
            UNVERSIONED_FOOTPRINT
        } else {
            file_version(root)
        };
        // A footprint file has no layer table; every copper layer it names exists.
        let copper_count = max_inner_layer(footprint).saturating_add(2);
        reader.layers = LayerMap::new(copper_count);
        reader.board.copper_layer_count = copper_count;
        reader.read_footprint(footprint);
        budget = reader.budget;
        let board = reader.finish(&design.source.file_name, text);
        design.footprints.push(board);
    }
    let components = design
        .footprints
        .iter_mut()
        .flat_map(|board| &mut board.components);
    crate::embedded::resolve(root, components, options, &mut design.diagnostics);
}

// Mask and paste settings are inherited independently, pad over footprint over board. A
// specified zero is an override, except in files older than KiCad 9 where it meant "inherit".
#[derive(Clone, Copy, Default)]
struct PadMargins {
    mask: Option<Coord>,
    paste: Option<Coord>,
    paste_ratio: Option<f64>,
}

impl PadMargins {
    fn overridden(self, node: &Node, version: u64) -> Self {
        let legacy = version <= 20_240_201;
        let set = |v: Option<Coord>| v.filter(|&v| !(legacy && v == 0));
        let ratio = node
            .number("solder_paste_margin_ratio")
            .or_else(|| node.number("solder_paste_ratio"))
            .filter(|&r| !(legacy && r == 0.0))
            .and_then(paste_ratio);
        Self {
            mask: set(common::length(node, "solder_mask_margin")).or(self.mask),
            paste: set(common::length(node, "solder_paste_margin")).or(self.paste),
            paste_ratio: ratio.or(self.paste_ratio),
        }
    }
}

/// A paste margin ratio as written, clamped: a ratio beyond ±100 % has no meaning, and
/// clamping keeps the derived sizes in range. `None` when it is not finite.
fn paste_ratio(ratio: f64) -> Option<f64> {
    ratio.is_finite().then(|| ratio.clamp(-1.0, 1.0))
}

/// The board text size KiCad assumes when a file leaves it out: 60 mil.
const LEGACY_TEXT_SIZE: Coord = 1_524_000;

/// Diagnostic code for item kinds the reader skips.
const SKIPPED: &str = "kicad.pcb.skipped";
/// Diagnostic code for text after the end of the document.
const TRAILING: &str = "kicad.pcb.trailing-text";
/// Diagnostic code for items dropped because their layer is unknown.
const UNKNOWN_LAYER: &str = "kicad.pcb.unknown-layer";
/// Diagnostic code for pad shapes the reader does not know.
const UNKNOWN_PAD_SHAPE: &str = "kicad.pcb.unknown-pad-shape";
/// Diagnostic code for numbers that are replaced because they do not parse or are too large.
const INVALID_NUMBER: &str = "kicad.pcb.invalid-number";
/// Diagnostic code for words that are replaced because KiCad has none such.
const UNKNOWN_VALUE: &str = "kicad.pcb.unknown-value";
/// Diagnostic code for details of read items that the model cannot carry.
const UNSUPPORTED: &str = "kicad.pcb.unsupported";

/// Most bytes that the texts of one file may have together after expanding their variables. Without
/// a total, each further text of 40 bytes could ask for another [`common::MAX_EXPANDED_TEXT`].
const MAX_EXPANDED_TOTAL: usize = 64 << 20;

/// Most shapes that one file may give beyond those it writes out: hatch lines, strokes around
/// flattened arcs, and copies of custom pads for inner layers. A few bytes give hundreds of them.
const MAX_DERIVED_SHAPES: usize = 1 << 21;

/// Most points that arcs may add to the outlines and fills of the zones of one file, counted on every
/// layer that gets a copy. 45 bytes of an arc give up to 720 points, on up to 32 layers.
const MAX_ZONE_ARC_POINTS: usize = 1 << 23;

/// What a file may still ask for beyond its own size.
#[derive(Clone, Copy)]
struct Budget {
    /// Bytes of [`MAX_EXPANDED_TOTAL`].
    text: usize,
    /// The work of expanding texts.
    expansion: common::Expansion,
    /// Shapes of [`MAX_DERIVED_SHAPES`].
    shapes: usize,
    /// Points of [`MAX_ZONE_ARC_POINTS`].
    zone_points: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            text: MAX_EXPANDED_TOTAL,
            expansion: common::Expansion::default(),
            shapes: MAX_DERIVED_SHAPES,
            zone_points: MAX_ZONE_ARC_POINTS,
        }
    }
}

impl Budget {
    /// Takes `count` shapes, unless fewer are left.
    fn take_shapes(&mut self, count: usize) -> bool {
        let left = self.shapes.checked_sub(count);
        self.shapes = left.unwrap_or(self.shapes);
        left.is_some()
    }
}

pub(crate) fn pad_kind(word: &str) -> Option<PadKind> {
    Some(match word {
        "thru_hole" => PadKind::ThroughHole,
        "np_thru_hole" => PadKind::NonPlated,
        "connect" => PadKind::Connector,
        "smd" => PadKind::Smd,
        _ => return None,
    })
}

/// The drill that KiCad keeps for this pad, before a footprint scale is applied.
/// Legacy surface pads can carry a default drill or just a copper offset.
pub fn pad_drill<'n>(pad: &'n Node<'n>) -> Option<&'n Node<'n>> {
    let kind = pad_kind(pad.arg_str(1)?)?;
    drill_dimensions(pad, kind).map(|(node, _, _)| node)
}

/// A round drill takes the mean scale. A slot, even one with equal axes, takes
/// the two scales independently.
fn drill_dimensions<'n>(
    pad: &'n Node<'n>,
    kind: PadKind,
) -> Option<(&'n Node<'n>, Coord, Option<Coord>)> {
    if !matches!(kind, PadKind::ThroughHole | PadKind::NonPlated) {
        return None;
    }
    let drill = pad.child("drill")?;
    let oval = drill.has_atom("oval");
    let width = common::board_mm(drill.arg_f64(usize::from(oval))?);
    let height = oval.then(|| drill.arg_f64(2).map_or(width, common::board_mm));
    (width > 0 && height.is_none_or(|h| h > 0)).then_some((drill, width, height))
}

/// What a pad is for, by its fabrication property or as the contact of an edge connector.
fn land_function(pad: &Node, kind: PadKind) -> Option<LandFunction> {
    let mut stated = pad.children("property").filter_map(|p| p.arg_str(0));
    let stated = stated.find_map(|property| {
        Some(match property {
            "pad_prop_bga" => LandFunction::Bga,
            "pad_prop_fiducial_glob" | "pad_prop_fiducial_loc" => LandFunction::Fiducial,
            "pad_prop_testpoint" => LandFunction::Test,
            "pad_prop_heatsink" => LandFunction::Thermal,
            "pad_prop_castellated" => LandFunction::Castellated,
            "pad_prop_mechanical" => LandFunction::Mechanical,
            "pad_prop_pressfit" => LandFunction::ThroughHole,
            _ => return None,
        })
    });
    stated.or((kind == PadKind::Connector).then_some(LandFunction::Connector))
}

/// What a file loses past [`MAX_DERIVED_SHAPES`].
const STROKE_LEFT_OUT: &str = "stroke of a fill or pad shape left out (too many shapes)";

/// How many more points a flattened `(pts …)` of `node` has than the file writes.
fn added_points(node: &Node, points: usize) -> usize {
    let written = node.child("pts").map_or(0, |pts| pts.lists().count());
    points.saturating_sub(written)
}

/// The first file version whose vias can be filled, capped, plugged or covered.
pub(crate) const VIA_PROTECTION_VERSION: u64 = 20_250_228;
/// The first file version that writes overbars as `~{text}` instead of `~text~`.
pub(crate) const FIRST_NEW_OVERBARS: u64 = 20_210_606;

/// What a `module` or `footprint` file without a version is read as: KiCad 5, the last to write
/// footprint files without one.
const UNVERSIONED_FOOTPRINT: u64 = 20_171_130;

/// The first file version that stores footprint zones in the footprint's own frame.
pub(crate) const FIRST_FP_AFFINE_TRANSFORM: u64 = 20_260_616;

/// KiCad's default graphic line width, 0.1 mm.
const DEFAULT_LINE_WIDTH: Coord = 100_000;

/// KiCad's choice of which copper layers of a via or through-hole pad keep their land when
/// nothing connects there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unconnected {
    /// `remove_unused_layers`: every unconnected layer loses its land.
    RemoveAll,
    /// `keep_end_layers` as well: the span's two end layers always keep theirs.
    KeepEnds,
    /// `start_end_only`: only the two end layers have a land.
    StartEndOnly,
}

/// The via or pad whose unconnected lands are removed.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LandOf {
    /// Index into `Board.vias`.
    Via(usize),
    /// Index into `Board.pads`.
    Pad(usize),
}

/// A via or through-hole pad whose unconnected lands are removed, decided when the whole
/// board is read.
struct UnusedLayers {
    item: LandOf,
    mode: Unconnected,
    /// `zone_layer_connections`: layers flashed for zones whatever else connects; `None` when
    /// the file does not record them (KiCad works them out when filling zones).
    flashed: Option<Vec<Layer>>,
}

/// What a footprint can hold besides things to draw. The reader takes some of these from the
/// footprint itself; the others have no place in the model and change nothing that is drawn.
pub(crate) const FOOTPRINT_SETTINGS: &[&str] = &[
    "allow_missing_courtyard",
    "allow_soldermask_bridges",
    "at",
    "attr",
    "autoplace_cost180",
    "autoplace_cost90",
    "clearance",
    "component_classes",
    "custom_property",
    "descr",
    "dnp",
    "duplicate_pad_numbers_are_jumpers",
    "embedded_files",
    "embedded_fonts",
    "exclude_from_bom",
    "exclude_from_pos_files",
    "exclude_from_sim",
    "generator",
    "generator_version",
    "group",
    "height",
    "jumper_pad_groups",
    "layer",
    "locked",
    "model",
    "net_tie_pad_groups",
    "path",
    "placed",
    "private_layers",
    "sheetfile",
    "sheetname",
    "solder_mask_margin",
    "solder_paste_margin",
    "solder_paste_margin_ratio",
    "solder_paste_ratio",
    "stackup",
    "tags",
    "tedit",
    "thermal_gap",
    "thermal_width",
    "transform",
    "tstamp",
    "units",
    "uuid",
    "variant",
    "version",
    "zone_connect",
];

/// The groups of pads that the copper of a footprint joins: texts with the pad numbers between commas.
fn net_ties(footprint: &Node) -> Vec<Vec<String>> {
    let groups = footprint.child("net_tie_pad_groups").into_iter();
    let groups = groups.flat_map(|list| list.items().iter().skip(1));
    let groups = groups.filter_map(Node::as_str);
    let numbers = |group: &str| {
        // A comma in a number has a backslash before it.
        let marked = group.replace("\\,", "\0");
        let numbers = marked.split(',').map(str::trim).filter(|n| !n.is_empty());
        numbers.map(|n| n.replace('\0', ",")).collect()
    };
    groups
        .map(numbers)
        .filter(|group: &Vec<String>| !group.is_empty())
        .collect()
}

/// The via drills of a KiCad 5 net class, for vias that leave their own out.
#[derive(Clone, Copy, Default)]
struct ClassDrills {
    /// `via_drill`.
    via: Option<Coord>,
    /// `uvia_drill`, for `micro` vias.
    micro: Option<Coord>,
}

/// What board texts may refer to as `${NAME}`, besides the fields of their footprint.
struct BoardVars {
    /// The board's title block, with the keys of [`common::title_block`].
    title_block: BTreeMap<String, String>,
    /// `${FILENAME}`: the board file name.
    file_name: String,
    /// `${PROJECTNAME}`.
    project_name: String,
    /// The project's text variables.
    variables: BTreeMap<String, String>,
    /// The copy of them that the board file keeps as `property` items.
    stored: BTreeMap<String, String>,
}

/// What the board setup says of vias that make no choice of their own.
#[derive(Clone, Copy)]
pub(crate) struct ViaDefaults {
    /// Whether the solder mask covers them on top and below.
    pub(crate) tented: [bool; 2],
    pub(crate) protection: ViaProtection,
}

impl ViaDefaults {
    pub(crate) fn of(setup: Option<&Node>) -> Self {
        let mut out = Self {
            tented: [true; 2],
            protection: ViaProtection::default(),
        };
        let Some(setup) = setup else { return out };
        // A side the board setting leaves out is not tented.
        // Files older than the `tenting` token keep the choice in the plot settings.
        if setup.child("tenting").is_some() {
            out.tented = sides(setup, "tenting").map(|t| t.unwrap_or(false));
        } else if let Some(on_mask) = setup
            .child("pcbplotparams")
            .and_then(|p| p.value("viasonmask"))
        {
            let tent = !matches!(on_mask, "true" | "yes");
            out.tented = [tent; 2];
        }
        out.protection = ViaProtection {
            filled: yes(setup, "filling").unwrap_or(false),
            capped: yes(setup, "capping").unwrap_or(false),
            plugged: sides(setup, "plugging").map(|s| s.unwrap_or(false)),
            covered: sides(setup, "covering").map(|s| s.unwrap_or(false)),
        };
        out
    }
}

struct BoardReader<'d> {
    board: Board,
    ids: ItemIds,
    /// Text variables of a board file; `None` when reading footprint files.
    vars: Option<BoardVars>,
    /// Vias with unconnected-layer removal.
    unused_layers: Vec<UnusedLayers>,
    layers: LayerMap,
    net_numbers: HashMap<i64, NetId>,
    nets: NetInterner,
    /// Net ids by the name as the file spells it (still escaped), so that repeated lookups
    /// neither unescape nor allocate.
    raw_nets: HashMap<String, Option<NetId>>,
    /// The via drills of the file's `net_class` items by class name (KiCad 5 and older).
    class_drills: HashMap<String, ClassDrills>,
    edge_shapes: Vec<Shape>,
    vias: ViaDefaults,
    pad_margins: PadMargins,
    /// The file format version (`YYYYMMDD`); `u64::MAX` when the file has none.
    version: u64,
    /// The board's `pad_to_mask_clearance`, the mask expansion of tracks and shapes.
    board_mask_margin: Option<Coord>,
    diagnostics: &'d mut Vec<Diagnostic>,
    notes: Notes,
    /// The footprint being read, for the notes.
    footprint: Option<ComponentId>,
    /// The number of the pad being read, empty outside pads.
    pad: String,
    budget: Budget,
}

impl<'d> BoardReader<'d> {
    fn new(root: &Node, diagnostics: &'d mut Vec<Diagnostic>) -> Self {
        let mut board = Board {
            thickness: DEFAULT_BOARD_THICKNESS,
            ..Board::default()
        };
        let version = file_version(root);
        let (layers, infos) = layer_table(root, version);
        board.copper_layer_count = layers.copper_count;
        board.layers = infos;
        if let Some(t) = root.child("general").and_then(|g| g.number("thickness"))
            && t > 0.0
        {
            board.thickness = common::board_mm(t);
        }
        let mut reader = Self {
            board,
            ids: ItemIds::default(),
            vars: None,
            unused_layers: Vec::new(),
            layers,
            net_numbers: HashMap::new(),
            nets: NetInterner::default(),
            raw_nets: HashMap::new(),
            class_drills: HashMap::new(),
            edge_shapes: Vec::new(),
            vias: ViaDefaults::of(None),
            pad_margins: PadMargins::default(),
            version,
            board_mask_margin: None,
            diagnostics,
            notes: Notes::default(),
            footprint: None,
            pad: String::new(),
            budget: Budget::default(),
        };
        if let Some(setup) = root.child("setup") {
            reader.read_setup(setup);
        }
        reader
    }

    fn read_setup(&mut self, setup: &Node) {
        self.vias = ViaDefaults::of(Some(setup));
        self.pad_margins = PadMargins {
            mask: common::length(setup, "pad_to_mask_clearance"),
            paste: common::length(setup, "pad_to_paste_clearance"),
            paste_ratio: setup
                .number("pad_to_paste_clearance_ratio")
                .and_then(paste_ratio),
        };
        self.board_mask_margin = self.pad_margins.mask;
        let Some(stack) = setup.child("stackup") else {
            return;
        };
        let layers = &self.layers;
        stackup::read(&mut self.board, stack, &|name| layers.layer(name));
        if self.board.build.edge_plating {
            let what = "edge plating (the file does not say which edges)";
            self.note(UNSUPPORTED, what, stack);
        }
    }

    /// Counts one item the model does not carry. Every `(code, what)` pair becomes one
    /// diagnostic with the count when the board is finished.
    fn note(&mut self, code: &'static str, what: &str, node: &Node) {
        self.note_n(code, what, 1, Some(node));
    }

    fn note_n(&mut self, code: &'static str, what: &str, count: usize, node: Option<&Node>) {
        let component = self
            .footprint
            .and_then(|id| self.board.components.get(id))
            .map(|c| match c.designator.as_str() {
                // A footprint file has no designator of its own.
                name if self.vars.is_some() && !name.is_empty() => name,
                _ => c.footprint.as_str(),
            });
        let pad = self.pad.as_str();
        self.notes.add(code, what, count, node, || {
            let component = component.filter(|c| !c.is_empty())?;
            Some(if pad.is_empty() {
                component.to_owned()
            } else {
                format!("{component}.{pad}")
            })
        });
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

    /// Expands the board's text variables in a text on `layer`, as KiCad shows it: the title
    /// block (`${TITLE}`, `${REVISION}`, `${ISSUE_DATE}`, `${COMPANY}`, `${COMMENT<N>}`),
    /// `${FILENAME}`, `${PROJECTNAME}`, `${LAYER}`, then the project's variables, then the copies
    /// of them in the board. Unknown names stay as written. Footprint fields take priority, including in standalone libraries.
    fn expand_vars(
        &mut self,
        n: &Node,
        text: &mut String,
        layer: Layer,
        component: Option<ComponentId>,
    ) {
        const TOO_LARGE: &str = "text variable expansion too large";
        if !text.contains("${") {
            return;
        }
        if self.budget.text == 0 {
            self.note(UNSUPPORTED, TOO_LARGE, n);
            return;
        }
        let footprint = component.map(|id| &self.board.components[id]);
        let layers = &self.board.layers;
        let lookup = |name: &str| -> Option<&str> {
            if let Some(c) = footprint {
                match name {
                    "REFERENCE" => return Some(&c.designator),
                    "VALUE" => return Some(&c.value),
                    _ => {
                        if let Some(v) = c.properties.get(name) {
                            return Some(v);
                        }
                    }
                }
            }
            let vars = self.vars.as_ref()?;
            match name {
                "FILENAME" => Some(&vars.file_name),
                "PROJECTNAME" => Some(&vars.project_name),
                "LAYER" => layers
                    .iter()
                    .find(|l| l.layer == layer)
                    .map(|l| l.name.as_str()),
                _ => common::title_block_var(&vars.title_block, name).or_else(|| {
                    let of_project = vars.variables.get(name);
                    of_project
                        .or_else(|| vars.stored.get(name))
                        .map(String::as_str)
                        // Files leave out the fields that are not set, so these are blank.
                        .or_else(|| common::is_title_block_var(name).then_some(""))
                }),
            }
        };
        let mut expansion = self.budget.expansion;
        let expanded = common::expand_vars(text, &lookup, &mut expansion);
        let mut too_large = std::mem::take(&mut expansion.too_large);
        if let Some(expanded) = expanded {
            let left = self.budget.text.checked_sub(expanded.len());
            if left.is_some() {
                *text = expanded;
            } else {
                too_large += 1;
            }
            self.budget.text = left.unwrap_or(0);
        }
        self.budget.expansion = expansion;
        if too_large > 0 {
            self.note_n(UNSUPPORTED, TOO_LARGE, too_large, Some(n));
        }
    }

    fn read_root(&mut self, root: &Node) {
        // Numbered references can precede the net table. Read IDs as integers to avoid
        // aliasing distinct numbers or rounding a malformed fractional ID to another net.
        for n in root.children("net") {
            if let Some(name) = n.arg_str(1) {
                if let Some(num) = n.arg_str(0).and_then(|s| s.parse::<i64>().ok())
                    && num != 0
                    && let Some(id) = self.intern_net(name)
                {
                    self.net_numbers.insert(num, id);
                }
            } else if let Some(Node::Str(name)) = n.arg(0) {
                self.intern_net(name);
            }
        }
        // KiCad 5 net classes, before the vias that take their drill from them; later versions
        // keep the classes in the project file.
        for n in root.children("net_class") {
            let Some(class) = n.arg_str(0) else { continue };
            for member in n.children("add_net").filter_map(|a| a.arg_str(0)) {
                if let Some(id) = self.intern_net(member) {
                    self.board.nets[id].class = Some(class.to_owned());
                }
            }
            let drill = |name| common::length(n, name).filter(|&d| d > 0);
            self.class_drills.insert(
                class.to_owned(),
                ClassDrills {
                    via: drill("via_drill"),
                    micro: drill("uvia_drill"),
                },
            );
        }
        for n in root.lists() {
            if !n.is("footprint") && !n.is("module") {
                self.check(n);
            }
            match n.head().unwrap_or("") {
                "footprint" | "module" => self.read_footprint(n),
                "segment" | "arc" => self.read_track(n),
                "via" => self.read_via(n),
                "zone" => self.read_zone(n, None, None),
                "gr_line" | "gr_arc" | "gr_circle" | "gr_rect" | "gr_poly" | "gr_curve"
                | "gr_bbox" | "gr_ellipse" | "gr_ellipse_arc" => {
                    self.read_graphic(n, None, Placement::default());
                }
                "gr_text" => self.read_text(n, None, Placement::default(), TextRole::Plain, None),
                "gr_text_box" => {
                    self.read_text_box(n, None, Placement::default(), None);
                }
                "dimension" => self.read_dimension(n, None),
                "table" => self.read_table(n, None, Placement::default()),
                "target" => self.read_target(n),
                "image" | "point" | "barcode" => {
                    self.note(SKIPPED, n.head().unwrap_or(""), n);
                }
                "group" | "layers" | "general" | "setup" | "paper" | "title_block" | "version"
                | "generator" | "generator_version" | "host" | "page" | "property"
                | "embedded_fonts" | "embedded_files" | "generated" | "net" | "net_class" => {}
                other => self.note(SKIPPED, other, n),
            }
        }
    }

    fn net(&mut self, node: &Node) -> Option<NetId> {
        let net = node.child("net")?;
        match net.arg(0)? {
            Node::Atom(a) => {
                let num: i64 = a.parse().ok()?;
                if num == 0 {
                    return None;
                }
                if let Some(&id) = self.net_numbers.get(&num) {
                    // A stale net code must not connect the pad to a different rail.
                    // KiCad orphans the pad when its stated net name disagrees.
                    if node.is("pad")
                        && let Some(name) = net.arg_str(1)
                        && self.raw_nets.get(name) != Some(&Some(id))
                        && self.board.nets[id].name != common::unescape_text(&self.overbars(name))
                    {
                        let what = "pad net name disagrees with its ID (unconnected)";
                        self.note(UNKNOWN_VALUE, what, net);
                        return None;
                    }
                    return Some(id);
                }
                let name = net.arg_str(1)?;
                self.intern_net(name)
            }
            Node::Str(name) => self.intern_net(name),
            Node::List(_) => None,
        }
    }

    /// The net called `raw` (as escaped in the file), added when new; `None` for no name.
    fn intern_net(&mut self, raw: &str) -> Option<NetId> {
        if let Some(&id) = self.raw_nets.get(raw) {
            return id;
        }
        let name = common::unescape_text(&self.overbars(raw));
        let id = self.nets.intern(&mut self.board, &name);
        self.raw_nets.insert(raw.to_owned(), id);
        id
    }

    /// A text as KiCad reads it: files before [`FIRST_NEW_OVERBARS`] write overbars as
    /// `~text~`, converted to today's `~{text}`.
    fn overbars<'a>(&self, raw: &'a str) -> std::borrow::Cow<'a, str> {
        if self.version < FIRST_NEW_OVERBARS {
            std::borrow::Cow::Owned(common::convert_overbars(raw))
        } else {
            std::borrow::Cow::Borrowed(raw)
        }
    }

    /// The item's layer: `(layer …)`, or for KiCad 9+ copper items with solder mask
    /// `(layers "F.Cu" "F.Mask")` the copper layer (else the first layer that maps).
    fn layer_of(&self, node: &Node) -> Option<Layer> {
        if let Some(name) = node.value("layer") {
            return self.layers.layer(name);
        }
        let ls = node.child("layers")?;
        let mapped = || {
            (0..)
                .map_while(|i| ls.arg_str(i))
                .filter_map(|n| self.layers.layer(n))
        };
        mapped()
            .find(|l| matches!(l, Layer::Copper(_)))
            .or_else(|| mapped().next())
    }

    /// [`Self::layer_of`], noting an item dropped because its layer is unknown.
    fn layer_or_note(&mut self, node: &Node) -> Option<Layer> {
        let layer = self.layer_of(node);
        if layer.is_none() {
            let name = node
                .value("layer")
                .or_else(|| node.child("layers").and_then(|l| l.arg_str(0)))
                .unwrap_or("")
                .to_owned();
            self.note(
                UNKNOWN_LAYER,
                &format!("item on unknown layer `{name}`"),
                node,
            );
        }
        layer
    }

    /// The mask expansion of an outer-copper item whose `(layers …)` also lists the solder
    /// mask of its side, or `None` when it has no mask opening. `width` is the stroke width;
    /// a negative margin never shrinks a stroke below nothing.
    fn item_mask(&self, node: &Node, layer: Layer, width: Coord) -> Option<(Side, Coord)> {
        let side = match layer {
            Layer::Copper(_) => layer.side()?,
            _ => return None,
        };
        let mask = Layer::SolderMask(side);
        let ls = node.child("layers")?;
        if !(0..)
            .map_while(|i| ls.arg_str(i))
            .any(|n| self.layers.layer(n) == Some(mask))
        {
            return None;
        }
        let margin = common::length(node, "solder_mask_margin")
            .or(self.board_mask_margin)
            .unwrap_or(0);
        Some((side, margin.max(-width / 2)))
    }

    /// A segment or arc track.
    fn read_track(&mut self, n: &Node) {
        let Some(shape) = common::shape(n) else {
            self.note(SKIPPED, "track without a start or an end", n);
            return;
        };
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        let width = common::length(n, "width").unwrap_or(0);
        let net = self.net(n);
        if let Some((side, margin)) = self.item_mask(n, layer, width) {
            self.board.graphics.push(Graphic {
                id: uuid(n).map(str::to_owned),
                layer: Layer::SolderMask(side),
                shape: shape.clone(),
                stroke: Stroke {
                    width: width + 2 * margin,
                    ..Stroke::default()
                },
                filled: false,
                component: None,
                net: None,
                clear: false,
                keepout: None,
            });
        }
        self.ids.tracks.push(item_id(n));
        self.board.tracks.push(Track {
            id: uuid(n).map(str::to_owned),
            layer,
            width,
            shape,
            net,
            component: None,
        });
    }

    /// Expand front/inner/back and explicit padstack entries only within the item's span.
    fn stack_layers(&self, entry: &Node, span: LayerSpan) -> Vec<Layer> {
        match entry.arg_str(0) {
            Some("Inner") => (1..self.layers.copper_count.saturating_sub(1))
                .map(Layer::Copper)
                .filter(|&layer| span.contains(layer))
                .collect(),
            Some(name) => self
                .layers
                .layer(name)
                .filter(|&layer| span.contains(layer))
                .into_iter()
                .collect(),
            None => Vec::new(),
        }
    }

    /// The drill a via without its own takes from the file's net classes: that of its net's
    /// class, else that of `Default`.
    fn class_drill(&self, net: Option<NetId>, micro: bool) -> Option<Coord> {
        let class = net.and_then(|id| self.board.nets.get(id)?.class.as_deref());
        class.into_iter().chain(["Default"]).find_map(|name| {
            let drills = self.class_drills.get(name)?;
            if micro { drills.micro } else { drills.via }
        })
    }

    /// What closes a via besides its tenting: its own choices, else those of the board. Files
    /// older than these features leave them all off.
    fn via_protection(&self, n: &Node) -> ViaProtection {
        if self.version < VIA_PROTECTION_VERSION {
            return ViaProtection::default();
        }
        let board = self.vias.protection;
        let own = |name, default: [bool; 2]| {
            let [front, back] = sides(n, name);
            [front.unwrap_or(default[0]), back.unwrap_or(default[1])]
        };
        ViaProtection {
            filled: yes(n, "filling").unwrap_or(board.filled),
            capped: yes(n, "capping").unwrap_or(board.capped),
            plugged: own("plugging", board.plugged),
            covered: own("covering", board.covered),
        }
    }

    fn read_via(&mut self, n: &Node) {
        let (position, _) = common::at(n);
        // KiCad reads the span from `(layers …)` only for a typed via; a via without a type
        // is through, whatever pair it names.
        let typed = ["blind", "buried", "micro"].iter().any(|t| n.has_atom(t));
        let span = if let Some(ls) = n.child("layers") {
            let first = ls.arg_str(0).unwrap_or("");
            let last = ls.arg_str(1).unwrap_or("");
            match (self.layers.layer(first), self.layers.layer(last)) {
                (Some(Layer::Copper(_)), Some(Layer::Copper(_))) if !typed => LayerSpan::THROUGH,
                (Some(Layer::Copper(a)), Some(Layer::Copper(b))) if a != b => LayerSpan {
                    from: Layer::Copper(a.min(b)),
                    to: Layer::Copper(a.max(b)),
                },
                _ if first == "*.Cu" && last.is_empty() => LayerSpan::THROUGH,
                _ => {
                    self.note(
                        UNKNOWN_LAYER,
                        &format!("skipped via with invalid copper span `{first}` to `{last}`"),
                        n,
                    );
                    return;
                }
            }
        } else {
            LayerSpan::THROUGH
        };
        let diameter = common::length(n, "size").unwrap_or(0);
        let net = self.net(n);
        let drill = common::length(n, "drill")
            .or_else(|| self.class_drill(net, n.has_atom("micro")))
            .unwrap_or_else(|| {
                self.note(
                    UNSUPPORTED,
                    "via without a drill (net class default unknown, 0 used)",
                    n,
                );
                0
            });
        // A via padstack gives other copper layers their own land size; `"Inner"` stands for
        // every inner layer.
        let mut layer_diameters: Vec<(Layer, Coord)> = Vec::new();
        if let Some(stack) = n.child("padstack") {
            for l in stack.children("layer") {
                let Some(size) = common::length(l, "size") else {
                    continue;
                };
                for layer in self.stack_layers(l, span) {
                    layer_diameters.retain(|(l, _)| *l != layer);
                    if size != diameter {
                        layer_diameters.push((layer, size));
                    }
                }
            }
        }
        let mut via = Via {
            id: uuid(n).map(str::to_owned),
            component: None,
            position,
            diameter,
            drill,
            span,
            net,
            mask: [ViaMask::Covered; 2],
            layer_diameters,
            protection: self.via_protection(n),
        };
        // A via opens the mask on a side it reaches unless tented there: its land grown by
        // the board's mask expansion, which never shrinks it below nothing.
        let [front, back] = sides(n, "tenting");
        let tented = [
            front.unwrap_or(self.vias.tented[0]),
            back.unwrap_or(self.vias.tented[1]),
        ];
        for side in [Side::Top, Side::Bottom] {
            let outer = match side {
                Side::Top => Layer::TOP_COPPER,
                Side::Bottom => Layer::BOTTOM_COPPER,
            };
            if tented[side as usize] || !(span.from == outer || span.to == outer) {
                continue;
            }
            let land = via.diameter_on(outer).unwrap_or(diameter);
            let margin = self.board_mask_margin.unwrap_or(0).max(-land / 2);
            via.mask[side as usize] = ViaMask::open_with_margin(land, margin);
        }
        // Unconnected-layer removal is decided once every track is known.
        self.queue_unused_layers(n, LandOf::Via(self.board.vias.len()));
        self.ids.vias.push(item_id(n));
        self.board.vias.push(via);
    }

    /// The points of an outline or fill of a zone that `copies` layers get. Past
    /// [`MAX_ZONE_ARC_POINTS`] its arcs become two straight lines each.
    fn zone_points(&mut self, node: &Node, copies: usize) -> Vec<Point> {
        let points = common::pts(node);
        let added = added_points(node, points.len()).saturating_mul(copies);
        if let Some(left) = self.budget.zone_points.checked_sub(added) {
            self.budget.zone_points = left;
            return points;
        }
        self.note(
            UNSUPPORTED,
            "arcs of a zone drawn as straight lines (too many points)",
            node,
        );
        common::coarse_pts(node)
    }

    /// Reads a zone. `place` moves the outline of footprint zones of files that store it in
    /// the footprint's own frame (version 20260616 and later); older files store it in board
    /// coordinates. Fills are in board coordinates in every version.
    fn read_zone(&mut self, n: &Node, component: Option<ComponentId>, place: Option<Placement>) {
        let place = place
            .filter(|_| self.version >= FIRST_FP_AFFINE_TRANSFORM)
            .unwrap_or_default();
        let placed =
            |pts: Vec<Point>| -> Vec<Point> { pts.into_iter().map(|p| place.apply(p)).collect() };
        let mut layers: Vec<Layer> = Vec::new();
        let names = n
            .child("layers")
            .into_iter()
            .flat_map(|ls| (0..).map_while(|i| ls.arg_str(i)));
        for name in n.value("layer").into_iter().chain(names) {
            let expanded = self.layers.expand(name);
            if expanded.is_empty() && name != "*In.Cu" {
                self.note(UNKNOWN_LAYER, &format!("unknown zone layer `{name}`"), n);
            }
            for layer in expanded {
                if !layers.contains(&layer) {
                    layers.push(layer);
                }
            }
        }
        if layers.is_empty() {
            return;
        }
        // The first `polygon` is the outline, later ones are holes in it.
        let mut polygons = n.children("polygon");
        let outline_pts = polygons.next();
        let outline_pts = outline_pts.map(|p| self.zone_points(p, layers.len()));
        let mut outline = Contour::from_points(&placed(outline_pts.unwrap_or_default()));
        let mut holes: Vec<Contour> = polygons
            .map(|p| placed(self.zone_points(p, layers.len())))
            .filter(|pts| pts.len() >= 3)
            .map(|pts| Contour::from_points(&pts))
            .collect();
        let keepout = zone_keepout(n);
        // KiCad repairs stale zone codes from the legacy name, even for a net
        // missing from the table. Rule areas and non-copper layers name no net.
        let net = if keepout.is_some() || !layers.iter().any(|l| l.is_copper()) {
            None
        } else if let Some(raw) = n.value("net_name").filter(|s| !s.is_empty()) {
            self.intern_net(raw)
        } else {
            self.net(n)
        };
        // Before 20250210 a fill without `(filled_areas_thickness no)` was stroked: the stored
        // polygons are the centre line of a `min_thickness` wide outline.
        let stroked = keepout.is_none()
            && self.version < 20_250_210
            && !n
                .child("filled_areas_thickness")
                .is_some_and(|t| matches!(t.arg_str(0), Some("no" | "false")));
        let min_thickness = common::length(n, "min_thickness").unwrap_or(0);
        let half_stroke = if stroked { min_thickness / 2 } else { 0 };
        let priority = n.number("priority").unwrap_or(0.0) as i32;
        let mut name = n.value("name").map(str::to_owned);
        let mut fills: HashMap<Layer, Vec<Polygon>> = HashMap::new();
        for f in n.children("filled_polygon") {
            // Only old fills without a layer inherit the zone's first layer.
            let layer = if let Some(name) = f.value("layer") {
                let Some(layer) = self.layers.layer(name).filter(|l| layers.contains(l)) else {
                    self.note(
                        UNKNOWN_LAYER,
                        &format!("skipped fill outside zone layers `{name}`"),
                        f,
                    );
                    continue;
                };
                layer
            } else {
                layers[0]
            };
            // Fills are always in board coordinates: KiCad fills from the placed outline.
            let pts = self.zone_points(f, 1);
            if pts.len() >= 3 {
                let fill = fills.entry(layer).or_default();
                if half_stroke > 0 && !self.budget.take_shapes(added_points(f, pts.len())) {
                    self.note(UNSUPPORTED, STROKE_LEFT_OUT, f);
                } else if half_stroke > 0 {
                    for (i, &a) in pts.iter().enumerate() {
                        let b = pts[(i + 1) % pts.len()];
                        fill.push(Polygon::simple(stadium(a, b, half_stroke)));
                    }
                }
                fill.push(Polygon::simple(Contour::from_points(&pts)));
            }
        }
        // KiCad 4 segment fills, used only when the zone has no fill polygons: each segment
        // is a `min_thickness` wide stroke on the zone's first layer.
        if fills.is_empty()
            && let Some(&layer) = layers.first()
        {
            let half = min_thickness / 2;
            let strokes: Vec<Polygon> = n
                .children("fill_segments")
                .flat_map(|f| f.children("pts"))
                .filter_map(|p| {
                    let a = p.lists().next().map(|xy| common::xy_at(xy, 0))?;
                    let b = p.lists().nth(1).map(|xy| common::xy_at(xy, 0))?;
                    Some(Polygon::simple(stadium(a, b, half)))
                })
                .collect();
            if half > 0 && !strokes.is_empty() {
                fills.insert(layer, strokes);
            }
        }
        let settings = zone_settings(n).filter(|_| keepout.is_none());
        // Every layer gets its own copy; the last one takes the original.
        let mut layers = layers.into_iter().peekable();
        while let Some(layer) = layers.next() {
            let last = layers.peek().is_none();
            self.board.zones.push(Zone {
                settings: settings.clone().filter(|_| layer.is_copper()),
                id: uuid(n).map(str::to_owned),
                layer,
                net: net.filter(|_| layer.is_copper()),
                outline: if last {
                    std::mem::take(&mut outline)
                } else {
                    outline.clone()
                },
                holes: if last {
                    std::mem::take(&mut holes)
                } else {
                    holes.clone()
                },
                fill: fills.remove(&layer).unwrap_or_default(),
                priority,
                keepout,
                component,
                name: if last { name.take() } else { name.clone() },
            });
        }
    }

    fn read_graphic(&mut self, n: &Node, component: Option<ComponentId>, place: Placement) {
        let Some(local) = common::shape(n).or_else(|| ellipse(n)) else {
            self.note(SKIPPED, n.head().unwrap_or(""), n);
            return;
        };
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        // Default fill depends on the file primitive. Converting a rounded rectangle
        // to a polygon first would turn a stroked outline into a solid copper pour.
        let mut stroke = common::stroke(n);
        let filled = shape_filled(n, &local, layer == Layer::BoardOutline, stroke.width);
        // Keep all four corner arcs through arbitrary footprint rotations and outline assembly.
        let local = match local {
            Shape::Rect {
                min,
                max,
                corner_radius,
            } if corner_radius > 0 => Shape::Polygon(Polygon::simple(Contour::rounded_rect(
                min,
                max,
                corner_radius,
            ))),
            other => other,
        };
        let shape = place.shape(&local);
        if common::is_open(&shape) {
            common::line_endings(n, &mut stroke, false);
            if place.is_scaled() {
                for e in [&mut stroke.start_ending, &mut stroke.end_ending]
                    .into_iter()
                    .flatten()
                {
                    let k = place.linear();
                    e.length = common::scale_length(e.length, k);
                    e.width = common::scale_length(e.width, k);
                    e.stroke_width = common::scale_length(e.stroke_width, k);
                }
            }
        }
        if place.is_scaled() && stroke.width > 0 {
            stroke.width = common::scale_length(stroke.width, place.linear());
        }
        // Only filled shapes may have no stroke; KiCad gives the others its default width.
        if stroke.width <= 0 && !filled {
            stroke.width = DEFAULT_LINE_WIDTH;
        }
        if layer == Layer::BoardOutline {
            self.edge_shapes.push(shape.clone());
        }
        let net = self.net(n);
        let mask = self.item_mask(n, layer, stroke.width);
        // Hatched fills: lines as wide as the stroke inside the shape, on the same layer.
        if let Some(slopes) = common::pcb_fill_token(n).and_then(hatch::slopes)
            && stroke.width > 0
        {
            let lines = hatch::lines(&shape, slopes, stroke.width, self.budget.shapes);
            if lines.is_none() {
                self.note(UNSUPPORTED, "hatch lines left out (too many shapes)", n);
            }
            // The next ones need not be tried.
            let used = lines.as_ref().map_or(self.budget.shapes, Vec::len);
            self.budget.shapes -= used;
            for (start, end) in lines.unwrap_or_default() {
                self.board.graphics.push(Graphic {
                    id: uuid(n).map(str::to_owned),
                    layer,
                    shape: Shape::Line { start, end },
                    stroke: Stroke {
                        width: stroke.width,
                        color: stroke.color,
                        ..Stroke::default()
                    },
                    filled: false,
                    component,
                    net,
                    clear: false,
                    keepout: None,
                });
            }
        }
        let graphic = Graphic {
            id: uuid(n).map(str::to_owned),
            clear: false,
            keepout: None,
            layer,
            shape,
            stroke,
            filled,
            component,
            net,
        };
        // A copper shape with solder mask also opens the mask over itself, grown by the
        // margin (a filled shape keeps at least its own outline).
        if let Some((side, margin)) = mask {
            let mut opening = Graphic {
                layer: Layer::SolderMask(side),
                net: None,
                ..graphic.clone()
            };
            opening.stroke.width = if filled {
                (graphic.stroke.width + 2 * margin).max(0)
            } else {
                graphic.stroke.width + 2 * margin
            };
            self.board.graphics.push(opening);
        }
        self.board.graphics.push(graphic);
    }

    fn read_text(
        &mut self,
        n: &Node,
        component: Option<ComponentId>,
        place: Placement,
        role: TextRole,
        content: Option<&str>,
    ) {
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        let knockout = n.child("layer").is_some_and(|l| l.has_atom("knockout"));
        let raw = self.overbars(content.or_else(|| n.arg_str(0)).unwrap_or(""));
        let mut text = common::text(n, &raw, self.version);
        legacy_text_size(n, &mut text);
        if component.is_some() && n.is("fp_text") && text.text.contains('%') {
            // KiCad 5 spellings of the text variables. Only a footprint has the two fields; in a
            // board text "%RH" is an ordinary text.
            text.text = text
                .text
                .replace("%V", "${VALUE}")
                .replace("%R", "${REFERENCE}");
        }
        text.position = place.apply(text.position);
        scale_text(&mut text, place);
        if component.is_some() {
            // Footprint text keeps upright unless `unlocked`: KiCad draws it at its angle
            // folded into (-90°, 90°], with the justification as stored.
            let unlocked =
                n.flag("unlocked") || n.child("at").is_some_and(|a| a.has_atom("unlocked"));
            if !unlocked {
                text.rotation = upright(text.rotation);
            }
        } else {
            // KiCad shows every board-level text; `hide` is not supported there.
            text.visible = true;
        }
        self.expand_vars(n, &mut text.text, layer, component);
        text.rotation = normalize_degrees(text.rotation);
        self.board.texts.push(BoardText {
            id: uuid(n).map(str::to_owned),
            layer,
            text,
            role,
            component,
            knockout,
            frame: None,
        });
    }

    /// A text box: the text is anchored inside the box by its justification, inset by the
    /// margins, and the border is drawn when enabled. A table cell (`cell` is the table's
    /// layer) takes the table's layer when it names none and never draws its own border.
    /// Returns the drawn corners of the box and the angle of its text.
    fn read_text_box(
        &mut self,
        n: &Node,
        component: Option<ComponentId>,
        place: Placement,
        cell: Option<Layer>,
    ) -> Option<(Vec<Point>, f64)> {
        use ecad_model::geometry::{HAlign, VAlign};
        let layer = match cell {
            Some(table) => self.layer_of(n).unwrap_or(table),
            None => self.layer_or_note(n)?,
        };
        let raw = self.overbars(n.arg_str(0).unwrap_or(""));
        let mut text = common::text(n, &raw, self.version);
        legacy_text_size(n, &mut text);
        // KiCad 10.99 scales the corners of a footprint text box, keeping the font,
        // margins and border stroke at their original dimensions.
        // Unlike footprint texts, a footprint text box stores its angle relative to the
        // footprint (KiCad rotates it by the footprint orientation after reading). KiCad draws
        // text boxes at their angle, without the keep-upright fold of plain texts.
        let own = n.number("angle").filter(|a| a.is_finite()).unwrap_or(0.0);
        let parent = if component.is_some() {
            place.rotation
        } else {
            0.0
        };
        text.rotation = normalize_degrees(own + parent);
        let corners: Vec<Point> = match (common::point(n, "start"), common::point(n, "end")) {
            // KiCad 11 keeps the rectangle unrotated (in the footprint's own axes) and turns
            // it about its centre by the text angle; only the
            // centre goes through the footprint placement, the half sizes are scaled.
            (Some(a), Some(b)) if self.version >= FIRST_FP_AFFINE_TRANSFORM => {
                let [sx, sy] = place.scale;
                let centre = place.apply(Point::new(a.x + (b.x - a.x) / 2, a.y + (b.y - a.y) / 2));
                let hw = ((b.x - a.x).abs() as f64 / 2.0) * sx;
                let hh = ((b.y - a.y).abs() as f64 / 2.0) * sy;
                [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
                    .into_iter()
                    .map(|(x, y)| (centre + Point::from_f64(x, y)).rotated(centre, text.rotation))
                    .collect()
            }
            (Some(a), Some(b)) => [a, Point::new(b.x, a.y), b, Point::new(a.x, b.y)]
                .into_iter()
                .map(|p| place.apply(p))
                .collect(),
            _ => common::pts(n).into_iter().map(|p| place.apply(p)).collect(),
        };
        let stroke = common::stroke(n);
        if !corners.is_empty() {
            // Work in the text's own frame: x along the reading direction, y up.
            let (sin, cos) = text.rotation.to_radians().sin_cos();
            let along = |p: Point| p.x as f64 * cos + p.y as f64 * sin;
            let up = |p: Point| -(p.x as f64) * sin + p.y as f64 * cos;
            let fold = |f: &dyn Fn(Point) -> f64, max: bool| {
                corners
                    .iter()
                    .map(|&p| f(p))
                    .fold(if max { f64::MIN } else { f64::MAX }, |a, b| {
                        if max { a.max(b) } else { a.min(b) }
                    })
            };
            let (x0, x1) = (fold(&along, false), fold(&along, true));
            let (y0, y1) = (fold(&up, false), fold(&up, true));
            // Without `margins`, KiCad's legacy margin: half the border plus 3/4 of the text
            // height.
            let legacy = (stroke.width.max(0) as f64 / 2.0).round()
                + (text.style.height as f64 * 0.75).round();
            let margins: [f64; 4] = n.child("margins").map_or([legacy; 4], |m| {
                std::array::from_fn(|i| m.arg_f64(i).map_or(legacy, |v| common::board_mm(v) as f64))
            });
            let [left, top, right, bottom] = margins;
            // Mirrored text is anchored from the other side.
            let h = match (text.style.h_align, text.style.mirrored) {
                (HAlign::Left, true) => HAlign::Right,
                (HAlign::Right, true) => HAlign::Left,
                (h, _) => h,
            };
            let x = match h {
                HAlign::Left => x0 + left,
                HAlign::Right => x1 - right,
                HAlign::Center => f64::midpoint(x0, x1),
            };
            let y = match text.style.v_align {
                VAlign::Top => y1 - top,
                VAlign::Bottom => y0 + bottom,
                VAlign::Middle => f64::midpoint(y0, y1),
            };
            text.position = Point::from_f64(x * cos - y * sin, x * sin + y * cos);
            // The `border` token came with file version 20230825; before it, KiCad enables
            // the border whenever the stroke has a width of zero or more.
            let border = if self.version < 20_230_825 {
                n.child("stroke")
                    .and_then(|s| s.number("width"))
                    .is_some_and(|w| w >= 0.0)
            } else {
                n.flag("border")
            };
            if border && stroke.width > 0 && cell.is_none() {
                self.board.graphics.push(Graphic {
                    id: uuid(n).map(str::to_owned),
                    layer,
                    shape: Shape::Polygon(Polygon::simple(Contour::from_points(&corners))),
                    stroke,
                    filled: false,
                    component,
                    net: None,
                    clear: false,
                    keepout: None,
                });
            }
        }
        self.expand_vars(n, &mut text.text, layer, component);
        let angle = text.rotation;
        self.board.texts.push(BoardText {
            id: uuid(n).map(str::to_owned),
            layer,
            text,
            role: TextRole::Plain,
            component,
            knockout: n.flag("knockout"),
            frame: None,
        });
        Some((corners, angle))
    }

    fn read_footprint(&mut self, n: &Node) {
        let place = footprint_placement(n);
        let margins = self.pad_margins.overridden(n, self.version);
        let lib_id = n.arg_str(0).unwrap_or("");
        // The footprint name never carries the library: `Lib:Name` gives `Name` and the
        // library `Lib`, while a schematic symbol keeps its Footprint field as written
        // (`Lib:Name`), so the part after the colon matches on both sides.
        let (library, footprint) = match lib_id.split_once(':') {
            Some((l, f)) => ((!l.is_empty()).then(|| l.to_owned()), f.to_owned()),
            None => (None, lib_id.to_owned()),
        };
        // KiCad 5 writes the board's own name for the layer, such as `Bottom`.
        let named = n.value("layer");
        let layer = named.and_then(|name| self.layers.layer(name));
        if let (Some(name), None) = (named, layer) {
            let what = format!("footprint on unknown layer `{name}` (placed on the top)");
            self.note(UNKNOWN_LAYER, &what, n);
        }
        let side = match layer {
            Some(Layer::BOTTOM_COPPER) => Side::Bottom,
            _ => Side::Top,
        };
        let mut component = Component {
            footprint,
            library,
            position: place.origin,
            rotation: normalize_degrees(place.rotation),
            side,
            // The schematic link is the symbol's uuid, the last segment of `path`; without
            // one, the footprint's own id.
            uid: n
                .value("path")
                .and_then(|p| p.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .or_else(|| n.value("uuid"))
                .or_else(|| n.value("tstamp"))
                .map(str::to_owned),
            id: uuid(n).map(str::to_owned),
            ..Component::default()
        };
        // Metadata first: footprint texts substitute the designator and value.
        for c in n.lists() {
            match c.head().unwrap_or("") {
                "property" => {
                    let (Some(k), Some(v)) = (c.arg_str(0), c.arg_str(1)) else {
                        continue;
                    };
                    let v = common::unescape_text(v);
                    match k {
                        "Reference" => component.designator.clone_from(&v),
                        "Value" => component.value.clone_from(&v),
                        _ => {}
                    }
                    let canonical = match k {
                        "Description" => Some("description"),
                        "Datasheet" => Some("datasheet"),
                        _ => None,
                    };
                    if let Some(key) = canonical
                        && !v.is_empty()
                        && v != "~"
                    {
                        component.properties.insert(key.to_owned(), v.clone());
                    }
                    component.properties.insert(k.to_owned(), v);
                }
                "fp_text" => {
                    let field = match c.arg_str(0) {
                        Some("reference") => &mut component.designator,
                        Some("value") => &mut component.value,
                        _ => continue,
                    };
                    // The stored field and substitutions must agree with the
                    // directly drawn text, including KiCad 5 overbars.
                    *field = common::unescape_text(&self.overbars(c.arg_str(1).unwrap_or("")));
                }
                // The library's own text. A `Description` field that is filled in goes first.
                "descr" => {
                    if let Some(text) = c.arg_str(0).filter(|t| !t.is_empty()) {
                        component
                            .properties
                            .entry("description".to_owned())
                            .or_insert_with(|| text.to_owned());
                    }
                }
                "tags" => {
                    if let Some(text) = c.arg_str(0).filter(|t| !t.is_empty()) {
                        component
                            .properties
                            .insert("tags".to_owned(), text.to_owned());
                    }
                }
                "attr" => {
                    component.board_only |= c.has_atom("board_only");
                    // KiCad 5's `virtual` excluded the part from the BOM and position files.
                    component.exclude_from_bom |=
                        c.has_atom("exclude_from_bom") || c.has_atom("virtual");
                    component.exclude_from_position |=
                        c.has_atom("exclude_from_pos_files") || c.has_atom("virtual");
                    component.do_not_populate |= c.has_atom("dnp");
                }
                // The file's offset and rotation are stored as written, for both sides: the
                // model frame of a bottom part is the footprint frame flipped about X.
                "model" => match read_model(c) {
                    Some(model) => component.models.push(model),
                    // A generated body with no file, `(model (type extruded) …)`: its overall
                    // height is the component's height.
                    None => match common::length(c, "overall_height").filter(|&h| h > 0) {
                        Some(h) => {
                            component.height.get_or_insert(h);
                            self.note(UNSUPPORTED, "extruded 3D body (read as a height only)", c);
                        }
                        None => self.note(SKIPPED, "3D model without a file (extruded body)", c),
                    },
                },
                _ => {}
            }
        }
        // KiCad 11 `(height h)`: the component's height, ahead of an extruded body's.
        if let Some(h) = common::length(n, "height").filter(|&h| h > 0) {
            component.height = Some(h);
        }
        component.exclude_from_bom |= n.flag("exclude_from_bom");
        component.exclude_from_position |= n.flag("exclude_from_pos_files");
        component.do_not_populate |= n.flag("dnp");
        self.ids.components.push(item_id(n));
        self.board.components.push(component);
        let id = self.board.components.len() - 1;
        self.footprint = Some(id);
        // A footprint with its own `(stackup …)` keeps its pads' layers as listed.
        let custom_stackup = n.child("stackup").is_some();

        for c in n.lists() {
            if c.is("pad") {
                self.pad.push_str(c.arg_str(0).unwrap_or(""));
            }
            self.check(c);
            match c.head().unwrap_or("") {
                "property" => {
                    if c.child("at").is_some() && c.child("layer").is_some() {
                        let role = match c.arg_str(0) {
                            Some("Reference") => TextRole::Designator,
                            Some("Value") => TextRole::Value,
                            _ => TextRole::Plain,
                        };
                        self.read_text(c, Some(id), place, role, c.arg_str(1));
                    }
                }
                "fp_text" => {
                    let role = match c.arg_str(0) {
                        Some("reference") => TextRole::Designator,
                        Some("value") => TextRole::Value,
                        _ => TextRole::Plain,
                    };
                    self.read_text(c, Some(id), place, role, c.arg_str(1));
                }
                "fp_text_box" => {
                    self.read_text_box(c, Some(id), place, None);
                }
                "fp_line" | "fp_arc" | "fp_circle" | "fp_rect" | "fp_poly" | "fp_curve"
                | "fp_ellipse" | "fp_ellipse_arc" => {
                    self.read_graphic(c, Some(id), place);
                }
                "pad" => self.read_pad(
                    c,
                    id,
                    place,
                    margins.overridden(c, self.version),
                    custom_stackup,
                ),
                "zone" => self.read_zone(c, Some(id), Some(place)),
                "dimension" => self.read_dimension(c, Some(id)),
                "table" => self.read_table(c, Some(id), place),
                other if FOOTPRINT_SETTINGS.contains(&other) => {}
                other => self.note(SKIPPED, other, c),
            }
            self.pad.clear();
        }
        self.footprint = None;
        self.board.components[id].net_ties = net_ties(n);
        ratsnest::read_jumpers(&mut self.board, n, id);
    }

    fn read_pad(
        &mut self,
        n: &Node,
        component: ComponentId,
        place: Placement,
        margins: PadMargins,
        custom_stackup: bool,
    ) {
        let number = n.arg_str(0).unwrap_or("").to_owned();
        let kind = n.arg_str(1).and_then(pad_kind).unwrap_or(PadKind::Smd);
        let (local, rotation) = common::at(n);
        let rotation = normalize_degrees(rotation);
        // A footprint scale acts on the pad's sizes in the pad's own frame.
        let (lsx, lsy) = place.local_scale(rotation - place.rotation);
        let mean = place.linear();
        let scale_point = |p: Point| {
            Point::new(
                common::scale_length(p.x, lsx),
                common::scale_length(p.y, lsy),
            )
        };
        // KiCad's `at` is the hole; `(drill … (offset x y))` moves the copper away from it, in
        // the pad's rotated frame, also on pads without a hole. The model's position is the
        // copper centre and the drill offset leads back to the hole.
        let shape_offset = scale_point(
            n.child("drill")
                .and_then(|d| d.child("offset"))
                .map(|o| common::xy_at(o, 0))
                .unwrap_or_default(),
        );
        let position = place.apply(local) + shape_offset.rotated(Point::ZERO, rotation);
        let size = n
            .child("size")
            .map(|s| {
                Size::new(
                    common::board_mm(s.arg_f64(0).unwrap_or(0.0)),
                    common::board_mm(s.arg_f64(1).unwrap_or(0.0)),
                )
            })
            .unwrap_or_default();
        let lib_size = size;
        let shape = self.pad_shape(n, n.arg_str(2).unwrap_or("circle"), size);
        let (shape, size) = scale_pad(shape, size, (lsx, lsy), mean);

        let mut copper_layers = Vec::new();
        let mut mask = [false; 2];
        let mut paste = [false; 2];
        if let Some(ls) = n.child("layers") {
            for name in (0..).map_while(|i| ls.arg_str(i)) {
                let expanded = self.layers.expand(name);
                // A two-layer board has no inner layers for `*In.Cu`.
                if expanded.is_empty() && name != "*In.Cu" {
                    self.note(UNKNOWN_LAYER, &format!("unknown pad layer `{name}`"), n);
                }
                for l in expanded {
                    match l {
                        Layer::Copper(_) if !copper_layers.contains(&l) => copper_layers.push(l),
                        Layer::SolderMask(s) => mask[s as usize] = true,
                        Layer::SolderPaste(s) => paste[s as usize] = true,
                        _ => {}
                    }
                }
            }
        }
        // Since KiCad 9, a plated through-hole pad placed on a board has a land on every
        // copper layer, whatever it lists, unless its
        // footprint has a custom stack-up. Footprint libraries keep the listed layers.
        if kind == PadKind::ThroughHole && self.vars.is_some() && !custom_stackup {
            for l in self.board.copper_layers() {
                if !copper_layers.contains(&l) {
                    copper_layers.push(l);
                }
            }
        }
        let copper = if copper_layers.is_empty() && n.child("layers").is_some() {
            // Stencil and mask apertures carry an explicit non-copper layer list.
            None
        } else if kind == PadKind::ThroughHole
            || kind == PadKind::NonPlated
            || copper_layers.len() > 1
        {
            Some(LayerSpan::THROUGH)
        } else {
            let l = copper_layers.first().copied().unwrap_or(Layer::TOP_COPPER);
            Some(LayerSpan { from: l, to: l })
        };
        let drill = drill_dimensions(n, kind).map(|(_, width, height)| {
            let (w, h) = if let Some(height) = height {
                (
                    common::scale_length(width, lsx),
                    common::scale_length(height, lsy),
                )
            } else {
                let diameter = common::scale_length(width, mean);
                (diameter, diameter)
            };
            Drill {
                diameter: w.min(h),
                slot_length: (w != h).then_some(w.max(h)),
                slot_rotation: if h > w { 90.0 } else { 0.0 },
                offset: -shape_offset,
                plated: kind != PadKind::NonPlated,
            }
        });
        let drill = drill.filter(|d| d.diameter > 0);
        let mut layer_overrides = Vec::new();
        if let (Some(stack), Some(span)) = (n.child("padstack"), copper) {
            for l in stack.children("layer") {
                let targets = self.stack_layers(l, span);
                if targets.is_empty() {
                    continue;
                }
                let size = l.child("size").map_or(lib_size, |s| {
                    Size::new(
                        common::board_mm(s.arg_f64(0).unwrap_or(0.0)),
                        common::board_mm(s.arg_f64(1).unwrap_or(0.0)),
                    )
                });
                let shape_name = l.value("shape").unwrap_or("circle");
                let shape = self.pad_shape(l, shape_name, size);
                let (mut shape, size) = scale_pad(shape, size, (lsx, lsy), mean);
                // Every further layer has a copy.
                if let PadShape::Custom { polygons } = &mut shape
                    && !self
                        .budget
                        .take_shapes(polygons.len().saturating_mul(targets.len() - 1))
                {
                    polygons.truncate(1);
                    self.note(
                        UNSUPPORTED,
                        "custom pad of inner layers read as its anchor (too many shapes)",
                        l,
                    );
                }
                // Layer offsets are measured from the hole like the primary one.
                let offset =
                    scale_point(common::point(l, "offset").unwrap_or_default()) - shape_offset;
                let copper = PadCopper {
                    shape,
                    size,
                    offset,
                };
                // As for vias, a later entry replaces an earlier one on the same layer.
                // The model reads the first entry and expects one override per layer.
                layer_overrides.retain(|(layer, _)| !targets.contains(layer));
                layer_overrides.extend(targets.into_iter().map(|layer| (layer, copper.clone())));
            }
        }
        // A through-hole or multi-layer pad can omit layers within its span. Unlisted
        // layers keep only the hole, or no geometry at all for a connector without a hole.
        if copper == Some(LayerSpan::THROUGH) && !copper_layers.is_empty() {
            let unlisted: Vec<Layer> = self
                .board
                .copper_layers()
                .into_iter()
                .filter(|l| !copper_layers.contains(l))
                .collect();
            if !unlisted.is_empty() {
                let land = bare_land(drill.as_ref());
                layer_overrides.retain(|(l, _)| !unlisted.contains(l));
                layer_overrides.extend(unlisted.into_iter().map(|l| (l, land.clone())));
            }
        }
        let (mask_margin, paste_margin, paste_margin_ratio) = if copper.is_none() {
            // Mask and stencil apertures without copper are exactly their own size.
            (Some(0), Some(0), None)
        } else {
            // The stored mask expansion is shared by both faces. A small land on
            // one side must not limit how far the larger opening can shrink.
            let narrowest = |s: Size| s.width.min(s.height);
            let limiting = layer_overrides
                .iter()
                .filter(|(layer, _)| layer.side().is_some_and(|side| mask[side as usize]))
                .map(|(_, land)| narrowest(land.size))
                .fold(narrowest(size), Coord::max);
            let floor = limiting.saturating_neg() / 2;
            (
                margins.mask.map(|m| m.max(floor)),
                margins.paste,
                margins.paste_ratio,
            )
        };
        let net = self.net(n);
        // `(die_length <mm>)` and `(die_delay <ps>)`: KiCad writes the delay in picoseconds
        // (files up to 20250926 read it as a length, which gives the same number of ps).
        let die_length = common::length(n, "die_length").filter(|&v| v != 0);
        let die_delay = n.number("die_delay").filter(|v| v.is_finite() && *v != 0.0);
        let die = (die_length.is_some() || die_delay.is_some()).then(|| PinLength {
            length: die_length.unwrap_or(0),
            delay_ps: die_delay,
            source: ValueSource::File,
            note: String::new(),
        });
        if kind == PadKind::ThroughHole {
            self.queue_unused_layers(n, LandOf::Pad(self.board.pads.len()));
        }
        // A pad's mask opening comes from its layer set alone: KiCad stores a pad's
        // `tenting` in the padstack but uses it for vias only.
        let mut pad = Pad {
            id: uuid(n).map(str::to_owned),
            component: Some(component),
            function: n
                .value("pinfunction")
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            number,
            kind,
            position,
            rotation,
            shape,
            size,
            layer_overrides,
            copper,
            mask,
            paste,
            mask_margin,
            paste_margin,
            paste_margin_ratio,
            drill,
            net,
            die,
        };
        // Paste closes independently on each face. Use the same land geometry
        // and per-axis rounding as the drawing and 3D consumers.
        if copper.is_some() && (paste_margin.is_some() || paste_margin_ratio.is_some()) {
            for side in [Side::Top, Side::Bottom] {
                if !pad.has_paste(side) {
                    continue;
                }
                let land = pad.surface_geometry(side);
                let (x, y) = pad.paste_margins(&land);
                if !matches!(land.shape, PadShape::Custom { .. })
                    && (land.size.width + 2 * x <= 0 || land.size.height + 2 * y <= 0)
                {
                    pad.paste[side as usize] = false;
                }
            }
        }
        if copper.is_some()
            && let Some(function) = land_function(n, kind)
        {
            let mut land = LandRecord::new(Owner::Pad(self.board.pads.len()));
            land.function = Some(function);
            self.board.fabrication.lands.push(land);
        }
        self.board.pads.push(pad);
    }

    fn pad_shape(&mut self, n: &Node, name: &str, size: Size) -> PadShape {
        match name {
            "circle" => PadShape::Circle,
            "rect" => {
                if is_chamfered(n) {
                    chamfered(n, size, rratio(n, 0.0))
                } else {
                    PadShape::Rect
                }
            }
            "oval" => PadShape::Oval,
            "roundrect" => {
                let ratio = rratio(n, 0.25);
                if is_chamfered(n) {
                    return chamfered(n, size, ratio);
                }
                PadShape::RoundRect {
                    corner_radius: (ratio * size.width.min(size.height) as f64).round() as Coord,
                }
            }
            "trapezoid" => {
                let d = n.child("rect_delta");
                PadShape::Trapezoid {
                    delta: Size::new(
                        common::board_mm(d.and_then(|d| d.arg_f64(0)).unwrap_or(0.0)),
                        common::board_mm(d.and_then(|d| d.arg_f64(1)).unwrap_or(0.0)),
                    ),
                }
            }
            "custom" => {
                let mut polygons = Vec::new();
                let anchor = n
                    .child("options")
                    .and_then(|o| o.value("anchor"))
                    .unwrap_or("circle");
                let (hw, hh) = (size.width / 2, size.height / 2);
                polygons.push(Polygon::simple(if anchor == "rect" {
                    Contour::rect(Point::new(-hw, -hh), Point::new(hw, hh))
                } else {
                    Contour::circle(Point::ZERO, hw)
                }));
                if let Some(prims) = n.child("primitives") {
                    for p in prims.lists() {
                        match p.head() {
                            // Number-box and spoke proxies carry no copper.
                            Some("gr_bbox" | "gr_vector") => {}
                            _ => match primitive_polygons(p, &mut self.budget) {
                                Some((more, whole)) => {
                                    polygons.extend(more);
                                    if !whole {
                                        self.note(UNSUPPORTED, STROKE_LEFT_OUT, p);
                                    }
                                }
                                None => self.note(SKIPPED, "pad primitive", p),
                            },
                        }
                    }
                }
                PadShape::Custom { polygons }
            }
            other => {
                self.note(
                    UNKNOWN_PAD_SHAPE,
                    &format!("pad shape `{other}` (drawn as a circle)"),
                    n,
                );
                PadShape::Circle
            }
        }
    }

    /// Queues a via or pad for unconnected-layer removal when its node asks for it. The tokens
    /// apply in file order, as KiCad's parser sets one mode after the other.
    fn queue_unused_layers(&mut self, n: &Node, item: LandOf) {
        let mut mode = None;
        for c in n.lists() {
            let on = c.arg_str(0).is_none_or(|v| !matches!(v, "no" | "false"));
            match c.head() {
                Some("remove_unused_layers") if on => mode = Some(Unconnected::RemoveAll),
                Some("keep_end_layers") if on => mode = Some(Unconnected::KeepEnds),
                Some("start_end_only") if on => mode = Some(Unconnected::StartEndOnly),
                _ => {}
            }
        }
        if let Some(mode) = mode {
            let flashed = n.child("zone_layer_connections").map(|z| {
                (0..)
                    .map_while(|i| z.arg_str(i))
                    .flat_map(|name| self.layers.expand(name))
                    .collect()
            });
            self.unused_layers.push(UnusedLayers {
                item,
                mode,
                flashed,
            });
        }
    }

    /// Removes the lands of vias and through-hole pads on copper layers where nothing
    /// connects, as KiCad does for `remove_unused_layers`. KiCad's connectivity sees such an
    /// item as its bare hole on those layers, so a land stays where a track or arc of its net
    /// reaches the hole, or a via or pad of its net touches the hole there (see
    /// [`Connections::land_connects`]). So does a zone connection the file names (or, when
    /// the file names none, a zone of the item's net on that layer around its hole).
    /// `keep_end_layers` keeps the end layers (the outer layers for a pad), `start_end_only`
    /// keeps only those. A removed via land is stored as the drill diameter, a removed pad
    /// land as copper the size of its hole: no annular ring.
    fn remove_unused_layers(&mut self) {
        if self.unused_layers.is_empty() {
            return;
        }
        let copper = self.board.copper_layers();
        // Index only nets that will be queried. Flattening unrelated custom pads and
        // plane outlines can dominate the cost of a single unused-land request.
        let nets: HashSet<_> = self
            .unused_layers
            .iter()
            .filter(|e| e.mode != Unconnected::StartEndOnly)
            .map(|e| match e.item {
                LandOf::Via(i) => self.board.vias[i].net,
                LandOf::Pad(i) => self.board.pads[i].net,
            })
            .collect();
        let modes: HashMap<LandOf, Unconnected> = self
            .unused_layers
            .iter()
            .map(|e| (e.item, e.mode))
            .collect();
        let index = if nets.is_empty() {
            Connections::default()
        } else {
            Connections::new(&self.board, &nets, &modes)
        };
        // Decide every item against the board as read, then remove.
        let mut removals = Vec::new();
        for entry in std::mem::take(&mut self.unused_layers) {
            let (span, hole, net) = match entry.item {
                LandOf::Via(i) => {
                    let via = &self.board.vias[i];
                    (via.span, via.position, via.net)
                }
                LandOf::Pad(i) => {
                    let pad = &self.board.pads[i];
                    let Some(span) = pad.copper else { continue };
                    let Some(drill) = pad.drill.as_ref().filter(|d| d.plated) else {
                        continue;
                    };
                    (span, drill.center(pad.position, pad.rotation), pad.net)
                }
            };
            let mut removed = Vec::new();
            for &layer in &copper {
                if !span.contains(layer) {
                    continue;
                }
                let end = layer == span.from || layer == span.to;
                let keep = match entry.mode {
                    Unconnected::StartEndOnly => end,
                    Unconnected::KeepEnds if end => true,
                    _ => {
                        index.land_connects(&self.board, entry.item, layer)
                            || match &entry.flashed {
                                Some(layers) => layers.contains(&layer),
                                None => index.in_own_zone(hole, net, layer),
                            }
                    }
                };
                if !keep {
                    removed.push(layer);
                }
            }
            removals.push((entry.item, removed));
        }
        for (item, removed) in removals {
            match item {
                LandOf::Via(i) => {
                    let via = &mut self.board.vias[i];
                    for layer in removed {
                        via.layer_diameters.retain(|(l, _)| *l != layer);
                        via.layer_diameters.push((layer, via.drill));
                    }
                }
                LandOf::Pad(i) => {
                    let pad = &mut self.board.pads[i];
                    let Some(drill) = &pad.drill else {
                        continue;
                    };
                    let land = hole_land(drill);
                    for layer in removed {
                        pad.layer_overrides.retain(|(l, _)| *l != layer);
                        pad.layer_overrides.push((layer, land.clone()));
                    }
                }
            }
        }
    }

    /// `text` is that of `file`, which was read.
    fn finish(mut self, file: &str, text: &str) -> Board {
        self.remove_unused_layers();
        let (o, flat) = ecad_model::outline::assemble_counted(
            &self.edge_shapes,
            ecad_model::outline::DEFAULT_TOLERANCE,
        );
        if flat > 0 {
            let what = "Edge.Cuts shape without an area (not in the outline)";
            self.note_n(UNSUPPORTED, what, flat, None);
        }
        let (mut outlines, mut cutouts) = (o.outlines, o.cutouts);
        if o.open_segments > 0 {
            self.diagnostics.push(Diagnostic::warning(
                "kicad.pcb.open-outline",
                format!(
                    "{} Edge.Cuts drawing(s) in {} open chain(s) do not form a closed outline",
                    o.open_segments, o.open_chains
                ),
            ));
            close_with_box(&self.edge_shapes, &mut outlines, &mut cutouts);
        }
        self.board.outlines = outlines;
        self.board.cutouts = cutouts;
        let mut notes = std::mem::take(&mut self.notes);
        notes.locate(text);
        notes.report(SKIPPED, file, self.diagnostics);
        self.board
    }
}

/// The outlines and cut-outs that drawings on the edge layer give, and whether some do not close.
pub(crate) fn closed_edges(shapes: &[Shape]) -> (Vec<Contour>, bool) {
    let tolerance = ecad_model::outline::DEFAULT_TOLERANCE;
    let found = ecad_model::outline::assemble(shapes, tolerance);
    let contours = found.outlines.into_iter().chain(found.cutouts);
    (contours.collect(), found.open_segments > 0)
}

/// The board of edge drawings that do not close: their bounding box, as KiCad falls back to. Closed
/// shapes inside it (mounting holes) are its cut-outs; those beside it stay boards of their own.
/// Nothing changes when a closed outline is around the open drawings: they are stray lines.
fn close_with_box(shapes: &[Shape], outlines: &mut Vec<Contour>, cutouts: &mut Vec<Contour>) {
    use ecad_model::geometry::{BBox, PathSegment};
    // Cells of twice the joining tolerance around the corners of the closed contours. A drawing
    // with both ends there is part of one, or crosses it.
    let side = 2 * ecad_model::outline::DEFAULT_TOLERANCE;
    let corner = |p: Point| (p.x.div_euclid(side), p.y.div_euclid(side));
    let mut corners: HashSet<(i64, i64)> = HashSet::new();
    for contour in outlines.iter().chain(cutouts.iter()) {
        let ends = contour.segments.iter().map(PathSegment::end);
        corners.extend(ends.chain([contour.start]).map(corner));
    }
    let joined = |p: Point| {
        let (x, y) = corner(p);
        (x - 1..=x + 1).any(|x| (y - 1..=y + 1).any(|y| corners.contains(&(x, y))))
    };
    let mut open = BBox::default();
    for shape in shapes {
        let ends = match shape {
            Shape::Line { start, end } => (*start, *end),
            Shape::Arc {
                center,
                radius,
                start_angle,
                sweep,
            } if sweep.abs() < 359.999 => {
                let at = |degrees: f64| {
                    Point::new(center.x.saturating_add(*radius), center.y).rotated(*center, degrees)
                };
                (at(*start_angle), at(start_angle + sweep))
            }
            Shape::Polyline { points } => match (points.first(), points.last()) {
                (Some(&a), Some(&b)) => (a, b),
                _ => continue,
            },
            Shape::Bezier { points } => (points[0], points[3]),
            _ => continue,
        };
        if !(joined(ends.0) && joined(ends.1)) {
            open.union(&shape.bbox());
        }
    }
    let area = |b: &BBox| b.width() as f64 * b.height() as f64;
    let holds = |outer: &BBox, inner: &BBox| {
        let c = inner.center();
        area(outer) >= area(inner)
            && (outer.min.x..=outer.max.x).contains(&c.x)
            && (outer.min.y..=outer.max.y).contains(&c.y)
    };
    if open.is_empty() || outlines.iter().any(|c| holds(&c.bbox(), &open)) {
        return;
    }
    // A single straight line beside a closed board is no board.
    if area(&open) == 0.0 && !outlines.is_empty() {
        return;
    }
    // Inside the box every closed shape is one level deeper than it was found.
    let inside = |c: &Contour| holds(&open, &c.bbox());
    let (holes, mut boards): (Vec<_>, Vec<_>) = outlines.drain(..).partition(inside);
    let (islands, mut kept): (Vec<_>, Vec<_>) = cutouts.drain(..).partition(inside);
    outlines.push(Contour::rect(open.min, open.max));
    outlines.append(&mut boards);
    outlines.extend(islands);
    cutouts.extend(holes);
    cutouts.append(&mut kept);
}

/// How the file says that a copper zone is filled. A figure that it leaves out or that is negative stays `None`, and
/// there are no settings when it says nothing.
fn zone_settings(n: &Node) -> Option<ZoneSettings> {
    let size = |node: &Node, name: &str| common::length(node, name).filter(|v| *v >= 0);
    let connect = n.child("connect_pads");
    let fill = n.child("fill");
    let relief = fill.and_then(|fill| {
        Some(Thermal {
            gap: size(fill, "thermal_gap")?,
            spoke: size(fill, "thermal_bridge_width")?,
        })
    });
    let pads = connect.and_then(|connect| match connect.arg_str(0) {
        Some("yes") => Some(PadJoin::Solid),
        Some("no") => Some(PadJoin::Apart),
        Some("thru_hole_only") => relief.map(PadJoin::ThermalHoles),
        // KiCad writes no word for reliefs at all pads.
        None => relief.map(PadJoin::Thermal),
        Some(_) => None,
    });
    let islands = fill.and_then(|fill| match fill.value("island_removal_mode") {
        // KiCad leaves out the mode in which it removes all of them.
        None | Some("0") => Some(Islands::Remove),
        Some("1") => Some(Islands::Keep),
        Some("2") => {
            let area = fill.number("island_area_min").filter(|v| *v >= 0.0)?;
            Some(Islands::RemoveBelow {
                area: (area * NM2_PER_MM2).round() as i64,
            })
        }
        Some(_) => None,
    });
    let settings = ZoneSettings {
        clearance: connect.and_then(|connect| size(connect, "clearance")),
        min_width: size(n, "min_thickness"),
        pads,
        islands,
    };
    (settings != ZoneSettings::default()).then_some(settings)
}

/// The rule-area restrictions of a zone: `(keepout …)` says per item kind whether it is
/// `not_allowed`; kinds it leaves out keep KiCad's defaults (tracks and vias restricted, pads,
/// pours and footprints allowed). A `(placement …)` area without `keepout` restricts nothing.
/// `None` for a copper zone.
fn zone_keepout(n: &Node) -> Option<KeepOut> {
    let Some(k) = n.child("keepout") else {
        return n.child("placement").map(|_| KeepOut::NONE);
    };
    let rule = |name: &str, default: bool| {
        k.child(name)
            .and_then(|c| c.arg_str(0))
            .map_or(default, |v| v == "not_allowed")
    };
    Some(KeepOut {
        tracks: rule("tracks", true),
        vias: rule("vias", true),
        pads: rule("pads", false),
        pours: rule("copperpour", false),
        footprints: rule("footprints", false),
    })
}

/// KiCad's text size defaults: `(effects …)` without a font size means the legacy 60 mil
/// (files before KiCad 5 left that size out); no `effects` at all keeps the 50 mil default.
fn legacy_text_size(n: &Node, text: &mut ecad_model::geometry::Text) {
    if let Some(effects) = n.child("effects")
        && effects
            .child("font")
            .and_then(|f| f.child("size"))
            .is_none()
    {
        text.style.height = LEGACY_TEXT_SIZE;
        text.style.width = LEGACY_TEXT_SIZE;
    }
}

/// Scales the size of footprint text with its footprint: width by the footprint's X scale,
/// height by its Y scale, thickness by their mean (KiCad's footprint transform).
fn scale_text(text: &mut ecad_model::geometry::Text, place: Placement) {
    if place.is_scaled() {
        let [sx, sy] = place.scale;
        text.style.width = common::scale_length(text.style.width, sx);
        text.style.height = common::scale_length(text.style.height, sy);
        text.style.thickness = common::scale_length(text.style.thickness, place.linear());
    }
}

/// Scales a pad shape of `size` in the pad's own frame by `(sx, sy)` (a round pad by the
/// mean, so that it stays round), as KiCad rescales pads with their footprint.
fn scale_pad(shape: PadShape, size: Size, (sx, sy): (f64, f64), mean: f64) -> (PadShape, Size) {
    if (sx - 1.0).abs() <= 1e-12 && (sy - 1.0).abs() <= 1e-12 {
        return (shape, size);
    }
    let (sx, sy) = if shape == PadShape::Circle {
        (mean, mean)
    } else {
        (sx, sy)
    };
    let new = Size::new(
        common::scale_length(size.width, sx),
        common::scale_length(size.height, sy),
    );
    // Radii and chamfers are a ratio of the smaller side.
    let min_factor = |v: Coord| {
        let old = size.width.min(size.height);
        if old > 0 {
            common::scale_length(v, new.width.min(new.height) as f64 / old as f64)
        } else {
            v
        }
    };
    let shape = match shape {
        PadShape::RoundRect { corner_radius } => PadShape::RoundRect {
            corner_radius: min_factor(corner_radius),
        },
        PadShape::Chamfered {
            chamfer,
            corners,
            corner_radius,
        } => PadShape::Chamfered {
            chamfer: min_factor(chamfer),
            corners,
            corner_radius: min_factor(corner_radius),
        },
        PadShape::Trapezoid { delta } => PadShape::Trapezoid {
            delta: Size::new(
                common::scale_length(delta.width, sx),
                common::scale_length(delta.height, sy),
            ),
        },
        PadShape::Custom { polygons } => {
            let tolerance = ecad_model::outline::DEFAULT_TOLERANCE as f64;
            PadShape::Custom {
                polygons: polygons
                    .into_iter()
                    .map(|p| Polygon {
                        outline: p.outline.scaled(sx, sy, tolerance),
                        holes: p
                            .holes
                            .iter()
                            .map(|h| h.scaled(sx, sy, tolerance))
                            .collect(),
                    })
                    .collect(),
            }
        }
        other => other,
    };
    (shape, new)
}

/// Grid cell size for [`Connections`], 2 mm.
const CELL: Coord = 2_000_000;

fn cell(p: Point) -> (i64, i64) {
    (p.x.div_euclid(CELL), p.y.div_euclid(CELL))
}

/// Most grid cells one pad or query may cover; larger ones are scanned linearly instead, so
/// that the work stays bounded whatever sizes the file gives.
const MAX_CELLS: i64 = 64 * 64;

/// Diagonal traces can span many mostly empty cells. Limit their index footprint.
const MAX_TRACE_CELLS: i64 = 256;

/// The cells from `lo` to `hi` inclusive, or `None` when they exceed the limit.
fn cells(lo: (i64, i64), hi: (i64, i64), limit: i64) -> Option<impl Iterator<Item = (i64, i64)>> {
    let count = (hi.0 - lo.0 + 1).saturating_mul(hi.1 - lo.1 + 1);
    (count <= limit).then(|| (lo.0..=hi.0).flat_map(move |x| (lo.1..=hi.1).map(move |y| (x, y))))
}

/// A vertex ring with its bounding box, for repeated point tests.
struct Ring {
    bbox: ecad_model::geometry::BBox,
    points: Vec<Point>,
}

impl Ring {
    fn new(contour: &Contour) -> Self {
        let points = contour.flatten(1000.0);
        let mut bbox = ecad_model::geometry::BBox::default();
        for &p in &points {
            bbox.include(p);
        }
        Self { bbox, points }
    }

    fn contains(&self, p: Point) -> bool {
        p.x >= self.bbox.min.x
            && p.x <= self.bbox.max.x
            && p.y >= self.bbox.min.y
            && p.y <= self.bbox.max.y
            && point_in_ring(&self.points, p)
    }
}

/// Copper within a pad primitive or zone, excluding its voids.
struct Region {
    outline: Ring,
    holes: Vec<Ring>,
}

impl Region {
    fn new(outline: &Contour, holes: &[Contour]) -> Self {
        Self {
            outline: Ring::new(outline),
            holes: holes.iter().map(Ring::new).collect(),
        }
    }

    fn contains(&self, p: Point) -> bool {
        self.outline.contains(p) && !self.holes.iter().any(|h| h.contains(p))
    }
}

type SignalLayer = (Layer, Option<NetId>);

/// Exact centreline shared by an arc's indexed chords.
struct TraceArc {
    center: Point,
    radius: Coord,
    start_angle: f64,
    sweep: f64,
    padding: f64,
}

impl TraceArc {
    fn near(&self, p: Point, reach: f64) -> bool {
        let radius = self.radius as f64;
        if (p.distance(self.center) - radius).abs() > reach {
            return false;
        }
        let delta = (p.angle_from(self.center) - self.start_angle) * self.sweep.signum();
        if normalize_degrees(delta) <= self.sweep.abs() {
            return true;
        }
        // Beyond the angular span the nearest point is one of the round caps.
        // Allow for trigonometric roundoff at tangency (e.g. sin(360°)).
        let tolerance = 16.0 * f64::EPSILON * radius.max(reach);
        let d = p - self.center;
        [self.start_angle, self.start_angle + self.sweep]
            .into_iter()
            .any(|angle| {
                let (sin, cos) = angle.to_radians().sin_cos();
                (d.x as f64 - radius * cos).hypot(d.y as f64 - radius * sin) <= reach + tolerance
            })
    }
}

/// One indexed segment of a routed track, including its round end caps.
struct Trace {
    start: Point,
    end: Point,
    radius: f64,
    arc: Option<Rc<TraceArc>>,
}

/// Test distance to the finite segment, including a zero-length segment.
fn near_segment(p: Point, a: Point, b: Point, reach: f64) -> bool {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let (x, y) = ((p.x - a.x) as f64, (p.y - a.y) as f64);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        ((x * dx + y * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (x - t * dx).powi(2) + (y - t * dy).powi(2) <= reach * reach
}

// Widen before the cross product. Even normal board coordinates can
// differ by more than 2^31 nanometres.
fn cross(a: Point, b: Point, p: Point) -> i128 {
    i128::from(b.x - a.x) * i128::from(p.y - a.y) - i128::from(b.y - a.y) * i128::from(p.x - a.x)
}

impl Trace {
    fn bounds(&self) -> (Point, Point) {
        let (a, b) = (self.start, self.end);
        let r = (self.radius + self.arc.as_ref().map_or(0.0, |arc| arc.padding)).ceil() as Coord;
        (
            Point::new(a.x.min(b.x) - r, a.y.min(b.y) - r),
            Point::new(a.x.max(b.x) + r, a.y.max(b.y) + r),
        )
    }

    fn touches(&self, region: &Region) -> bool {
        let (a, b, r) = (self.start, self.end, self.radius);
        if region.contains(a) || region.contains(b) {
            return true;
        }
        // A trace may enter the copper through either the outline or a void.
        std::iter::once(&region.outline)
            .chain(&region.holes)
            .any(|ring| {
                let pts = &ring.points;
                pts.iter()
                    .enumerate()
                    .any(|(i, &c)| segments_near(a, b, c, pts[(i + 1) % pts.len()], r))
            })
    }

    /// Whether the stroke reaches `hole`. An arc is tested exactly against a round hole and
    /// through its chords against a slot (they lie within a micrometre of the arc).
    fn reaches(&self, hole: &Hole) -> bool {
        let reach = self.radius + hole.radius;
        match &self.arc {
            Some(arc) if hole.a == hole.b => arc.near(hole.a, reach),
            Some(arc) => {
                arc.near(hole.a, reach)
                    || arc.near(hole.b, reach)
                    || segments_near(self.start, self.end, hole.a, hole.b, reach)
            }
            None => segments_near(self.start, self.end, hole.a, hole.b, reach),
        }
    }
}

/// Whether segments `a`–`b` and `c`–`d` cross or come within `reach` of each other. For
/// non-crossing segments the closest pair includes an endpoint.
fn segments_near(a: Point, b: Point, c: Point, d: Point, reach: f64) -> bool {
    let opposite = |u: i128, v: i128| (u < 0 && v > 0) || (u > 0 && v < 0);
    (opposite(cross(a, b, c), cross(a, b, d)) && opposite(cross(c, d, a), cross(c, d, b)))
        || near_segment(a, c, d, reach)
        || near_segment(b, c, d, reach)
        || near_segment(c, a, b, reach)
        || near_segment(d, a, b, reach)
}

/// Track copper on one layer of one net. Index the whole stroke so that
/// contacts between endpoints and across cell boundaries are discoverable.
#[derive(Default)]
struct Traces {
    pieces: Vec<Trace>,
    grid: HashMap<(i64, i64), Vec<usize>>,
    large: Vec<usize>,
}

impl Traces {
    fn insert(&mut self, start: Point, end: Point, width: Coord) {
        self.insert_piece(Trace {
            start,
            end,
            radius: width.max(0) as f64 / 2.0,
            arc: None,
        });
    }

    fn insert_arc(
        &mut self,
        center: Point,
        radius: Coord,
        start_angle: f64,
        sweep: f64,
        width: Coord,
    ) {
        // Keep the pad outlines' tolerance for polygon comparisons. Via
        // queries use the same grid but test against the actual circular path.
        let points = ecad_model::outline::arc_points(center, radius, start_angle, sweep, 1000.0);
        if points.len() < 2 {
            return;
        }
        // Cover the bow between chord and arc, including when the model caps
        // the step count. Allow two nanometres for rounding the start and vertices.
        let half_step = (0.5 * sweep.abs() / (points.len() - 1) as f64).min(180.0);
        let padding = radius as f64 * (1.0 - half_step.to_radians().cos()) + 2.0;
        let arc = Rc::new(TraceArc {
            center,
            radius,
            start_angle,
            sweep,
            padding,
        });
        for pair in points.windows(2) {
            self.insert_piece(Trace {
                start: pair[0],
                end: pair[1],
                radius: width.max(0) as f64 / 2.0,
                arc: Some(Rc::clone(&arc)),
            });
        }
    }

    fn insert_piece(&mut self, trace: Trace) {
        let (lo, hi) = trace.bounds();
        let index = self.pieces.len();
        self.pieces.push(trace);
        if let Some(covered) = cells(cell(lo), cell(hi), MAX_TRACE_CELLS) {
            for c in covered {
                self.grid.entry(c).or_default().push(index);
            }
        } else {
            self.large.push(index);
        }
    }

    fn any(&self, lo: Point, hi: Point, hit: impl Fn(&Trace) -> bool) -> bool {
        // Only run the geometry test once, in the first cell shared by the
        // two boxes. This also rejects near misses before scanning pad edges.
        let test = |t: &Trace, at: Option<(i64, i64)>| {
            let (a, b) = t.bounds();
            let first = Point::new(a.x.max(lo.x), a.y.max(lo.y));
            first.x <= b.x.min(hi.x)
                && first.y <= b.y.min(hi.y)
                && at.is_none_or(|c| c == cell(first))
                && hit(t)
        };
        let Some(mut covered) = cells(cell(lo), cell(hi), MAX_CELLS) else {
            return self.pieces.iter().any(|t| test(t, None));
        };
        covered.any(|c| {
            self.grid
                .get(&c)
                .is_some_and(|entries| entries.iter().any(|&i| test(&self.pieces[i], Some(c))))
        }) || self.large.iter().any(|&i| test(&self.pieces[i], None))
    }
}

/// Most grid entries all lands of an index may use together. One land is already limited to
/// [`MAX_CELLS`]; this keeps the whole index linear in the file size whatever sizes it gives.
/// Lands past the budget are scanned linearly instead.
const MAX_INDEX_CELLS: i64 = 1 << 20;

/// Whether a via or pad with unconnected-layer `mode` flashes its land on `layer` only when
/// something connects there, as KiCad does. Connectivity sees only the
/// hole of such an item on such a layer.
fn conditional(mode: Option<Unconnected>, span: LayerSpan, layer: Layer) -> bool {
    match mode {
        None => false,
        Some(Unconnected::RemoveAll) => true,
        Some(_) => layer != span.from && layer != span.to,
    }
}

/// A plated hole as KiCad's connectivity sees it on a layer where the land is conditional:
/// a round hole (both ends equal) or a slot, as the centre segment from `a` to `b` widened by
/// `radius`.
#[derive(Clone, Copy)]
struct Hole {
    a: Point,
    b: Point,
    radius: f64,
}

impl Hole {
    fn of_via(via: &Via) -> Self {
        Self {
            a: via.position,
            b: via.position,
            radius: via.drill.max(0) as f64 / 2.0,
        }
    }

    /// The plated hole of `pad`, or `None` when it has none.
    fn of_pad(pad: &Pad) -> Option<Self> {
        let drill = pad.drill.as_ref().filter(|d| d.plated)?;
        let center = drill.center(pad.position, pad.rotation);
        let (a, b) = match drill.slot_length.filter(|&l| l > drill.diameter) {
            Some(len) => {
                let half = len.saturating_sub(drill.diameter) / 2;
                let angle = pad.rotation + drill.slot_rotation;
                (
                    Point::new(center.x.saturating_sub(half), center.y).rotated(center, angle),
                    Point::new(center.x.saturating_add(half), center.y).rotated(center, angle),
                )
            }
            None => (center, center),
        };
        Some(Self {
            a,
            b,
            radius: drill.diameter.max(0) as f64 / 2.0,
        })
    }

    fn bounds(&self) -> (Point, Point) {
        let r = self.radius.ceil() as Coord;
        (
            Point::new(self.a.x.min(self.b.x) - r, self.a.y.min(self.b.y) - r),
            Point::new(self.a.x.max(self.b.x) + r, self.a.y.max(self.b.y) + r),
        )
    }

    fn as_trace(&self) -> Trace {
        Trace {
            start: self.a,
            end: self.b,
            radius: self.radius,
            arc: None,
        }
    }

    fn touches(&self, other: &Hole) -> bool {
        segments_near(self.a, self.b, other.a, other.b, self.radius + other.radius)
    }
}

/// A via or pad that may keep a conditional land: its hole, and its copper on the layers
/// where it always flashes.
struct Land {
    item: LandOf,
    footprint: Option<ComponentId>,
    net: Option<NetId>,
    span: LayerSpan,
    mode: Option<Unconnected>,
    hole: Option<Hole>,
    /// Ranges into `Connections::regions` of a pad's copper on the layers where it always
    /// flashes: `None` for the copper shared by every layer without its own entry.
    rings: Vec<(Option<Layer>, std::ops::Range<usize>)>,
    lo: Point,
    hi: Point,
}

impl Land {
    fn rings_on(&self, layer: Layer) -> std::ops::Range<usize> {
        self.rings
            .iter()
            .find(|(l, _)| *l == Some(layer))
            .or_else(|| self.rings.iter().find(|(l, _)| l.is_none()))
            .map_or(0..0, |(_, range)| range.clone())
    }
}

/// Whether pads of this mode never keep the land of another such pad.
fn removes(mode: Option<Unconnected>) -> bool {
    matches!(mode, Some(Unconnected::RemoveAll | Unconnected::KeepEnds))
}

/// Some lands of one net, sorted by what they can keep, so that a pad passes over those that never
/// keep it in one step each: any number of pads can lie on one spot.
#[derive(Default)]
struct LandList {
    /// Pads that [`removes`] is true for: they keep vias, but no such pad.
    removing: Vec<usize>,
    /// The other pads in runs of one footprint, whose pads never keep each other, and the vias.
    others: Vec<(Option<ComponentId>, Vec<usize>)>,
}

impl LandList {
    /// Adds land `n`. The lands of a footprint come one after the other.
    fn push(&mut self, land: &Land, n: usize) {
        if matches!(land.item, LandOf::Pad(_)) && removes(land.mode) {
            self.removing.push(n);
        } else if let Some((footprint, run)) = self.others.last_mut()
            && *footprint == land.footprint
        {
            run.push(n);
        } else {
            self.others.push((land.footprint, vec![n]));
        }
    }

    /// Whether `test` holds for a land that can keep `this`.
    fn any(&self, this: &Land, test: impl Fn(usize) -> bool) -> bool {
        let pad = matches!(this.item, LandOf::Pad(_));
        let own =
            |footprint: &Option<_>| pad && footprint.is_some() && *footprint == this.footprint;
        let mut others = self.others.iter().filter(|(footprint, _)| !own(footprint));
        others.any(|(_, run)| run.iter().any(|&n| test(n)))
            || (!(pad && removes(this.mode)) && self.removing.iter().any(|&n| test(n)))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.removing.len() + self.others.iter().map(|(_, run)| run.len()).sum::<usize>()
    }
}

/// A grid cell of one net's lands.
type NetCell = (Option<NetId>, (i64, i64));

/// What can keep a conditional land, as KiCad's connectivity decides it: tracks and arcs by
/// layer and net, vias and pads by net and grid cell (each indexed once for all its layers),
/// and copper zones by net.
#[derive(Default)]
struct Connections {
    traces: HashMap<SignalLayer, Traces>,
    lands: Vec<Land>,
    by_item: HashMap<LandOf, usize>,
    grid: HashMap<NetCell, LandList>,
    /// Lands too large for the grid, or past [`MAX_INDEX_CELLS`], by net; every query of that
    /// net scans them.
    large: HashMap<Option<NetId>, LandList>,
    /// All lands by net, for queries that cover too many cells.
    all: HashMap<Option<NetId>, LandList>,
    /// Flattened pad copper, shared across the layers with the same land.
    regions: Vec<Region>,
    zones: HashMap<(Layer, NetId), Vec<Region>>,
}

impl Connections {
    /// Indexes the copper of `nets`. `modes` gives the unconnected-layer mode of every via and
    /// pad that has one.
    fn new(
        board: &Board,
        nets: &HashSet<Option<NetId>>,
        modes: &HashMap<LandOf, Unconnected>,
    ) -> Self {
        let mut traces: HashMap<_, Traces> = HashMap::new();
        for t in board.tracks.iter().filter(|t| nets.contains(&t.net)) {
            let paths = traces.entry((t.layer, t.net)).or_default();
            match t.shape {
                Shape::Line { start, end } => paths.insert(start, end, t.width),
                Shape::Arc {
                    center,
                    radius,
                    start_angle,
                    sweep,
                } => paths.insert_arc(center, radius, start_angle, sweep, t.width),
                _ => {}
            }
        }
        let mut index = Self {
            traces,
            ..Self::default()
        };
        let mut lands = Vec::new();
        let mut querying_vias = HashSet::new();
        for (i, via) in board.vias.iter().enumerate() {
            if !nets.contains(&via.net) {
                continue;
            }
            let item = LandOf::Via(i);
            let mode = modes.get(&item).copied();
            if removes(mode) {
                querying_vias.insert(via.net);
            }
            let r = via
                .layer_diameters
                .iter()
                .map(|(_, d)| *d)
                .chain([via.diameter, via.drill])
                .max()
                .unwrap_or(0)
                .max(0)
                / 2;
            let mut bbox = ecad_model::geometry::BBox::default();
            bbox.include_circle(via.position, r);
            lands.push(Land {
                item,
                footprint: None,
                net: via.net,
                span: via.span,
                mode,
                hole: Some(Hole::of_via(via)),
                rings: Vec::new(),
                lo: bbox.min,
                hi: bbox.max,
            });
        }
        // Two pads that remove unused lands never keep each other's. Without a
        // via asking on this net, such a pad needs only its own hole for queries.
        let needed = |net, mode| !removes(mode) || querying_vias.contains(&net);
        let copper_layers = board.copper_layers();
        for (i, pad) in board.pads.iter().enumerate() {
            let Some(span) = pad.copper.filter(|_| nets.contains(&pad.net)) else {
                continue;
            };
            let item = LandOf::Pad(i);
            let mode = modes.get(&item).copied();
            let hole = Hole::of_pad(pad);
            let mut bbox = ecad_model::geometry::BBox::default();
            if let Some(hole) = &hole {
                let (lo, hi) = hole.bounds();
                bbox.include(lo);
                bbox.include(hi);
            }
            // Only copper the pad always flashes can connect; elsewhere it is its hole. A
            // through-hole pad commonly uses identical copper on all layers: place and
            // flatten that geometry only once.
            let mut rings: Vec<(Option<Layer>, std::ops::Range<usize>)> = Vec::new();
            let layers = if needed(pad.net, mode) {
                copper_layers.as_slice()
            } else {
                &[]
            };
            for &layer in layers {
                if !span.contains(layer) || conditional(mode, span, layer) {
                    continue;
                }
                let common = !pad.layer_overrides.iter().any(|(l, _)| *l == layer);
                if common && rings.iter().any(|(l, _)| l.is_none()) {
                    continue;
                }
                let first = index.regions.len();
                if let Some(copper) = pad.copper_on(layer) {
                    for poly in pad.placed_polygons(&copper, 0) {
                        let region = Region::new(&poly.outline, &poly.holes);
                        bbox.union(&region.outline.bbox);
                        index.regions.push(region);
                    }
                }
                rings.push(((!common).then_some(layer), first..index.regions.len()));
            }
            if bbox.is_empty() {
                continue;
            }
            lands.push(Land {
                item,
                footprint: pad.component,
                net: pad.net,
                span,
                mode,
                hole,
                rings,
                lo: bbox.min,
                hi: bbox.max,
            });
        }
        let mut used: i64 = 0;
        for (n, land) in lands.iter().enumerate() {
            index.by_item.insert(land.item, n);
            if matches!(land.item, LandOf::Pad(_)) && !needed(land.net, land.mode) {
                continue;
            }
            index.all.entry(land.net).or_default().push(land, n);
            let (lo, hi) = (cell(land.lo), cell(land.hi));
            let count = (hi.0 - lo.0 + 1).saturating_mul(hi.1 - lo.1 + 1);
            match cells(lo, hi, MAX_CELLS.min(MAX_INDEX_CELLS - used)) {
                Some(covered) => {
                    used += count;
                    for c in covered {
                        index.grid.entry((land.net, c)).or_default().push(land, n);
                    }
                }
                None => index.large.entry(land.net).or_default().push(land, n),
            }
        }
        index.lands = lands;
        for z in board
            .zones
            .iter()
            .filter(|z| z.keepout.is_none() && nets.contains(&z.net))
        {
            if let Some(net) = z.net {
                index
                    .zones
                    .entry((z.layer, net))
                    .or_default()
                    .push(Region::new(&z.outline, &z.holes));
            }
        }
        index
    }

    /// Whether something of its net keeps the land of `item` on `layer`, where the land is
    /// conditional, as in KiCad: a track or arc reaching its hole, or a
    /// via or pad (not one of the same footprint) whose shape on that layer touches the hole.
    /// Such a via or pad shows its own hole where it flashes conditionally too, and two pads
    /// that both remove unused lands never keep each other's.
    fn land_connects(&self, board: &Board, item: LandOf, layer: Layer) -> bool {
        let Some(&x) = self.by_item.get(&item) else {
            return false;
        };
        let this = &self.lands[x];
        let Some(hole) = this.hole else {
            return false;
        };
        let (lo, hi) = hole.bounds();
        if self
            .traces
            .get(&(layer, this.net))
            .is_some_and(|paths| paths.any(lo, hi, |t| t.reaches(&hole)))
        {
            return true;
        }
        let test = |y: usize| {
            let other = &self.lands[y];
            y != x
                && other.lo.x <= hi.x
                && lo.x <= other.hi.x
                && other.lo.y <= hi.y
                && lo.y <= other.hi.y
                && self.touches_hole(board, this, other, layer, &hole)
        };
        let among = |lands: Option<&LandList>| lands.is_some_and(|l| l.any(this, test));
        match cells(cell(lo), cell(hi), MAX_CELLS) {
            Some(mut covered) => {
                covered.any(|c| among(self.grid.get(&(this.net, c))))
                    || among(self.large.get(&this.net))
            }
            None => among(self.all.get(&this.net)),
        }
    }

    /// Whether `other` touches `hole`, the shape of `this` on `layer`.
    fn touches_hole(
        &self,
        board: &Board,
        this: &Land,
        other: &Land,
        layer: Layer,
        hole: &Hole,
    ) -> bool {
        if !other.span.contains(layer) {
            return false;
        }
        if let (LandOf::Pad(_), LandOf::Pad(_)) = (this.item, other.item) {
            if this.footprint.is_some() && this.footprint == other.footprint {
                return false;
            }
            if removes(this.mode) && removes(other.mode) {
                return false;
            }
        }
        if conditional(other.mode, other.span, layer) {
            return other.hole.is_some_and(|h| h.touches(hole));
        }
        match other.item {
            LandOf::Via(v) => board.vias.get(v).is_some_and(|via| {
                via.diameter_on(layer).is_some_and(|d| {
                    near_segment(
                        via.position,
                        hole.a,
                        hole.b,
                        hole.radius + d.max(0) as f64 / 2.0,
                    )
                })
            }),
            LandOf::Pad(_) => {
                let trace = hole.as_trace();
                self.regions[other.rings_on(layer)]
                    .iter()
                    .any(|region| trace.touches(region))
            }
        }
    }

    /// Whether a copper zone of `net` on `layer` covers `center`, as KiCad's zone filler
    /// connects a via whose layers the file leaves undecided.
    fn in_own_zone(&self, center: Point, net: Option<NetId>, layer: Layer) -> bool {
        net.and_then(|n| self.zones.get(&(layer, n)))
            .is_some_and(|zs| zs.iter().any(|region| region.contains(center)))
    }
}

/// Even-odd point-in-polygon test including the boundary. A segment ending on
/// the pad edge must connect regardless of which edge it approaches.
pub(crate) fn point_in_ring(ring: &[Point], p: Point) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    for (i, &a) in ring.iter().enumerate() {
        let b = ring[(i + 1) % ring.len()];
        if p.y < a.y.min(b.y) || p.y > a.y.max(b.y) {
            continue;
        }
        let cross = cross(a, b, p);
        if cross == 0 && (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x) {
            return true;
        }
        if (a.y > p.y) != (b.y > p.y) && (cross > 0) == (b.y > a.y) {
            inside = !inside;
        }
    }
    inside
}

/// What a pad has on a copper layer it does not list: its hole, or nothing without one.
pub(crate) fn bare_land(drill: Option<&Drill>) -> PadCopper {
    drill.map_or(
        PadCopper {
            shape: PadShape::Circle,
            size: Size::default(),
            offset: Point::ZERO,
        },
        hole_land,
    )
}

/// Copper the size of a hole, centred on it: a land without annular ring, as KiCad leaves a
/// plated hole on a copper layer where the pad has no land.
fn hole_land(drill: &Drill) -> PadCopper {
    let size = match drill.slot_length {
        Some(len) if (drill.slot_rotation.rem_euclid(180.0) - 90.0).abs() < 1e-9 => {
            Size::new(drill.diameter, len)
        }
        Some(len) => Size::new(len, drill.diameter),
        None => Size::new(drill.diameter, drill.diameter),
    };
    PadCopper {
        shape: if drill.slot_length.is_some() {
            PadShape::Oval
        } else {
            PadShape::Circle
        },
        size,
        offset: drill.offset,
    }
}

/// KiCad 10.99 saves placement in a transform. An explicit legacy at still takes precedence.
/// Children use this same origin and rotation, while 3D offsets remain local to the component.
pub(crate) fn footprint_placement(node: &Node) -> Placement {
    if let Some(transform) = node.child("transform")
        && node.child("at").is_none()
    {
        let origin = common::point(transform, "translate").unwrap_or_default();
        let rotation = transform
            .number("rotate")
            .filter(|a| a.is_finite())
            .unwrap_or(0.0);
        let mut place = Placement::new(origin, rotation);
        // KiCad turns a zero, negative or non-finite scale into 1.
        if let Some(scale) = transform.child("scale") {
            let factor = |i| {
                scale
                    .arg_f64(i)
                    .filter(|v: &f64| v.is_finite() && *v > 0.0)
                    .map_or(1.0, |v| {
                        v.clamp(common::SCALE_RANGE.0, common::SCALE_RANGE.1)
                    })
            };
            place.scale = [factor(0), factor(1)];
        }
        return place;
    }
    let (origin, rotation) = common::at(node);
    Placement::new(origin, rotation)
}

/// Reads the `(layers …)` table: the layer map, with the names the file uses for its copper
/// layers, and the layers to list on the board.
///
/// Copper layers are the entries typed `signal`, `power`, `mixed` or `jumper`. An entry with a
/// canonical name (`F.Cu`, `B.Cu`, `In{n}.Cu`) is that layer wherever it stands. KiCad 5 let users
/// rename copper layers and wrote the new name everywhere; such entries take the layers still free
/// by their place in the table: the first is the top, the last the bottom, the others go inwards.
pub(crate) fn layer_table(root: &Node, version: u64) -> (LayerMap, Vec<LayerInfo>) {
    let entries: Vec<&Node> = root
        .child("layers")
        .map(|l| l.lists().collect())
        .unwrap_or_default();
    let copper: Vec<&str> = entries
        .iter()
        .filter(|l| matches!(l.arg_str(1), Some("signal" | "power" | "mixed" | "jumper")))
        .filter_map(|l| l.arg_str(0))
        // Development versions of KiCad 9 wrote `(39 "User.1" signal)`.
        .filter(|name| !name.starts_with("User."))
        .collect();
    let copper_count = u8::try_from(copper.len()).unwrap_or(u8::MAX).max(2);
    let mut map = LayerMap::new(copper_count);
    let mut found: Vec<Option<Layer>> = Vec::with_capacity(copper.len());
    let mut taken = HashSet::new();
    for &name in &copper {
        let layer = map.layer(name);
        found.push(layer.filter(|&l| matches!(l, Layer::Copper(_)) && taken.insert(l)));
    }
    let last = copper.len().saturating_sub(1);
    // Every inner layer before this one is taken.
    let mut inner = 1;
    for (i, layer) in found.iter_mut().enumerate() {
        if layer.is_some() {
            continue;
        }
        let end = match i {
            0 => Some(Layer::TOP_COPPER),
            _ if i == last => Some(Layer::BOTTOM_COPPER),
            _ => None,
        };
        *layer = end.filter(|l| !taken.contains(l)).or_else(|| {
            while inner + 1 < copper_count && taken.contains(&Layer::Copper(inner)) {
                inner += 1;
            }
            let ends = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER];
            (inner + 1 < copper_count)
                .then_some(Layer::Copper(inner))
                .into_iter()
                .chain(ends)
                .find(|l| !taken.contains(l))
        });
        taken.extend(*layer);
    }
    let aliases = copper
        .iter()
        .zip(found)
        .filter_map(|(&name, layer)| Some((name.to_owned(), layer?)))
        .collect();
    map.aliases = aliases;
    let mut infos = Vec::new();
    for l in &entries {
        let Some(name) = l.arg_str(0) else {
            continue;
        };
        let Some(layer) = map.layer(name) else {
            continue;
        };
        // A third argument is a user name only when quoted, and only from 20200922 on;
        // `hide` is a visibility keyword.
        let user = match l.arg(2) {
            Some(Node::Str(user)) if version >= 20_200_922 && !user.is_empty() => Some(user),
            _ => None,
        };
        infos.push(LayerInfo {
            layer,
            name: user.map_or_else(|| name.to_owned(), ToString::to_string),
            color: None,
            function: None,
        });
    }
    (map, infos)
}

/// Footprint files have no layer table. Infer their copper count only from
/// layer references, never from a value, net name or free text like "In30.Cu".
fn max_inner_layer(node: &Node) -> u8 {
    let mut max = 0;
    let mut pending = vec![node];
    while let Some(n) = pending.pop() {
        if matches!(
            n.head(),
            Some("layer" | "layers" | "zone_layer_connections")
        ) {
            for name in (0..).map_while(|i| n.arg_str(i)) {
                if let Some(layer) = common::inner_number(name).filter(|&n| n <= 30) {
                    max = max.max(layer);
                }
            }
        }
        pending.extend(n.lists());
    }
    max
}

/// An angle folded into (-90°, 90°], as KiCad draws keep-upright footprint text.
fn upright(degrees: f64) -> f64 {
    let mut a = normalize_degrees(degrees);
    if a > 90.0 && a <= 270.0 {
        a -= 180.0;
    }
    a
}

/// The `(version …)` of a file, or `u64::MAX` (newest) when it has none.
pub(crate) fn file_version(root: &Node) -> u64 {
    root.value("version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX)
}

/// Reads a `(tenting …)`, `(plugging …)` or `(covering …)` child as per-side optional flags.
///
/// The nested form `(tenting (front yes|no|none) (back …))` sets each side; `none` and a missing
/// side leave it unset. The KiCad 9 bare-atom form, written for tenting only, names the complete
/// set: `(tenting front)` is front covered and back open, `(tenting none)` both open.
fn sides(node: &Node, name: &str) -> [Option<bool>; 2] {
    let Some(t) = node.child(name) else {
        return [None; 2];
    };
    if t.has_atom("front") || t.has_atom("back") || t.has_atom("none") {
        return [Some(t.has_atom("front")), Some(t.has_atom("back"))];
    }
    ["front", "back"].map(|side| yes(t, side))
}

/// The value of a `(name yes|no|none)` child; `none` and a missing child are unset.
fn yes(node: &Node, name: &str) -> Option<bool> {
    match node.child(name)?.arg_str(0)? {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

/// Whether a rectangular pad is chamfered: a positive `chamfer_ratio`, or `(chamfer …)` naming
/// a corner (KiCad reads either as a chamfered pad).
fn is_chamfered(n: &Node) -> bool {
    n.number("chamfer_ratio").is_some_and(|r| r > 0.0)
        || n.child("chamfer").is_some_and(|c| {
            ["top_left", "top_right", "bottom_left", "bottom_right"]
                .iter()
                .any(|k| c.has_atom(k))
        })
}

/// A pad's `roundrect_rratio`, `default` when absent, clamped to [0, 0.5] as
/// KiCad does.
fn rratio(n: &Node, default: f64) -> f64 {
    n.number("roundrect_rratio")
        .filter(|r| r.is_finite())
        .unwrap_or(default)
        .clamp(0.0, 0.5)
}

/// A chamfered pad: the corners named by `(chamfer …)` are cut by `chamfer_ratio` (KiCad's
/// default 0.2 when only the corners are given, clamped to [0, 0.5]) of the smaller side; the
/// others are rounded by `radius_ratio` of it.
fn chamfered(n: &Node, size: Size, radius_ratio: f64) -> PadShape {
    let ratio = n
        .number("chamfer_ratio")
        .filter(|r| r.is_finite())
        .unwrap_or(0.2)
        .clamp(0.0, 0.5);
    let min_side = size.width.min(size.height) as f64;
    let corners = n.child("chamfer").map_or([false; 4], |c| {
        [
            c.has_atom("top_left"),
            c.has_atom("top_right"),
            c.has_atom("bottom_left"),
            c.has_atom("bottom_right"),
        ]
    });
    PadShape::Chamfered {
        chamfer: (ratio * min_side).round() as Coord,
        corners,
        corner_radius: (radius_ratio * min_side).round() as Coord,
    }
}

/// The copper of one custom-pad primitive in the pad frame: its fill (when filled) plus its
/// stroke of the given width, with round ends and joins as KiCad draws them. Also tells whether
/// it is whole: the stroke of a closed shape or a curve is left out past the `budget`.
fn primitive_polygons(p: &Node, budget: &mut Budget) -> Option<(Vec<Polygon>, bool)> {
    let shape = common::shape(p)?;
    let width = common::stroke(p).width.max(0);
    let filled = shape_filled(p, &shape, false, width);
    let hw = width / 2;
    let mut out = Vec::new();
    let mut whole = true;
    // Strokes along a closed point loop.
    let mut stroke_loop = |pts: &[Point], out: &mut Vec<Polygon>| {
        if hw > 0 {
            whole = budget.take_shapes(added_points(p, pts.len()));
        }
        if hw > 0 && whole {
            for (i, &a) in pts.iter().enumerate() {
                let b = pts[(i + 1) % pts.len()];
                out.push(Polygon::simple(stadium(a, b, hw)));
            }
        }
    };
    match shape {
        Shape::Line { start, end } => out.push(Polygon::simple(stadium(start, end, hw))),
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => arc_band(&mut out, center, radius, start_angle, sweep, hw),
        Shape::Circle { center, radius } => {
            if filled {
                out.push(Polygon::simple(Contour::circle(center, radius + hw)));
            } else if hw > 0 {
                let mut ring = Polygon::simple(Contour::circle(center, radius + hw));
                if radius > hw {
                    ring.holes.push(Contour::circle(center, radius - hw));
                }
                out.push(ring);
            }
        }
        Shape::Rect {
            min,
            max,
            corner_radius,
        } => {
            let outline = if corner_radius > 0 {
                Contour::rounded_rect(min, max, corner_radius)
            } else {
                Contour::rect(min, max)
            };
            stroke_loop(&outline.flatten(1000.0), &mut out);
            if filled {
                out.push(Polygon::simple(outline));
            }
        }
        Shape::Polygon(poly) => {
            stroke_loop(&poly.outline.flatten(1000.0), &mut out);
            if filled {
                out.push(poly);
            }
        }
        Shape::Bezier { points } => {
            let pts = ecad_model::outline::flatten_bezier(&points, 32);
            whole = budget.take_shapes(pts.len());
            for pair in pts.windows(2).filter(|_| whole) {
                out.push(Polygon::simple(stadium(pair[0], pair[1], hw)));
            }
        }
        _ => return None,
    }
    Some((out, whole))
}

/// The outline of a thick arc with round caps: the arc of `radius` around `center` from
/// `start_angle` over `sweep` degrees, grown by `half_width` on both sides.
fn arc_band(
    out: &mut Vec<Polygon>,
    center: Point,
    radius: Coord,
    start_angle: f64,
    sweep: f64,
    half_width: Coord,
) {
    use ecad_model::geometry::PathSegment;
    if half_width <= 0 {
        return;
    }
    let at = |r: Coord, a: f64| {
        let (s, c) = a.to_radians().sin_cos();
        center + Point::from_f64(r as f64 * c, r as f64 * s)
    };
    let end_angle = start_angle + sweep;
    let outer = radius.saturating_add(half_width);
    let inner = (radius - half_width).max(0);
    if sweep.abs() >= 360.0 {
        let mut ring = Polygon::simple(Contour::circle(center, outer));
        if inner > 0 {
            ring.holes.push(Contour::circle(center, inner));
        }
        out.push(ring);
        return;
    }
    let start = at(radius, start_angle);
    let end = at(radius, end_angle);
    // When the band extends through the centre, a half-round cap cannot
    // terminate at the inner radius. Caps can also overlap across the gap of
    // an almost complete turn. Union the sector with disks in these cases
    // instead of creating self-intersections and false voids.
    let separate =
        inner == 0 || (sweep.abs() > 180.0 && start.distance(end) <= 2.0 * half_width as f64);
    if separate {
        out.push(Polygon::simple(Contour::circle(start, half_width)));
        if end != start {
            out.push(Polygon::simple(Contour::circle(end, half_width)));
        }
    }
    // The caps bulge along the direction of travel, so they turn the same way as the arc.
    let cap = if sweep >= 0.0 { 180.0 } else { -180.0 };
    let cap_segment = |center, to| {
        if separate {
            PathSegment::Line { to }
        } else {
            PathSegment::Arc {
                center,
                to,
                sweep: cap,
            }
        }
    };
    let mut segments = vec![
        PathSegment::Arc {
            center,
            to: at(outer, end_angle),
            sweep,
        },
        cap_segment(end, at(inner, end_angle)),
    ];
    if inner > 0 {
        segments.push(PathSegment::Arc {
            center,
            to: at(inner, start_angle),
            sweep: -sweep,
        });
    }
    segments.push(cap_segment(start, at(outer, start_angle)));
    out.push(Polygon::simple(Contour {
        start: at(outer, start_angle),
        segments,
    }));
}

/// Reads a `gr_ellipse`/`fp_ellipse` (a [`Shape::Ellipse`]) or `gr_ellipse_arc`/
/// `fp_ellipse_arc` (a [`Shape::Polyline`]), as KiCad evaluates them: the
/// point at parameter `t` is `center + R(rotation)·(major·cos t, minor·sin t)` in the file's
/// Y-down frame, and an arc runs from `start_angle` up to `end_angle`.
fn ellipse(n: &Node) -> Option<Shape> {
    let kind = n.head()?.split_once('_')?.1;
    if !matches!(kind, "ellipse" | "ellipse_arc") {
        return None;
    }
    let c = n.child("center")?;
    let (cx, cy) = (c.arg_f64(0)?, c.arg_f64(1)?);
    let major = common::length(n, "major_radius")?.max(0);
    let minor = common::length(n, "minor_radius")?.max(0);
    let finite = |name| n.number(name).filter(|a: &f64| a.is_finite());
    let rotation = finite("rotation_angle").unwrap_or(0.0);
    let center = Point::new(common::board_mm(cx), -common::board_mm(cy));
    if kind == "ellipse" {
        // Turning +X towards +Y in the Y-down file is clockwise in the model's Y-up frame.
        return Some(Shape::Ellipse {
            center,
            radius_x: major,
            radius_y: minor,
            rotation: normalize_degrees(-rotation),
        });
    }
    let points = common::ellipse_arc_points(
        center,
        (major, minor),
        rotation,
        (
            finite("start_angle").unwrap_or(0.0),
            finite("end_angle").unwrap_or(360.0),
        ),
        -1.0,
    );
    Some(Shape::Polyline { points })
}

/// Whether a board shape is filled: its `fill` token, or KiCad's legacy defaults when there
/// is none (polygons off the board edge, and zero-width rectangles and circles, are filled).
fn shape_filled(n: &Node, shape: &Shape, on_edge: bool, width: Coord) -> bool {
    common::pcb_fill(n).unwrap_or(match shape {
        Shape::Polygon(_) => !on_edge,
        Shape::Rect { .. } | Shape::Circle { .. } => width == 0,
        _ => false,
    })
}

/// The outline of a thick line with round caps.
pub fn stadium(start: Point, end: Point, half_width: Coord) -> Contour {
    let angle = end.angle_from(start);
    let (s, c) = (angle + 90.0).to_radians().sin_cos();
    let off = Point::from_f64(half_width as f64 * c, half_width as f64 * s);
    Contour {
        start: start + off,
        segments: vec![
            ecad_model::geometry::PathSegment::Line { to: end + off },
            ecad_model::geometry::PathSegment::Arc {
                center: end,
                to: end - off,
                sweep: -180.0,
            },
            ecad_model::geometry::PathSegment::Line { to: start - off },
            ecad_model::geometry::PathSegment::Arc {
                center: start,
                to: start + off,
                sweep: -180.0,
            },
        ],
    }
}

/// The offset of a model, from millimetres.
pub(crate) fn model_offset(at: [f64; 3]) -> Point3 {
    let [x, y, z] = at.map(common::board_mm);
    Point3 { x, y, z }
}

fn read_model(m: &Node) -> Option<Model3d> {
    let path = m.arg_str(0)?;
    let mut model = Model3d::from_path(path);
    let xyz = |name: &str| -> Option<[f64; 3]> {
        let x = m.child(name)?.child("xyz")?;
        Some([x.arg_f64(0)?, x.arg_f64(1)?, x.arg_f64(2)?])
    };
    if let Some([x, y, z]) = xyz("offset").or_else(|| xyz("at")) {
        // `(at)` is the KiCad 5 spelling, in inches.
        let scale = if m.child("offset").is_some() {
            1.0
        } else {
            25.4
        };
        model.offset = model_offset([x, y, z].map(|v| v * scale));
    }
    if let Some(s) = xyz("scale") {
        model.scale = s;
    }
    if let Some([x, y, z]) = xyz("rotate") {
        // KiCad rotates models clockwise for positive angles.
        model.rotation = [-x, -y, -z];
    }
    model.opacity = m.number("opacity").unwrap_or(1.0).clamp(0.0, 1.0);
    model.visible = !m.flag("hide");
    Some(model)
}

/// The colors of KT-BOARD-9.1 by their lower-case names. The names are values of the file
/// format; the RGB values are this library's own, a plausible lacquer or ink for each name.
const NAMED_COLORS: [(&str, Color); 15] = [
    ("black", Color::rgb(24, 24, 26)),
    ("white", Color::rgb(240, 240, 236)),
    ("red", Color::rgb(168, 28, 36)),
    ("light red", Color::rgb(205, 72, 70)),
    ("red/orange", Color::rgb(214, 78, 30)),
    ("yellow", Color::rgb(222, 184, 32)),
    ("light green", Color::rgb(110, 178, 70)),
    ("green", Color::rgb(24, 98, 56)),
    ("saturated green", Color::rgb(0, 132, 48)),
    ("green/blue", Color::rgb(14, 102, 110)),
    ("light blue 1", Color::rgb(74, 128, 186)),
    ("light blue 2", Color::rgb(104, 156, 208)),
    ("blue", Color::rgb(26, 68, 148)),
    ("purple", Color::rgb(74, 36, 112)),
    ("light purple", Color::rgb(138, 92, 172)),
];

fn named_color(name: &str) -> Option<Color> {
    if name.starts_with('#') {
        return name.parse().ok();
    }
    NAMED_COLORS
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|&(_, color)| color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::geometry::mm;

    const SMALL: &str = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
      (general (thickness 1.2))
      (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user "F.Silkscreen") (44 "Edge.Cuts" user))
      (net 0 "") (net 1 "GND")
      (footprint "R:R_0603" (layer "F.Cu") (at 10 10 90)
        (property "Reference" "R1" (at 0 -1.5 90) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
        (property "Value" "10k" (at 0 1.5 90) (layer "F.Fab") (hide yes) (effects (font (size 1 1))))
        (attr smd)
        (fp_line (start -1 0) (end 1 0) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
        (pad "1" smd roundrect (at -0.8 0 90) (size 0.8 0.9) (layers "F.Cu" "F.Paste" "F.Mask") (roundrect_rratio 0.25) (net 1 "GND"))
        (pad "2" thru_hole circle (at 0.8 0 90) (size 1.6 1.6) (drill 0.8) (layers "*.Cu" "*.Mask"))
        (model "${KICAD8_3DMODEL_DIR}/R.3dshapes/R_0603.wrl" (offset (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 90))))
      (gr_rect (start 0 0) (end 20 20) (stroke (width 0.1) (type default)) (fill none) (layer "Edge.Cuts"))
      (gr_circle (center 5 5) (end 6 5) (stroke (width 0.1) (type default)) (fill none) (layer "Edge.Cuts"))
      (segment (start 1 1) (end 2 1) (width 0.25) (layer "F.Cu") (net 1))
      (via (at 2 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net 1))
      (zone (net 1) (net_name "GND") (layer "B.Cu") (polygon (pts (xy 0 0) (xy 20 0) (xy 20 20)))
        (filled_polygon (layer "B.Cu") (pts (xy 0 0) (xy 20 0) (xy 20 20)))))"#;

    #[test]
    fn reads_a_small_board() {
        let d = read_board("t.kicad_pcb", SMALL).unwrap();
        let b = d.board.unwrap();
        assert_eq!(b.thickness, mm(1.2));
        assert_eq!(b.copper_layer_count, 2);
        assert_eq!(b.components.len(), 1);
        let r1 = &b.components[0];
        assert_eq!(r1.designator, "R1");
        assert_eq!(r1.value, "10k");
        assert!((r1.models[0].rotation[2] + 90.0).abs() < 1e-9);
        assert_eq!(b.pads.len(), 2);
        // Pad 1 is at local (-0.8, 0); the footprint is rotated 90° CCW at (10, -10).
        assert_eq!(b.pads[0].position, Point::from_mm(10.0, -10.8));
        assert_eq!(
            b.pads[0].copper,
            Some(LayerSpan {
                from: Layer::TOP_COPPER,
                to: Layer::TOP_COPPER
            })
        );
        assert!(
            matches!(b.pads[0].shape, PadShape::RoundRect { corner_radius } if corner_radius == mm(0.2))
        );
        assert_eq!(b.pads[0].net, b.net_by_name("GND"));
        assert_eq!(b.pads[1].copper, Some(LayerSpan::THROUGH));
        assert_eq!(b.pads[1].drill.unwrap().diameter, mm(0.8));
        assert_eq!(b.outlines.len(), 1);
        assert_eq!(b.cutouts.len(), 1);
        assert_eq!(b.tracks.len(), 1);
        assert_eq!(b.vias.len(), 1);
        assert_eq!(b.zones[0].fill.len(), 1);
        let hidden_value = b.texts.iter().find(|t| t.role == TextRole::Value).unwrap();
        assert!(!hidden_value.text.visible);
    }

    #[test]
    fn a_trace_shared_by_many_grid_cells_is_tested_only_once() {
        let mut paths = Traces::default();
        paths.insert(
            Point::from_mm(-5.0, -5.0),
            Point::from_mm(10.0, 10.0),
            mm(0.2),
        );
        paths.insert(Point::from_mm(8.5, 8.5), Point::from_mm(9.0, 9.0), mm(0.2));
        // The second track shares the last grid cell, but misses the box.
        let checks = std::cell::Cell::new(0);
        assert!(
            !paths.any(Point::from_mm(-2.0, -2.0), Point::from_mm(8.2, 8.2), |_| {
                checks.set(checks.get() + 1);
                false
            })
        );
        assert_eq!(checks.get(), 1);
    }

    #[test]
    fn connectivity_shares_default_pad_regions_but_respects_layer_overrides() {
        let source = r#"(kicad_pcb
          (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
          (footprint "P"
            (pad "1" thru_hole circle (size 2 2) (drill 0.25) (layers "*.Cu")
              (padstack (layer "In1.Cu" (shape rect) (size 1 1)))))
          (via (at 0.8 0) (size 0.4) (drill 0.2) (remove_unused_layers yes)))"#;
        let board = read_board("c", source).unwrap().board.unwrap();
        let modes = HashMap::from([(LandOf::Via(0), Unconnected::RemoveAll)]);
        let index = Connections::new(&board, &HashSet::from([None]), &modes);
        // One region for the shared circle, one for the In1.Cu square; one grid entry each.
        assert_eq!(index.regions.len(), 2);
        assert_eq!(index.lands.len(), 2);
        for layer in board.copper_layers() {
            assert_eq!(
                index.land_connects(&board, LandOf::Via(0), layer),
                layer != Layer::Copper(1)
            );
        }
    }

    #[test]
    fn only_a_querying_via_needs_a_conditional_pads_outer_copper() {
        let source = r#"(kicad_pcb
          (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (31 "B.Cu" signal))
          (footprint "P" (pad "1" thru_hole circle (size 2 2) (drill 0.25) (layers "*.Cu")))
          (via (at 0.8 0) (size 0.4) (drill 0.2))
          (segment (start 0 0) (end 0 1) (width 0.2) (layer "In1.Cu")))"#;
        let board = read_board("c", source).unwrap().board.unwrap();
        let pad = LandOf::Pad(0);
        let via = LandOf::Via(0);
        let mut modes = HashMap::from([(pad, Unconnected::KeepEnds)]);
        let nets = HashSet::from([None]);
        let index = Connections::new(&board, &nets, &modes);
        assert_eq!(index.regions.len(), 0);
        assert_eq!(index.all[&None].len(), 1);
        assert!(index.land_connects(&board, pad, Layer::Copper(1)));

        modes.insert(via, Unconnected::RemoveAll);
        let index = Connections::new(&board, &nets, &modes);
        assert_eq!(index.regions.len(), 1);
        assert!(index.land_connects(&board, via, Layer::TOP_COPPER));
        assert!(!index.land_connects(&board, via, Layer::Copper(1)));
    }

    /// KP6-3: each land takes its grid cells once for all layers, and all lands together
    /// stay within [`MAX_INDEX_CELLS`]; the rest are scanned.
    #[test]
    fn the_land_index_stays_within_its_cell_budget() {
        use std::fmt::Write;
        let mut source = String::from(r#"(kicad_pcb (layers (0 "F.Cu" signal)"#);
        for i in 1..31 {
            write!(source, r#" ({i} "In{i}.Cu" signal)"#).unwrap();
        }
        source.push_str(r#" (31 "B.Cu" signal)) (footprint "J""#);
        for i in 0..300 {
            write!(
                source,
                r#"(pad "{i}" thru_hole rect (at {x} 0) (size 126 126) (drill 0.5) (layers "*.Cu"))"#,
                x = i * 130
            )
            .unwrap();
        }
        source.push_str("))");
        let board = read_board("c", &source).unwrap().board.unwrap();
        let index = Connections::new(&board, &HashSet::from([None]), &HashMap::new());
        let entries: usize = index.grid.values().map(LandList::len).sum();
        assert!(entries as i64 <= MAX_INDEX_CELLS, "{entries}");
        assert!(entries > 200 * 3000, "{entries}");
        let large = index.large.get(&None).map_or(0, LandList::len);
        assert!((1..100).contains(&large), "{large}");
        // One shared outline per pad, not one per layer.
        assert_eq!(index.regions.len(), 300);
    }

    /// KT-LIVE-10.3
    #[test]
    fn members_of_a_locked_group_have_no_id() {
        let track = |id: &str| {
            format!(r#"(segment (start 0 0) (end 1 0) (width 0.2) (layer "F.Cu") (uuid "{id}"))"#)
        };
        let source = format!(
            r#"(kicad_pcb (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) {} {} {}
              (group "outer" (uuid "g1") (locked yes) (members "t1" "g2"))
              (group "inner" (uuid "g2") (members "t2"))
              (group "free" (uuid "g3") (members "t3")))"#,
            track("t1"),
            track("t2"),
            track("t3"),
        );
        let project = ProjectText::default();
        let (_, ids) = read_board_and_ids("x", &source, &project, None, None).unwrap();
        assert_eq!(ids.tracks, [None, None, Some("t3".to_owned())]);
    }

    #[test]
    fn kicad10_net_names() {
        let src = r#"(kicad_pcb (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
          (segment (start 0 0) (end 1 0) (width 0.2) (layer "B.Cu") (net "VCC")))"#;
        let b = read_board("x", src).unwrap().board.unwrap();
        assert_eq!(b.tracks[0].net, b.net_by_name("VCC"));
        assert_eq!(b.tracks[0].layer, Layer::BOTTOM_COPPER);
    }
}
