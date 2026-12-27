//! Many changes of the open board in one step, through [`ecad_edit`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ecad_edit::{Access, Applied, ApplyError, Change, NetRule, PairRule, Rules, Snapshot, Target};
use ecad_model::geometry::{Point, Shape};
use ecad_model::layer::Layer;
use ecad_model::{Diagnostic, Severity};

use super::proto::Message;
use super::{ApiError, Board, geometry, item_id, to_mm};
use crate::edit::editor::NOT_FILLED;
use crate::edit::via::NewVia;
use crate::edit::{any_gone, board_ids, downwards};

/// The board open in KiCad as a [`Target`] for bursts of changes: each becomes one undo step. For a
/// file that is not open, use the board of a [`Server`](super::Server) and
/// [save](super::Document::save) it afterwards.
///
/// ```no_run
/// use ecad_edit::{Options, Target, run};
/// use kicad_tools::live::{BurstBoard, Client};
///
/// let mut board = BurstBoard::new(Client::connect()?.board()?);
/// let read = board.read()?;
/// // Take as long as you like to plan on `read.board`.
/// let changes = Vec::new();
/// let report = run(&mut board, &read, changes, &Options::default(), |_, _| Vec::new());
/// # Ok::<(), kicad_tools::live::ApiError>(())
/// ```
#[derive(Debug, Clone)]
pub struct BurstBoard {
    board: Board,
    /// What the last check found, while nothing was changed after it.
    pub(super) checked: Option<Vec<String>>,
}

/// Findings of KiCad's check that say that copper or parts are where they must not be.
const BREAKS: [&str; 13] = [
    "allowed_items",
    "clearance",
    "copper_outside_board",
    "creepage",
    "drilled_holes_colocated",
    "drilled_holes_too_close",
    "edge_clearance",
    "hole_clearance",
    "npth_in_courtyard",
    "overlapping_footprints",
    "pth_in_courtyard",
    "shorting_items",
    "tracks_crossing",
];

/// Code of the diagnostic for a tuning pattern that is left without tracks.
const EMPTY_PATTERN: &str = "kicad.pcb.empty-tuning-pattern";

fn invalid(why: String) -> ApiError {
    ApiError::Invalid(why)
}

/// KiCad's Y points down.
fn place(p: Point) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", p.x)
        .with("y_nm", -p.y)
}

fn layer_code(layer: Layer) -> Result<String, ApiError> {
    match layer {
        Layer::TOP_COPPER => Ok("BL_F_Cu".to_owned()),
        Layer::BOTTOM_COPPER => Ok("BL_B_Cu".to_owned()),
        Layer::Copper(n) => Ok(format!("BL_In{n}_Cu")),
        other => Err(invalid(format!("{} is not a copper layer", other.key()))),
    }
}

fn track(layer: Layer, width: i64, shape: &Shape, net: Option<&str>) -> Result<Message, ApiError> {
    let ends = shape
        .start_mid_end()
        .ok_or_else(|| invalid("a track is a line or an arc".to_owned()))?;
    let [start, mid, end] = ends.map(place);
    let mut item = if matches!(shape, Shape::Arc { .. }) {
        Message::new("board.types.Arc").with("mid", mid)
    } else {
        Message::new("board.types.Track")
    };
    item.set("start", start);
    item.set("end", end);
    item.set("width.value_nm", width);
    item.set("layer", layer_code(layer)?);
    if let Some(net) = net {
        item.set("net.name", net);
    }
    Ok(item)
}

fn via(
    at: Point,
    via: NewVia<'_>,
    copper: impl IntoIterator<Item = Layer>,
    net: Option<&str>,
) -> Result<Message, ApiError> {
    let NewVia {
        diameter,
        drill,
        span,
        finish,
    } = via;
    if span.from == span.to {
        return Err(invalid("a via needs two copper layers".to_owned()));
    }
    let (from, to) = (layer_code(span.from)?, layer_code(span.to)?);
    let outer = |l: Layer| l == Layer::TOP_COPPER || l == Layer::BOTTOM_COPPER;
    let kind = match (outer(span.from), outer(span.to)) {
        (true, true) => "VT_THROUGH",
        (false, false) => "VT_BURIED",
        _ => "VT_BLIND",
    };
    let size = |d: i64| {
        Message::new("common.types.Vector2")
            .with("x_nm", d)
            .with("y_nm", d)
    };
    let land = |layer: &str, diameter: i64| {
        Message::new("board.types.PadStackLayer")
            .with("layer", layer)
            .with("shape", "PSS_CIRCLE")
            .with("size", size(diameter))
    };
    let lands = via.lands(copper);
    let mut item = Message::new("board.types.Via")
        .with("position", place(at))
        .with("type", kind)
        .with(
            "pad_stack.type",
            if lands.sizes.is_empty() {
                "PST_NORMAL"
            } else {
                "PST_CUSTOM"
            },
        )
        .with("pad_stack.drill.diameter", size(drill))
        .with("pad_stack.drill.shape", "DS_CIRCLE")
        .with("pad_stack.drill.start_layer", from.as_str())
        .with("pad_stack.drill.end_layer", to.as_str());
    item.push("pad_stack.copper_layers", land("BL_F_Cu", diameter));
    for (layer, diameter) in lands.sizes {
        item.push(
            "pad_stack.copper_layers",
            land(&layer_code(layer)?, diameter),
        );
    }
    if let Some(ends_stay) = lands.unused_go {
        let mode = if ends_stay {
            "ULR_REMOVE_EXCEPT_START_AND_END"
        } else {
            "ULR_REMOVE"
        };
        item.set("pad_stack.unconnected_layer_removal", mode);
    }
    if let Some(finish) = finish {
        let own = finish.protection;
        let of = |on: bool, yes: &'static str, no: &'static str| if on { yes } else { no };
        let drill = "pad_stack.drill";
        let capped = of(own.capped, "VDCM_CAPPED", "VDCM_UNCAPPED");
        item.set(&format!("{drill}.capped"), capped);
        let filled = of(own.filled, "VDFM_FILLED", "VDFM_UNFILLED");
        item.set(&format!("{drill}.filled"), filled);
        for (side, name) in ["front", "back"].into_iter().enumerate() {
            let outer = format!("pad_stack.{name}_outer_layers");
            if let Some(tented) = via.tented()[side] {
                let mask = of(tented, "SMM_MASKED", "SMM_UNMASKED");
                item.set(&format!("{outer}.solder_mask_mode"), mask);
            }
            let plugged = of(own.plugged[side], "VPM_PLUGGED", "VPM_UNPLUGGED");
            item.set(&format!("{outer}.plugging_mode"), plugged);
            let covered = of(own.covered[side], "VCM_COVERED", "VCM_UNCOVERED");
            item.set(&format!("{outer}.covering_mode"), covered);
        }
    }
    item.push("pad_stack.layers", from);
    item.push("pad_stack.layers", to);
    if let Some(net) = net {
        item.set("net.name", net);
    }
    Ok(item)
}

/// A burst as commands: what to add, delete and update.
struct Commands {
    create: Vec<Message>,
    delete: Vec<String>,
    update: Vec<Message>,
}

/// The limits in custom rules on the length of nets and on differences in length, as in a `.kicad_dru` file. Limits in
/// time are left out: the API does not say their unit.
fn length_limits(rules: &[Message]) -> String {
    let quoted = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let mut out = String::new();
    for rule in rules {
        let limits = rule.messages("constraints").filter_map(|limit| {
            let kind = match limit.enumeration("type").as_str() {
                "CRCT_LENGTH" => "length",
                "CRCT_SKEW" | "CRCT_DIFF_PAIR_INTRA_SKEW" => "skew",
                _ => return None,
            };
            let options = limit.enums("options");
            let has = |name: &str| options.iter().any(|option| option == name);
            if has("CRCO_TIME_DOMAIN") {
                return None;
            }
            let values = ["min", "opt", "max"].into_iter().filter_map(|key| {
                let path = format!("numeric.{key}");
                let value = limit.has(&path).then(|| limit.int(&path))?;
                Some(format!(" ({key} {}mm)", to_mm(value)))
            });
            let values: String = values.collect();
            let within = has("CRCO_SKEW_WITHIN_DIFF_PAIRS")
                || limit.enumeration("type") == "CRCT_DIFF_PAIR_INTRA_SKEW";
            let within = if within { " (within_diff_pairs)" } else { "" };
            Some(format!("(constraint {kind}{values}{within})"))
        });
        let limits: String = limits.collect();
        if limits.is_empty() {
            continue;
        }
        let off = rule.enumeration("severity") == "RS_IGNORE";
        let _ = writeln!(
            out,
            "(rule {} (condition {}) {}{limits})",
            quoted(rule.text("name")),
            quoted(rule.text("condition")),
            if off { "(severity ignore) " } else { "" },
        );
    }
    out
}

/// The explicit classes that make up the class in force for a net. KiCad names that one after the net.
fn parts_of(class: &Message) -> Vec<String> {
    let parts = class.texts("constituents");
    let mut parts: Vec<String> = parts.into_iter().map(str::to_owned).collect();
    if parts.is_empty() {
        parts.push(class.text("name").to_owned());
    }
    if parts.len() > 1 {
        parts.retain(|part| part != "Default");
    }
    parts
}

impl BurstBoard {
    /// Changes `board` in bursts.
    pub fn new(board: Board) -> Self {
        Self {
            board,
            checked: None,
        }
    }

    /// The open board.
    pub fn board(&self) -> &Board {
        &self.board
    }

    /// The sizes and distances of the board setup and of the class in force for each net, whose name goes
    /// in the net, with all its classes when it has several.
    fn rules(&self, board: &mut ecad_model::Board) -> Result<Rules, ApiError> {
        let setup = self.board.rules()?;
        let least = |field: &str| setup.int(&format!("constraints.{field}.value_nm"));
        let size = |class: &Message| {
            let land = class.messages("board.via_stack.copper_layers").next();
            let least_width = least("min_track_width");
            let gap = class.int("board.diff_pair_gap.value_nm");
            let width = class.int("board.diff_pair_track_width.value_nm");
            NetRule {
                clearance: class
                    .int("board.clearance.value_nm")
                    .max(least("min_clearance")),
                track_width: class.int("board.track_width.value_nm").max(least_width),
                via_diameter: land
                    .map_or(0, |l| l.int("size.x_nm"))
                    .max(least("min_via_size")),
                via_drill: class
                    .int("board.via_stack.drill.diameter.x_nm")
                    .max(least("min_through_drill")),
                pair: (gap > 0 && width > 0).then(|| PairRule {
                    width: width.max(least_width),
                    gap: gap.max(least("min_clearance")),
                }),
            }
        };
        let mut classes = BTreeMap::new();
        let mut of_net = BTreeMap::new();
        for (net, class) in self.board.classes_of(&self.board.nets(&[])?)? {
            let parts = parts_of(&class);
            let name = parts.join(", ");
            classes.entry(name).or_insert_with(|| size(&class));
            of_net.insert(net, parts);
        }
        for net in &mut board.nets {
            if let Some(parts) = of_net.remove(&net.name) {
                net.class = Some(parts.join(", "));
                net.classes = if parts.len() > 1 { parts } else { Vec::new() };
            }
        }
        let mut out = Rules {
            classes,
            edge_clearance: least("copper_edge_clearance"),
            hole_to_hole: least("hole_to_hole_min"),
            ..Rules::default()
        };
        if let Some(default) = out.classes.get("Default") {
            out.default = *default;
        }
        Ok(out)
    }

    /// The items with these ids that are there.
    fn items_of(&self, ids: &[&str]) -> Result<BTreeMap<String, Message>, ApiError> {
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let items = self.board.items_by_id(ids)?.into_iter();
        Ok(items.map(|i| (item_id(&i).to_owned(), i)).collect())
    }

    fn commands(&self, expected: &Snapshot, changes: &[Change]) -> Result<Commands, ApiError> {
        let mut out = Commands {
            create: Vec::new(),
            delete: Vec::new(),
            update: Vec::new(),
        };
        let mut moves = Vec::new();
        let copper = expected.board.copper_layers();
        for change in changes {
            match step(change, &copper)? {
                Step::Create(item) => out.create.push(item),
                Step::Delete(id) => out.delete.push(id.to_owned()),
                Step::Move {
                    id,
                    position,
                    rotation,
                } => moves.push((id, position, rotation)),
            }
        }
        // Everything is looked at before the first change: KiCad 11.0.0-rc1 can crash after a dropped one.
        let ids: Vec<&str> = out.delete.iter().map(String::as_str).collect();
        let ids: Vec<&str> = ids.into_iter().chain(moves.iter().map(|m| m.0)).collect();
        let items = self.items_of(&ids)?;
        for id in ids {
            let item = items.get(id);
            let item = item.ok_or_else(|| ApiError::not_found("item", id))?;
            if item.enumeration("locked") == "LS_LOCKED" {
                return Err(ApiError::locked("the item", id));
            }
        }
        for (id, position, rotation) in moves {
            let footprint = moved(&items[id], expected, id, position, rotation)?;
            out.update.push(footprint);
        }
        Ok(out)
    }
}

/// What one change asks of KiCad.
enum Step<'c> {
    Create(Message),
    Delete(&'c str),
    Move {
        id: &'c str,
        position: Point,
        rotation: f64,
    },
}

/// The step for a change. An error names the copper it is about.
fn step<'c>(change: &'c Change, copper: &[Layer]) -> Result<Step<'c>, ApiError> {
    let about = |what: &str, net: Option<&str>, at: Option<Point>, e: &ApiError| {
        let net = net.map(|n| format!(" of {n}")).unwrap_or_default();
        let at = at.map(|p| format!(" at ({}, {})", to_mm(p.x), to_mm(-p.y)));
        invalid(format!("the {what}{net}{}: {e}", at.unwrap_or_default()))
    };
    Ok(match change {
        Change::AddTrack {
            layer,
            width,
            shape,
            net,
        } => {
            let item = track(*layer, *width, shape, net.as_deref());
            let start = shape.start_mid_end().map(|[start, ..]| start);
            Step::Create(item.map_err(|e| about("track", net.as_deref(), start, &e))?)
        }
        Change::AddVia {
            position,
            diameter,
            drill,
            span,
            net,
            finish,
        } => {
            let new = NewVia {
                diameter: *diameter,
                drill: *drill,
                // KiCad drills from the first to the last copper layer.
                span: downwards(*span),
                finish: finish.as_ref(),
            };
            let item = via(*position, new, copper.iter().copied(), net.as_deref());
            Step::Create(item.map_err(|e| about("via", net.as_deref(), Some(*position), &e))?)
        }
        Change::RemoveTrack { id } | Change::RemoveVia { id } => Step::Delete(id),
        Change::MoveComponent {
            id,
            position,
            rotation,
        } => Step::Move {
            id,
            position: *position,
            rotation: *rotation,
        },
    })
}

/// The footprint `item`, the part `id` of the `expected` board, at its new place. An error names the
/// part as the user knows it.
fn moved(
    item: &Message,
    expected: &Snapshot,
    id: &str,
    position: Point,
    rotation: f64,
) -> Result<Message, ApiError> {
    let known = expected.ids.components.iter();
    let mut parts = known.zip(&expected.board.components);
    let part = parts.find(|(i, _)| i.as_deref() == Some(id));
    let (_, part) = part.ok_or_else(|| ApiError::not_found("part", id))?;
    let mut footprint = item.clone();
    // Both count counterclockwise as seen from the top, but not from the same start on the bottom.
    let angle = footprint.number("orientation.value_degrees") + rotation - part.rotation;
    geometry::try_place(&mut footprint, [position.x, -position.y], Some(angle)).map_err(|e| {
        let name = if part.designator.is_empty() {
            id
        } else {
            &part.designator
        };
        invalid(format!("{name}: {e}"))
    })?;
    Ok(footprint)
}

impl Target for BurstBoard {
    type Error = ApiError;

    fn access(&self) -> Access {
        Access {
            unsaved_changes: true,
            undo: true,
            refills_pours: true,
            checks: true,
        }
    }

    fn read(&mut self) -> Result<Snapshot, ApiError> {
        let name = self.board.path().unwrap_or_default();
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        let text = self.board.to_text()?;
        let read = crate::pcb::read_board_and_ids(
            &name,
            &text,
            &crate::sch::ProjectText::default(),
            None,
            None,
        );
        let (design, ids) = read.map_err(|e| ApiError::UnexpectedAnswer(e.to_string()))?;
        let mut board = design.board.unwrap_or_default();
        let rules = self.rules(&mut board)?;
        // KiCad itself tells the user about rules with an error, and uses none of them then.
        let custom = match self.board.custom_rules() {
            Err(ApiError::Refused { .. }) => Vec::new(),
            custom => custom?,
        };
        board.length_rules = crate::rules::length_rules(&board, &length_limits(&custom));
        Ok(Snapshot::new(board, board_ids(ids), rules))
    }

    /// The changes that KiCad has no form for: a footprint that would not stay whole, or copper that is no
    /// track or via. Each reason names the part or the net. A part that is gone by now is not told here: a
    /// merge finds that.
    fn unsupported(&mut self, board: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let copper = board.board.copper_layers();
        let steps: Vec<_> = changes.iter().map(|c| step(c, &copper)).collect();
        let moves = steps.iter().filter_map(|s| match s {
            Ok(Step::Move { id, .. }) => Some(*id),
            _ => None,
        });
        // When KiCad does not give the footprints, applying asks for them again and has the error.
        let items = self
            .items_of(&moves.collect::<Vec<_>>())
            .unwrap_or_default();
        let mut out = Vec::new();
        for (at, step) in steps.into_iter().enumerate() {
            let failed = match step {
                Err(e) => Some(e),
                Ok(Step::Move {
                    id,
                    position,
                    rotation,
                }) => items
                    .get(id)
                    .and_then(|item| moved(item, board, id, position, rotation).err()),
                Ok(Step::Create(_) | Step::Delete(_)) => None,
            };
            out.extend(failed.map(|e| (at, e.to_string())));
        }
        out
    }

    /// Adds, deletes and moves in one undo step, then fills the zones again.
    fn apply(
        &mut self,
        title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<ApiError>> {
        let now = self.read()?;
        if now.content() != expected.content() || any_gone(changes, expected, &now) {
            return Err(ApplyError::Changed);
        }
        let commands = self.commands(expected, changes)?;
        let gone: Vec<&str> = commands.delete.iter().map(String::as_str).collect();
        let patterns = self.patterns_with(&gone)?;
        self.checked = None;
        let added = self.board.commit(title, |board| {
            let added = board.create(&commands.create)?;
            board.delete(&gone)?;
            board.update(&commands.update)?;
            Ok(added)
        })?;
        let mut diagnostics = Vec::new();
        if let Err(e) = self.remove_empty(&patterns, &gone) {
            let message = format!("a tuning pattern without tracks could not be removed: {e}");
            diagnostics.push(Diagnostic::warning(EMPTY_PATTERN, message));
        }
        // The burst is there already, so this is no failure of it.
        if expected.board.zones.iter().any(|z| z.keepout.is_none())
            && let Err(e) = self.board.refill_zones(&[])
        {
            let message = format!("the zones could not be filled again: {e}");
            diagnostics.push(Diagnostic::warning(NOT_FILLED, message));
        }
        Ok(Applied {
            added: added.iter().map(|i| item_id(i).to_owned()).collect(),
            diagnostics,
        })
    }

    /// The errors about copper and parts that are in each other's way. Open connections and findings
    /// about looks are not among them.
    fn errors(&mut self) -> Result<Option<Vec<String>>, ApiError> {
        let found = self.board.check()?.findings;
        let errors = found
            .into_iter()
            .map(|f| f.diagnostic)
            .filter(|f| f.severity == Severity::Error && BREAKS.contains(&f.code.as_str()));
        // KiCad's texts hold distances that change with every fill.
        let errors = errors.map(|f| {
            let items: BTreeSet<_> = f.items.into_iter().collect();
            let items: Vec<_> = items.into_iter().collect();
            format!("{}: {}", f.code, items.join(", "))
        });
        let errors: Vec<String> = errors.collect();
        self.checked = Some(errors.clone());
        Ok(Some(errors))
    }
}

#[cfg(test)]
mod tests {
    use ecad_model::layer::LayerSpan;

    use super::*;

    /// KT-LIVE-10.3
    #[test]
    fn the_class_in_force_is_named_after_its_parts() {
        let class = |name: &str, parts: &[&str]| {
            let new = Message::new("common.project.NetClass").with("name", name);
            new.with_all("constituents", parts.iter().copied())
        };
        let own = "Effective for net: USB_P";
        assert_eq!(parts_of(&class(own, &["USB", "Default"])), ["USB"]);
        assert_eq!(
            parts_of(&class(own, &["USB", "Fast", "Default"])),
            ["USB", "Fast"]
        );
        assert_eq!(parts_of(&class("Default", &["Default"])), ["Default"]);
        assert_eq!(parts_of(&class("USB", &[])), ["USB"]);
    }

    /// KT-LIVE-10.3
    #[test]
    fn length_limits_of_custom_rules() {
        let rule = |json: &str| {
            Message::from_json("board.CustomRule", &serde_json::from_str(json).unwrap()).unwrap()
        };
        let rules = [
            rule(
                r#"{"name": "pair \"a\"", "condition": "A.hasNetclass('USB')", "constraints": [
                    {"type": "CRCT_SKEW", "numeric": {"max": 100000}, "options": ["CRCO_SKEW_WITHIN_DIFF_PAIRS"]},
                    {"type": "CRCT_CLEARANCE", "numeric": {"min": 200000}}]}"#,
            ),
            rule(
                r#"{"name": "bus", "condition": "A.hasNetclass('DDR')", "severity": "RS_IGNORE", "constraints": [
                    {"type": "CRCT_LENGTH", "numeric": {"min": 20000000, "opt": 21000000, "max": 22500000}}]}"#,
            ),
            rule(
                r#"{"name": "time", "constraints": [
                    {"type": "CRCT_LENGTH", "numeric": {"max": 5}, "options": ["CRCO_TIME_DOMAIN"]}]}"#,
            ),
        ];
        let text = length_limits(&rules);
        assert_eq!(text.lines().count(), 2, "{text}");
        let read = crate::rules::length_rules(&ecad_model::Board::default(), &text);
        assert_eq!(read.len(), 2, "{text}");
        assert!(read[0].within_pairs && read[0].enabled);
        assert_eq!(read[0].name, "pair \"a\"");
        assert_eq!(read[0].tolerance, Some(100_000));
        assert!(!read[1].enabled && !read[1].within_pairs);
        assert_eq!(
            [read[1].min, read[1].max],
            [Some(20_000_000), Some(22_500_000)]
        );
    }

    fn plain(span: LayerSpan) -> NewVia<'static> {
        NewVia {
            diameter: 600_000,
            drill: 300_000,
            span: downwards(span),
            finish: None,
        }
    }

    /// KT-LIVE-10.1
    #[test]
    fn new_copper_as_messages() {
        let arc = Shape::Arc {
            center: Point::from_mm(1.0, 2.0),
            radius: 1_000_000,
            start_angle: 0.0,
            sweep: 90.0,
        };
        let item = track(Layer::Copper(2), 200_000, &arc, Some("A")).unwrap();
        assert_eq!(item.kind(), "Arc");
        assert_eq!(item.text("net.name"), "A");
        assert_eq!(item.enumeration("layer"), "BL_In2_Cu");
        let [x, y] = geometry::point(item.message("mid").unwrap());
        assert_eq!([x, y], [1_707_107, -2_707_107]);

        let span = LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::Copper(1),
        };
        let item = via(Point::ZERO, plain(span), [], None).unwrap();
        assert_eq!(item.enumeration("type"), "VT_BLIND");
        let backwards = LayerSpan {
            from: Layer::BOTTOM_COPPER,
            to: Layer::TOP_COPPER,
        };
        let item = via(Point::ZERO, plain(backwards), [], None).unwrap();
        assert_eq!(item.enumeration("type"), "VT_THROUGH");
        assert_eq!(item.enumeration("pad_stack.drill.start_layer"), "BL_F_Cu");
        let none = LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        };
        assert!(via(Point::ZERO, plain(none), [], None).is_err());
        assert!(
            track(
                Layer::SolderPaste(ecad_model::layer::Side::Top),
                1,
                &arc,
                None
            )
            .is_err()
        );
    }

    /// KT-LIVE-10.1
    #[test]
    fn a_new_via_carries_its_finish() {
        use ecad_edit::ViaFinish;
        use ecad_model::board::{ViaMask, ViaProtection};
        let finish = ViaFinish {
            mask: [ViaMask::Covered, ViaMask::Open { diameter: 700_000 }],
            protection: ViaProtection {
                filled: true,
                plugged: [true, false],
                ..ViaProtection::default()
            },
            layer_diameters: vec![(Layer::Copper(1), 500_000), (Layer::Copper(2), 0)],
        };
        let new = NewVia {
            finish: Some(&finish),
            ..plain(LayerSpan::THROUGH)
        };
        let copper = [
            Layer::TOP_COPPER,
            Layer::Copper(1),
            Layer::Copper(2),
            Layer::BOTTOM_COPPER,
        ];
        let item = via(Point::ZERO, new, copper, None).unwrap();
        for (field, value) in [
            ("front_outer_layers.solder_mask_mode", "SMM_MASKED"),
            ("back_outer_layers.solder_mask_mode", "SMM_UNMASKED"),
            ("front_outer_layers.plugging_mode", "VPM_PLUGGED"),
            ("back_outer_layers.covering_mode", "VCM_UNCOVERED"),
            ("drill.filled", "VDFM_FILLED"),
            ("drill.capped", "VDCM_UNCAPPED"),
            ("type", "PST_CUSTOM"),
            (
                "unconnected_layer_removal",
                "ULR_REMOVE_EXCEPT_START_AND_END",
            ),
        ] {
            assert_eq!(item.enumeration(&format!("pad_stack.{field}")), value);
        }
        let lands: Vec<_> = item
            .messages("pad_stack.copper_layers")
            .map(|l| (l.enumeration("layer"), l.int("size.x_nm")))
            .collect();
        let land = |layer: &str, size| (layer.to_owned(), size);
        assert_eq!(
            lands,
            [
                land("BL_F_Cu", 600_000),
                land("BL_In1_Cu", 500_000),
                land("BL_In2_Cu", 600_000),
                land("BL_B_Cu", 600_000),
            ]
        );
        // A plain one that says so is covered and open, whatever the board setup has.
        let planned = NewVia {
            finish: Some(&ViaFinish::default()),
            ..plain(LayerSpan::THROUGH)
        };
        let item = via(Point::ZERO, planned, copper, None).unwrap();
        for (field, value) in [
            ("front_outer_layers.solder_mask_mode", "SMM_MASKED"),
            ("back_outer_layers.solder_mask_mode", "SMM_MASKED"),
            ("front_outer_layers.plugging_mode", "VPM_UNPLUGGED"),
            ("drill.filled", "VDFM_UNFILLED"),
        ] {
            assert_eq!(item.enumeration(&format!("pad_stack.{field}")), value);
        }
        // One without a finish is as the board setup has it.
        let item = via(Point::ZERO, plain(LayerSpan::THROUGH), copper, None).unwrap();
        assert!(item.message("pad_stack.front_outer_layers").is_none());
    }
}
