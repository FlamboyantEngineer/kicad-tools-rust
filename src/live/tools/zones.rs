//! Tools for zones: copper pours, areas on other layers, and rule areas (KT-TOOLS-9).

pub(super) mod area;
mod hidden;
mod order;
mod settings;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value as Json, json};

use super::super::geometry::{Motion, point, try_transform};
use super::super::ops::items::{depth, is_on, net_filter, net_of, parts, reference};
use super::super::proto::Message;
use super::super::{ApiError, Board, item_id, to_mm};
use super::board::{to_edit, wanted_nets};
use super::items::{copper_layer, layer, layer_name, layers};
use super::{
    Args, Effect, Entry, Scope, Toolbox, delete, edit_step, fits, invalid, is_dry, nanometres_of,
    on_document, page, update, vector_nm,
};
use area::{Area, Corner, corners};
use hidden::{AllHidden, Hidden};
use order::{Rung, priorities};
use settings::{called, describe, is_filled_kind, is_rule_area, is_teardrop};

/// What `add_zones` and `edit_zones` take for one zone.
macro_rules! settings {
    () => {
        r#"
                "name": {"type": "string", "description": "No other zone may have it."},
                "net": {"type": "string", "description": "For copper. An empty text for no net."},
                "layers": {"type": "array", "items": {"type": "string"}, "description": "Such as F.Cu; *.Cu for every copper layer."},
                "outline": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "Corners [x, y] in mm."},
                "holes": {"type": "array", "items": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}}, "description": "Areas inside the outline that are not part of the zone, each as its corners."},
                "dx": {"type": "number"}, "dy": {"type": "number", "description": "Moves it."},
                "turn": {"type": "number", "description": "Turns it around its middle, counterclockwise."},
                "priority": {"type": "integer", "description": "From 0. Where zones overlap, the higher one gets the copper. reorder_zones sets it too."},
                "clearance": {"type": "number"},
                "min_width": {"type": "number", "description": "The thinnest copper."},
                "pads": {"enum": ["thermal", "solid", "none", "thermal_for_through_holes"], "description": "How pads of the net are joined."},
                "thermal_gap": {"type": "number"}, "spoke_width": {"type": "number"},
                "islands": {"enum": ["remove", "keep", "remove_small"], "description": "Copper that no pad of the net joins. remove_small removes what is below min_island_area."},
                "min_island_area": {"type": "number", "description": "In mm²."},
                "fill": {"enum": ["solid", "hatched", "thieving"], "description": "thieving is a pattern of loose copper on one layer, without a net."},
                "hatch": {"type": "object", "description": "For the fill hatched.", "properties": {
                    "width": {"type": "number"}, "gap": {"type": "number"}, "angle": {"type": "number"},
                    "min_hole": {"type": "number", "description": "Openings below this share of a whole one are filled, 0 to 1."},
                    "edge": {"enum": ["min_width", "hatch_width"], "description": "How wide the copper along the edge is."},
                    "offsets": {"type": "array", "items": {"type": "object", "properties": {
                        "layer": {"type": "string"}, "x": {"type": "number"}, "y": {"type": "number"}}, "required": ["layer"]}, "description": "Shifts the hatch on a layer."}}},
                "thieving": {"type": "object", "description": "For the fill thieving.", "properties": {
                    "pattern": {"enum": ["dots", "squares", "crosshatch"]},
                    "size": {"type": "number"}, "gap": {"type": "number"},
                    "line_width": {"type": "number", "description": "For crosshatch."},
                    "stagger": {"type": "boolean"}, "angle": {"type": "number"}}},
                "corner_smoothing": {"enum": ["none", "chamfer", "fillet"]},
                "corner_radius": {"type": "number"},
                "border": {"type": "object", "description": "How the editor draws the outline.", "properties": {
                    "style": {"enum": ["line", "edge", "full", "invisible"]},
                    "pitch": {"type": "number", "description": "0.1 to 2 mm."}}},
                "keep_out": {"type": "array", "items": {"enum": ["copper", "tracks", "vias", "pads", "footprints"]}, "description": "For a rule area."},
                "placement": {"type": "object", "description": "For a rule area that keeps the footprints of a sheet, component class or group together.", "properties": {
                    "source": {"enum": ["sheet", "component_class", "group"]},
                    "name": {"type": "string"}, "enabled": {"type": "boolean"}}}"#
    };
}

/// What every tool takes that changes the copper of zones.
macro_rules! refill {
    () => {
        r#",
            "refill": {"type": "boolean", "description": "Fill all zones again afterwards, a second undo step. Default true; it is left out when no copper changes. With false, changed zones have no copper until refill_zones."}"#
    };
}

macro_rules! include_locked {
    () => {
        r#",
            "include_locked": {"type": "boolean", "description": "Default false: changing a locked zone is an error. A zone stays locked afterwards when KiCad's window is open; without it KiCad unlocks what is changed, and the reply says so."}"#
    };
}

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "list_zones",
        description: "The zones of the open board with every setting, under the names that add_zones and edit_zones take: copper pours, areas on other layers and rule areas (keep-outs). In the order KiCad fills them, first the one that wins where two overlap. With the area of each fill and which zones it overlaps.",
        effect: Effect::Reads,
        scope: Scope::Board,
        properties: r#"
            "zones": {"type": "array", "items": {"type": "string"}, "description": "Names, patterns with * and ?, or ids."},
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns."},
            "layers": {"type": "array", "items": {"type": "string"}},
            "types": {"type": "array", "items": {"enum": ["copper", "graphic", "rule_area", "teardrop"]}, "description": "Teardrops are only counted unless this or zones names them."},
            "outlines": {"type": "boolean", "description": "Give the corners and holes too. Default false."},
            "in_footprints": {"type": "boolean", "description": "Give the zones that belong to footprints too, without their place. Default false."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 50."}"#,
        required: &[],
        run: list,
    },
    Entry {
        name: "add_zones",
        description: "Add copper zones, areas on other layers, or rule areas that keep copper, tracks, vias, pads or footprints out or place footprints, and fill them. Each needs layers and an outline: its corners, a drawn shape, the whole board, or that of a zone it is like. Without a priority a zone gets the first that no zone has.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: concat!(
            r#"
            "zones": {"type": "array", "items": {"type": "object", "properties": {
                "like": {"type": "string", "description": "Name or id of a zone to copy: its settings, and its outline and layers unless given."},
                "outline_from": {"type": "string", "description": "Id of a closed polygon, rectangle or circle on the board to take the outline from."},
                "covers_board": {"type": "boolean", "description": "The box around the board's edge. KiCad keeps the copper inside the edge."},"#,
            settings!(),
            r#"}}}"#,
            refill!()
        ),
        required: &["zones"],
        run: add,
    },
    Entry {
        name: "edit_zones",
        description: "Change and delete zones in one undo step, and fill all zones again. Each change names its zones and gives only what is to be different. Use list_zones first.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: concat!(
            r#"
            "changes": {"type": "array", "items": {"type": "object", "properties": {
                "zones": {"type": "array", "items": {"type": "string"}, "description": "Names, patterns with * and ?, or ids."},
                "cut_outs": {"type": "array", "items": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}}, "description": "Areas to take away, each as its corners. A zone that falls apart becomes several."},
                "locked": {"type": "boolean", "description": "true needs KiCad's window."},"#,
            settings!(),
            r#"}, "required": ["zones"]}},
            "delete": {"type": "array", "items": {"type": "string"}, "description": "Zones to delete: names, patterns or ids."}"#,
            include_locked!(),
            refill!()
        ),
        required: &[],
        run: edit,
    },
    Entry {
        name: "reorder_zones",
        description: "Change which zones win where they overlap, and fill again. Give one of: order, a list of zones from first to last, which then take the places these zones have now; move, with to, above or below; or automatic, which puts the zone with more pads and vias of its net in the overlap first, else the smaller one. As few priorities as possible change. The reply gives the new order.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: concat!(
            r#"
            "order": {"type": "array", "items": {"type": "string"}, "description": "Names or ids. The first is filled first and wins."},
            "move": {"type": "string", "description": "Name or id of one zone."},
            "to": {"enum": ["top", "up", "down", "bottom"], "description": "up and down pass the next zone that it overlaps."},
            "above": {"type": "string", "description": "Name or id of the zone to win over."},
            "below": {"type": "string"},
            "automatic": {"type": "boolean"}"#,
            include_locked!(),
            refill!()
        ),
        required: &[],
        run: reorder,
    },
    Entry {
        name: "merge_zones",
        description: "Join zones that overlap or touch into one, and fill again. They need the same net, layers and type. The first one stays, with its settings and the highest priority of all; the others go.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: concat!(
            r#"
            "zones": {"type": "array", "items": {"type": "string"}, "description": "Names, patterns or ids; two or more zones."}"#,
            include_locked!(),
            refill!()
        ),
        required: &["zones"],
        run: merge,
    },
    Entry {
        name: "refill_zones",
        description: "Fill the copper zones of the open board again and wait for it, or with unfill take their copper away. The reply gives the area of each fill.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: concat!(
            r#"
            "description": null,
            "zones": {"type": "array", "items": {"type": "string"}, "description": "Names, patterns or ids. Default all. Filling only some leaves the others as they were, also where they overlap."},
            "unfill": {"type": "boolean"}"#,
            include_locked!()
        ),
        required: &[],
        run: refill,
    },
];

/// The zones of a board that are not in footprints, with what the API leaves out of them.
struct Zones {
    all: Vec<Message>,
    hidden: AllHidden,
}

impl Zones {
    fn read(board: &Board) -> Result<Self, ApiError> {
        let mut all = board.items(&["KOT_PCB_ZONE"])?;
        all.sort_by_key(|z| Reverse(rank(z)));
        let hidden = if all.is_empty() {
            AllHidden::new()
        } else {
            hidden::read(board)?
        };
        Ok(Self { all, hidden })
    }

    fn hidden(&self, zone: &Message) -> Hidden {
        hidden::of(&self.hidden, zone)
    }

    /// The places in `all` of the zones that names, patterns and ids name. One that fits none is an error.
    fn named(&self, names: &[&str]) -> Result<Vec<usize>, ApiError> {
        let mut out = Vec::new();
        for name in names {
            let of = |fit: &dyn Fn(&Message) -> bool| -> Vec<usize> {
                let all = self.all.iter().enumerate();
                all.filter(|(_, z)| fit(z)).map(|(at, _)| at).collect()
            };
            let mut found = of(&|z| item_id(z).eq_ignore_ascii_case(name));
            if found.is_empty() && !name.is_empty() {
                found = of(&|z| !is_teardrop(z) && z.text("name") == *name);
            }
            if found.is_empty() && name.contains(['*', '?']) {
                found = of(&|z| !is_teardrop(z) && fits(name, z.text("name")));
            }
            if found.is_empty() {
                return Err(invalid(format!("there is no zone {name}")));
            }
            for at in found {
                if !out.contains(&at) {
                    out.push(at);
                }
            }
        }
        Ok(out)
    }

    fn one(&self, name: &str) -> Result<usize, ApiError> {
        match self.named(&[name])?.as_slice() {
            [one] => Ok(*one),
            several => Err(invalid(format!(
                "{} zones are named {name}: give an id",
                several.len()
            ))),
        }
    }

    /// Refuses zones that are locked, and teardrops, which KiCad makes itself.
    fn check_free(&self, zones: &[usize], include_locked: bool) -> Result<(), ApiError> {
        for zone in zones.iter().filter_map(|at| self.all.get(*at)) {
            if is_teardrop(zone) {
                return Err(invalid(format!(
                    "{} is a teardrop: KiCad makes those from the settings of pads and vias",
                    called(zone)
                )));
            }
            if self.hidden(zone).locked && !include_locked {
                return Err(invalid(format!(
                    "{} is locked: use include_locked to change it all the same",
                    called(zone)
                )));
            }
        }
        Ok(())
    }

    /// The first priority that no zone has, as KiCad gives new zones.
    fn unused_priority(&self, others: &[Message]) -> i64 {
        let all = self.all.iter().chain(others);
        let used: BTreeSet<_> = all
            .filter(|z| is_filled_kind(z))
            .map(|z| z.int("priority"))
            .collect();
        (0..=used.len() as i64)
            .find(|p| !used.contains(p))
            .unwrap_or_default()
    }
}

/// Where a zone is in the order of KiCad's filler, the higher the earlier.
/// Rule areas are not filled and come last.
fn rank(zone: &Message) -> (bool, bool, i64, String) {
    let id = item_id(zone).to_lowercase();
    let drop = is_teardrop(zone);
    (drop, is_filled_kind(zone), zone.int("priority"), id)
}

fn outline_of(zone: &Message) -> Area {
    zone.message("outline").map(Area::of).unwrap_or_default()
}

/// The filled area on each layer in mm², and in how many pieces.
fn fills(zone: &Message) -> Json {
    let mut out = json!({});
    for fill in zone.messages("filled_polygons") {
        let Some(shapes) = fill.message("shapes") else {
            continue;
        };
        let (size, pieces) = area::size_of(shapes);
        if pieces > 0 {
            let layer = layer_name(&fill.enumeration("layer"));
            out[layer] = json!({ "area": mm2(size), "pieces": pieces });
        }
    }
    out
}

/// Square nanometres as mm² with three digits.
fn mm2(size: f64) -> f64 {
    (size / 1e9).round() / 1e3
}

fn without_fill(zone: &mut Message) {
    zone.clear("filled_polygons").set("filled", false);
}

/// A zone in a few words, for the answer of a tool that changed it.
fn brief(zone: &Message) -> Json {
    let layers: Vec<_> = zone.enums("layers").iter().map(|l| layer_name(l)).collect();
    let mut out = json!({ "type": settings::kind(zone), "layers": layers });
    // A new one has no id in a dry run.
    if !item_id(zone).is_empty() {
        out["id"] = json!(item_id(zone));
    }
    if !zone.text("name").is_empty() {
        out["name"] = json!(zone.text("name"));
    }
    if is_filled_kind(zone) {
        out["priority"] = json!(zone.int("priority"));
        if !net_of(zone).is_empty() {
            out["net"] = json!(net_of(zone));
        }
    }
    out
}

// ---- Looking ----

fn list(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = kicad.board()?;
    let zones = Zones::read(&board)?;
    let named = zones.named(&args.filter("zones")?)?;
    let nets = wanted_nets(&board, args)?;
    let of_net = net_filter(&nets);
    let on = layers(&board, &args.filter("layers")?)?;
    let types = args.filter("types")?;
    let outlines = args.flag("outlines")?.unwrap_or(false);
    let wanted = |zone: &Message| {
        (nets.is_empty() || of_net(net_of(zone)))
            && (on.is_empty() || is_on(zone, &on))
            && (types.is_empty() || types.iter().any(|t| settings::kind(zone) == **t))
    };
    let areas: Vec<_> = zones.all.iter().map(outline_of).collect();
    let mut rows = Vec::new();
    let mut teardrops = 0;
    for (at, zone) in zones.all.iter().enumerate() {
        if !wanted(zone) || !named.is_empty() && !named.contains(&at) {
            continue;
        }
        if is_teardrop(zone) && named.is_empty() && types.is_empty() {
            teardrops += 1;
            continue;
        }
        let mut row = describe(zone, &zones.hidden(zone));
        let mut put = |key: &str, value| row.insert(key.to_owned(), value);
        let area = &areas[at];
        put(
            "box",
            json!(area.bounds().map(|b| b.map(|n| to_mm(n as i64)))),
        );
        put("area", json!(mm2(area.size())));
        if !is_rule_area(zone) {
            put("filled", fills(zone));
            let over = overlaps(&zones.all, &areas, at);
            if !over.is_empty() {
                put("overlaps", json!(over));
            }
        }
        if outlines {
            put("outline", outline_json(zone, false));
            put("holes", outline_json(zone, true));
            let arcs = zone.message("outline").map_or(0, area::arcs);
            if arcs > 0 {
                put("arcs", json!(arcs));
            }
        }
        rows.push(Json::Object(row));
    }
    if args.flag("in_footprints")? == Some(true) {
        for (_, footprint) in board.footprints()? {
            for zone in parts(&footprint, "Zone").filter(&wanted) {
                let mut row = describe(&zone, &zones.hidden(&zone));
                row.insert("footprint".into(), json!(reference(&footprint)));
                rows.push(Json::Object(row));
            }
        }
    }
    let mut out = page(args, "zones", rows, 50)?;
    if teardrops > 0 {
        out["teardrops"] = json!(teardrops);
    }
    Ok(out)
}

/// The corners of the outline, or of each hole.
fn outline_json(zone: &Message, holes: bool) -> Json {
    let line = |l: &Message| settings::corner_list(&area::corners_of(l));
    if holes {
        return zone.messages("outline.polygons.holes").map(line).collect();
    }
    let mut lines: Vec<_> = zone
        .messages("outline.polygons.outline")
        .map(line)
        .collect();
    if lines.len() == 1 {
        lines.remove(0)
    } else {
        json!(lines)
    }
}

/// The zones that share area and a layer with the one at `at`, in the order of filling.
fn overlaps(all: &[Message], areas: &[Area], at: usize) -> Vec<Json> {
    let zone = &all[at];
    let mut out = Vec::new();
    for (other, area) in areas.iter().enumerate() {
        let them = &all[other];
        if other == at || !is_filled_kind(them) || !is_filled_kind(zone) {
            continue;
        }
        let shared = shared_layers(zone, them);
        if shared.is_empty() {
            continue;
        }
        let common = areas[at].common(area).size();
        if common == 0.0 {
            continue;
        }
        let names: Vec<_> = shared.iter().map(|l| layer_name(l)).collect();
        let mut row = json!({ "id": item_id(them), "layers": names, "area": mm2(common) });
        if !them.text("name").is_empty() {
            row["name"] = json!(them.text("name"));
        }
        row["net"] = json!(net_of(them));
        // `all` is in the order of filling.
        row["wins"] = json!(other < at);
        out.push(row);
    }
    out
}

fn shared_layers(a: &Message, b: &Message) -> Vec<String> {
    let of_b = b.enums("layers");
    let mut shared = a.enums("layers");
    shared.retain(|l| of_b.contains(l));
    shared
}

// ---- Places ----

/// The holes of a zone. An error says which one is none.
fn lists(given: &Args, key: &str) -> Result<Vec<Vec<Corner>>, ApiError> {
    let given = given.point_lists(key)?.into_iter().enumerate();
    given
        .map(|(at, points)| {
            let key = format!("{key}[{at}]");
            let points = points.into_iter().map(|p| nanometres_of(&key, p));
            let points = points.collect::<Result<Vec<_>, _>>()?;
            corners(points).map_err(|e| invalid(format!("{key}: {e}")))
        })
        .collect()
}

/// Gives a zone a new outline with holes, new holes, or neither.
fn shape(zone: &mut Message, given: &Args) -> Result<(), ApiError> {
    if given.get("outline").is_some() {
        let points = corners(given.places("outline")?)?;
        area::one_area(&points)?;
        zone.clear("outline");
        zone.set("outline.polygons", area::polygon(&points));
    }
    if given.get("holes").is_none() {
        return Ok(());
    }
    let holes = lists(given, "holes")?;
    let whole: Vec<_> = zone.messages("outline.polygons").cloned().collect();
    let [polygon] = whole.as_slice() else {
        return Err(invalid(format!(
            "holes: {} has no single outline: give the outline too",
            called(zone)
        )));
    };
    let mut polygon = polygon.clone();
    polygon.clear("holes");
    for hole in &holes {
        polygon.push("holes", area::closed_line(hole));
    }
    zone.clear("outline");
    zone.set("outline.polygons", polygon);
    Ok(())
}

/// Moves and turns a zone.
fn shift(zone: &mut Message, given: &Args) -> Result<(), ApiError> {
    let shift = [
        given.length("dx")?.unwrap_or(0),
        given.length("dy")?.unwrap_or(0),
    ];
    let angle = given.number("turn")?.unwrap_or(0.0);
    if shift == [0, 0] && angle == 0.0 {
        return Ok(());
    }
    let area = outline_of(zone);
    let [left, top, right, bottom] = area.bounds().unwrap_or_default();
    let center = [left.midpoint(right), top.midpoint(bottom)].map(|n| n.round() as i64);
    let motion = Motion {
        center,
        angle,
        shift,
    };
    try_transform(zone, &motion)?;
    let [left, top, right, bottom] = outline_of(zone).bounds().unwrap_or_default();
    for corner in [[left, top], [right, bottom]] {
        on_document("a corner of the zone", corner.map(|n| n as i64))?;
    }
    Ok(())
}

/// The board's layers, asked for once.
struct Stack<'a> {
    board: &'a Board,
    enabled: Vec<String>,
}

impl<'a> Stack<'a> {
    fn read(board: &'a Board) -> Result<Self, ApiError> {
        let (_, enabled) = board.layers()?;
        Ok(Self { board, enabled })
    }

    /// The layers of the argument `layers` for a zone: `wants_copper` when it is one with a net.
    fn of(&self, given: &Args, wants_copper: bool) -> Result<Vec<String>, ApiError> {
        let mut out: Vec<String> = Vec::new();
        for name in given.filter("layers")? {
            let found = if name == "*.Cu" {
                let copper = self.enabled.iter().filter(|l| depth(l).is_some());
                copper.cloned().collect()
            } else if wants_copper {
                vec![copper_layer(self.board, name)?]
            } else {
                vec![layer(self.board, name)?]
            };
            for layer in found {
                if !self.enabled.contains(&layer) {
                    return Err(invalid(format!("the board does not use the layer {name}")));
                }
                if !out.contains(&layer) {
                    out.push(layer);
                }
            }
        }
        Ok(out)
    }
}

/// The closed outline of a drawn shape.
fn outline_from(board: &Board, id: &str) -> Result<Message, ApiError> {
    let found = super::existing(board, &[id])?;
    let shape = found.first().filter(|s| s.kind() == "BoardGraphicShape");
    let shape = shape.ok_or_else(|| invalid(format!("outline_from: {id} is no drawn shape")))?;
    let set = Message::new("common.types.PolySet");
    let place = |field: &str| shape.message(field).map(point).unwrap_or_default();
    if shape.has("shape.polygon") {
        let polygons = shape.messages("shape.polygon.polygons").cloned();
        return Ok(set.with_all("polygons", polygons));
    }
    if shape.has("shape.rectangle") {
        let ([l, t], [r, b]) = (
            place("shape.rectangle.top_left"),
            place("shape.rectangle.bottom_right"),
        );
        let points = corners(vec![[l, t], [r, t], [r, b], [l, b]])?;
        return Ok(set.with("polygons", area::polygon(&points)));
    }
    if shape.has("shape.circle") {
        let ([x, y], [px, py]) = (
            place("shape.circle.center"),
            place("shape.circle.radius_point"),
        );
        let radius = ((px - x) as f64).hypot((py - y) as f64).round() as i64;
        let half = |from: i64, by: i64| {
            let arc = Message::new("common.types.ArcStartMidEnd")
                .with("start", vector_nm([x + from, y]))
                .with("mid", vector_nm([x, y + by]))
                .with("end", vector_nm([x - from, y]));
            Message::new("common.types.PolyLineNode").with("arc", arc)
        };
        let line = Message::new("common.types.PolyLine")
            .with_all("nodes", [half(radius, radius), half(-radius, -radius)])
            .with("closed", true);
        return Ok(set.with(
            "polygons",
            Message::new("common.types.PolygonWithHoles").with("outline", line),
        ));
    }
    Err(invalid(format!(
        "outline_from: {id} is not a polygon, a rectangle or a circle"
    )))
}

/// The box around what is drawn on the board's edge.
fn board_box(board: &Board) -> Result<Vec<Corner>, ApiError> {
    let edge = ["BL_Edge_Cuts".to_owned()];
    let mut shapes = board.items(&["KOT_PCB_SHAPE"])?;
    shapes.retain(|s| is_on(s, &edge));
    let ids: Vec<_> = shapes.iter().map(item_id).collect();
    let boxes = if ids.is_empty() {
        Vec::new()
    } else {
        board.bounds(&ids, false)?
    };
    let around = boxes.into_iter().map(|(_, b)| b).reduce(|a, b| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    });
    let [l, t, r, b] =
        around.ok_or_else(|| invalid("covers_board: nothing is drawn on Edge.Cuts"))?;
    let points = [[l, t], [r, t], [r, b], [l, b]].map(|p| nanometres_of("the board's edge", p));
    corners(points.into_iter().collect::<Result<_, _>>()?)
}

// ---- Changing ----

/// The nets of the board when a zone of the list names one.
fn nets_for(board: &Board, given: &[Args]) -> Result<Vec<Message>, ApiError> {
    if given.iter().any(|z| z.get("net").is_some()) {
        return board.nets(&[]);
    }
    Ok(Vec::new())
}

/// Refuses a name that two zones would have.
fn check_names<'a>(zones: impl Iterator<Item = (bool, &'a Message)>) -> Result<(), ApiError> {
    let mut names: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    for (changed, zone) in zones.filter(|(_, z)| !z.text("name").is_empty() && !is_teardrop(z)) {
        let entry = names.entry(zone.text("name")).or_default();
        *entry = (entry.0 + 1, entry.1 || changed);
    }
    let taken = names
        .iter()
        .find(|(_, (count, changed))| *count > 1 && *changed);
    taken.map_or(Ok(()), |(name, _)| {
        Err(invalid(format!("more than one zone would be named {name}")))
    })
}

fn add(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let given = args.objects("zones")?;
    if given.is_empty() {
        return Err(invalid("there are no zones to add"));
    }
    let nets = nets_for(&board, &given)?;
    let zones = Zones::read(&board)?;
    let stack = Stack::read(&board)?;
    let mut items: Vec<Message> = Vec::new();
    for zone in &given {
        let item = new_one(&board, zone, &zones, &stack, &nets, &items)?;
        items.push(item);
    }
    let old = zones.all.iter().map(|z| (false, z));
    let named = given.iter().map(|z| z.get("name").is_some());
    check_names(old.chain(named.zip(&items)))?;
    let mut ids = Vec::new();
    let done = edit_step(&board, args, "Add zones", || {
        if is_dry(args)? {
            return Ok(json!({ "created": items.iter().map(brief).collect::<Vec<_>>() }));
        }
        let made = board.create(&items)?;
        ids.extend(made.iter().map(|z| item_id(z).to_owned()));
        Ok(json!({ "created": made.iter().map(brief).collect::<Vec<_>>() }))
    })?;
    let copper = items.iter().any(affects_copper);
    finish(
        &board,
        args,
        done,
        After {
            ids,
            copper,
            ..After::default()
        },
    )
}

/// Whether the fills of a board depend on a zone.
fn affects_copper(zone: &Message) -> bool {
    !is_rule_area(zone) || zone.flag("rule_area_settings.keepout_copper")
}

/// One zone of `add_zones`.
fn new_one(
    board: &Board,
    given: &Args,
    zones: &Zones,
    stack: &Stack,
    nets: &[Message],
    others: &[Message],
) -> Result<Message, ApiError> {
    let like = given.text("like")?.map(|n| zones.one(n)).transpose()?;
    zones.check_free(like.as_slice(), true)?;
    let like = like.and_then(|at| zones.all.get(at));
    let is_rule = given.get("keep_out").is_some() || given.get("placement").is_some();
    let is_copper = !is_rule && given.get("net").is_some();
    // An empty list of what to keep out fits nothing.
    given.filter("keep_out")?;
    let on = stack.of(given, is_copper)?;
    let mut item = if let Some(like) = like {
        let mut copy = like.clone();
        copy.clear("id").clear("name").clear("locked");
        without_fill(&mut copy);
        copy
    } else {
        let copper = on.iter().filter(|l| depth(l).is_some()).count();
        settings::new_zone(match copper {
            _ if is_rule => "ZT_RULE_AREA",
            0 if !on.is_empty() => "ZT_GRAPHICAL",
            n if n < on.len() => {
                return Err(invalid(
                    "a zone is on copper layers or on others: add one for each",
                ));
            }
            _ => "ZT_COPPER",
        })
    };
    if !on.is_empty() {
        item.clear("layers");
        for layer in on {
            item.push("layers", layer);
        }
    }
    if item.enums("layers").is_empty() {
        return Err(invalid("a zone needs layers"));
    }
    if is_filled_kind(&item) {
        item.set("priority", zones.unused_priority(others));
    }
    let ways = ["outline", "outline_from"].into_iter();
    let ways = ways.filter(|k| given.get(k).is_some()).count();
    let covers = given.flag("covers_board")? == Some(true);
    if ways + usize::from(covers) > 1 {
        return Err(invalid(
            "give one of outline, outline_from and covers_board",
        ));
    }
    if let Some(id) = given.text("outline_from")? {
        item.set("outline", outline_from(board, id)?);
    } else if covers {
        item.clear("outline");
        item.set("outline.polygons", area::polygon(&board_box(board)?));
    }
    shape(&mut item, given)?;
    if item.list("outline.polygons").is_empty() {
        return Err(invalid(
            "a zone needs an outline: give outline, outline_from, covers_board or like",
        ));
    }
    shift(&mut item, given)?;
    settings::apply(&mut item, given, nets)?;
    let wants_net = item.enumeration("type") == "ZT_COPPER" && like.is_none();
    if wants_net && given.get("net").is_none() && given.text("fill")? != Some("thieving") {
        return Err(invalid("net is missing: give an empty text for no net"));
    }
    check_layers(&item)?;
    Ok(item)
}

/// Refuses a zone whose layers do not go with its type.
fn check_layers(zone: &Message) -> Result<(), ApiError> {
    let copper = zone.enumeration("type") == "ZT_COPPER";
    let wrong = |l: &&String| !is_rule_area(zone) && depth(l).is_some() != copper;
    if let Some(layer) = zone.enums("layers").iter().find(wrong) {
        let what = if copper { "not a" } else { "a" };
        return Err(invalid(format!(
            "{} is {what} copper layer, which {} cannot be on",
            layer_name(layer),
            called(zone)
        )));
    }
    Ok(())
}

fn edit(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let changes = args.objects("changes")?;
    let gone = args.filter("delete")?;
    if changes.is_empty() && gone.is_empty() {
        return Err(invalid("nothing to change or delete"));
    }
    let nets = nets_for(&board, &changes)?;
    let zones = Zones::read(&board)?;
    let include_locked = args.flag("include_locked")?.unwrap_or(false);
    let gone = zones.named(&gone)?;
    zones.check_free(&gone, include_locked)?;
    let mut after = After::default();
    let mut new = zones.all.clone();
    let mut pieces = Vec::new();
    let mut stack = None;
    let mut to_lock: BTreeMap<usize, bool> = BTreeMap::new();
    for change in &changes {
        if change.0.iter().all(|(k, v)| k == "zones" || v.is_null()) {
            return Err(invalid("a change says nothing to change"));
        }
        let places = zones.named(&change.filter("zones")?)?;
        if places.is_empty() {
            return Err(invalid("a change names no zones"));
        }
        let single = ["outline", "name"].into_iter();
        if let Some(key) = single
            .filter(|k| change.get(k).is_some())
            .find(|_| places.len() > 1)
        {
            return Err(invalid(format!(
                "{key} is for one zone, and the change names {}",
                places.len()
            )));
        }
        let locked = change.flag("locked")?;
        zones.check_free(&places, include_locked || locked.is_some())?;
        let cuts = lists(change, "cut_outs")?;
        for at in places {
            if gone.contains(&at) {
                return Err(invalid(format!(
                    "{} is to be changed and deleted",
                    called(&zones.all[at])
                )));
            }
            to_lock.extend(locked.map(|locked| (at, locked)));
            let zone = &mut new[at];
            let before = zone.clone();
            if change.get("layers").is_some() {
                let stack = match &mut stack {
                    Some(stack) => stack,
                    none => none.insert(Stack::read(&board)?),
                };
                let on = stack.of(change, false)?;
                zone.clear("layers");
                for layer in on {
                    zone.push("layers", layer);
                }
                check_layers(zone)?;
            }
            shape(zone, change)?;
            shift(zone, change)?;
            settings::apply(zone, change, &nets)?;
            let copper = settings::changes_copper(change)
                || zone.message("outline") != before.message("outline");
            for piece in cut(zone, &cuts)? {
                pieces.push(piece);
            }
            if (copper || !cuts.is_empty()) && *zone != before {
                after.copper |= affects_copper(zone) || affects_copper(&before);
                without_fill(zone);
            }
        }
    }
    let kept = |at: &usize| !gone.contains(at);
    let renamed = new.iter().zip(&zones.all).enumerate();
    let renamed = renamed.filter(|(at, _)| kept(at));
    check_names(renamed.map(|(_, (n, o))| (n.text("name") != o.text("name"), n)))?;
    after.copper |= gone.iter().any(|at| affects_copper(&zones.all[*at]));

    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    for (at, (new, old)) in new.into_iter().zip(&zones.all).enumerate() {
        let was = zones.hidden(old).locked;
        let wish = to_lock.get(&at).copied();
        let touched = new != *old || (was && wish == Some(false));
        if wish.unwrap_or(was) && (touched || !was) {
            after.lock.push(item_id(old).to_owned());
        }
        if touched {
            changed.push(new);
        } else if wish.is_some_and(|w| w != was) {
            after.ids.push(item_id(old).to_owned());
        } else if is_named(&changes, &zones, at) {
            unchanged.push(called(old));
        }
    }
    if to_lock.values().any(|locked| *locked) {
        needs_window(&board)?;
    }
    let gone: Vec<_> = gone.iter().map(|at| &zones.all[*at]).collect();
    write(
        &board,
        args,
        &zones,
        "Edit zones",
        after,
        Step {
            changed,
            pieces,
            gone,
            unchanged,
        },
    )
}

/// Whether a change names the zone at `at`.
fn is_named(changes: &[Args], zones: &Zones, at: usize) -> bool {
    changes.iter().any(|c| {
        let names = c.texts("zones").unwrap_or_default();
        zones.named(&names).is_ok_and(|places| places.contains(&at))
    })
}

/// Takes areas from a zone and gives what fell off as zones of their own.
fn cut(zone: &mut Message, cuts: &[Vec<Corner>]) -> Result<Vec<Message>, ApiError> {
    if cuts.is_empty() {
        return Ok(Vec::new());
    }
    let mut area = outline_of(zone);
    for (at, cut) in cuts.iter().enumerate() {
        let cut = Area::inside(cut);
        if area.common(&cut).is_empty() {
            return Err(invalid(format!(
                "cut_outs[{at}] does not reach {}",
                called(zone)
            )));
        }
        area = area.minus(&cut);
    }
    let mut parts = area.parts().into_iter();
    let first = parts.next().ok_or_else(|| {
        invalid(format!(
            "nothing of {} is left: delete it instead",
            called(zone)
        ))
    })?;
    zone.set("outline", first.message());
    let others = parts.map(|part| {
        let mut piece = zone.clone();
        piece.clear("id").clear("name").clear("locked");
        without_fill(&mut piece);
        piece.set("outline", part.message());
        piece
    });
    Ok(others.collect())
}

/// What one undo step does.
#[derive(Default)]
struct Step<'a> {
    changed: Vec<Message>,
    pieces: Vec<Message>,
    gone: Vec<&'a Message>,
    unchanged: Vec<String>,
}

/// What is to do after the undo step.
#[derive(Default)]
struct After {
    /// Zones to lock again, because KiCad unlocked them.
    lock: Vec<String>,
    /// Zones the answer is about.
    ids: Vec<String>,
    /// Whether the fills are out of date.
    copper: bool,
    notes: Vec<String>,
}

fn write(
    board: &Board,
    args: &Args,
    zones: &Zones,
    title: &str,
    mut after: After,
    step: Step,
) -> Result<Json, ApiError> {
    let Step {
        changed,
        pieces,
        gone,
        unchanged,
    } = step;
    after.notes.extend(lost(&zones.hidden, &changed));
    after
        .ids
        .extend(changed.iter().map(|z| item_id(z).to_owned()));
    let mut out = json!({ "applied": false });
    if !changed.is_empty() || !pieces.is_empty() || !gone.is_empty() {
        let ids = &mut after.ids;
        out = edit_step(board, args, title, || {
            let mut out = json!({});
            if !gone.is_empty() {
                let ids: Vec<_> = gone.iter().map(|z| item_id(z)).collect();
                delete(board, args, &ids)?;
                out["deleted"] = gone.iter().map(|z| brief(z)).collect();
            }
            if !pieces.is_empty() {
                let made = if is_dry(args)? {
                    pieces
                } else {
                    board.create(&pieces)?
                };
                ids.extend(made.iter().map(|z| item_id(z).to_owned()));
                out["created"] = made.iter().map(brief).collect();
            }
            if !changed.is_empty() {
                let done = update(board, args, changed)?;
                out["changed"] = done.iter().map(brief).collect();
            }
            Ok(out)
        })?;
    } else {
        after.copper = false;
    }
    if !unchanged.is_empty() {
        out["unchanged"] = json!(unchanged);
    }
    finish(board, args, out, after)
}

/// What the API takes from zones that are changed, in words.
fn lost(hidden: &AllHidden, changed: &[Message]) -> Vec<String> {
    let of = |zone: &Message| {
        let lost = hidden::of(hidden, zone).lost();
        (!lost.is_empty()).then(|| {
            format!(
                "KiCad's API cannot keep {} of {}: set it again in KiCad",
                lost.join(" and "),
                called(zone)
            )
        })
    };
    changed.iter().filter_map(of).collect()
}

/// What `edit_items` has to say about zones it is about to change.
pub(super) fn notes_on(board: &Board, changed: &[Message]) -> Result<Vec<String>, ApiError> {
    if !changed.iter().any(|i| i.kind() == "Zone") {
        return Ok(Vec::new());
    }
    let hidden = hidden::read(board)?;
    let zones: Vec<_> = changed
        .iter()
        .filter(|i| i.kind() == "Zone")
        .cloned()
        .collect();
    let mut notes = lost(&hidden, &zones);
    for zone in zones.iter().filter(|z| hidden::of(&hidden, z).locked) {
        notes.push(format!(
            "{} was locked, and KiCad's API unlocks a zone that it changes: edit_zones locks it again",
            called(zone)
        ));
    }
    Ok(notes)
}

/// Locks, fills and reports, once the changes are on the board. What fails here is a note: the step stays.
fn finish(board: &Board, args: &Args, mut out: Json, after: After) -> Result<Json, ApiError> {
    let After {
        lock,
        ids,
        copper,
        mut notes,
    } = after;
    let dry = is_dry(args)?;
    if !dry && !lock.is_empty() {
        out["applied"] = json!(true);
        if let Err(e) = set_lock(board, &lock) {
            notes.push(format!(
                "these zones are not locked now, because KiCad locks only with its window: {} ({e})",
                lock.join(", ")
            ));
        }
    }
    if copper && !dry {
        if args.flag("refill")?.unwrap_or(true) {
            match board.refill_zones(&[]) {
                Ok(()) => out["filled"] = filled(board, &ids)?,
                Err(e) => notes.push(format!(
                    "the zones are not filled again: {e}. Use refill_zones"
                )),
            }
        } else {
            notes.push("the changed zones have no copper until refill_zones".into());
        }
    }
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    Ok(out)
}

/// What is filled now in these zones.
fn filled(board: &Board, ids: &[String]) -> Result<Json, ApiError> {
    if ids.is_empty() {
        return Ok(json!([]));
    }
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    let mut found = board.items_by_id(&ids)?;
    found.retain(is_filled_kind);
    Ok(found.iter().map(fill_row).collect())
}

fn fill_row(zone: &Message) -> Json {
    let mut row = json!({ "id": item_id(zone), "layers": fills(zone) });
    if !zone.text("name").is_empty() {
        row["name"] = json!(zone.text("name"));
    }
    row
}

fn needs_window(board: &Board) -> Result<(), ApiError> {
    board.selection(&[]).map(drop).map_err(|e| {
        invalid(format!(
            "KiCad can lock a zone only with its window open ({e})"
        ))
    })
}

/// Locks zones with the action of the editor, which works on the selection. The selection is as before then.
fn set_lock(board: &Board, ids: &[String]) -> Result<(), ApiError> {
    let before = board.selection(&[])?;
    let zones: Vec<_> = ids.iter().map(String::as_str).collect();
    board.clear_selection()?;
    let locked = (|| {
        board.select(&zones)?;
        let status = board.client().run_action("pcbnew.EditorControl.lock")?;
        if status != "RAS_OK" {
            return Err(invalid(format!("the action to lock gave {status}")));
        }
        let hidden = hidden::read(board)?;
        let open: Vec<_> = zones
            .iter()
            .filter(|id| !hidden.get(&id.to_lowercase()).is_some_and(|h| h.locked))
            .copied()
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        Err(invalid(format!("KiCad did not lock {}", open.join(", "))))
    })();
    board.clear_selection()?;
    let before: Vec<_> = before.iter().map(item_id).collect();
    if !before.is_empty() {
        board.select(&before)?;
    }
    locked
}

// ---- The order ----

/// Zones that are filled, with their areas, the last to be filled first.
struct Ladder<'a> {
    zones: Vec<(&'a Message, Area)>,
}

impl Ladder<'_> {
    fn place(&self, zone: &Message) -> Result<usize, ApiError> {
        let id = item_id(zone);
        let found = self.zones.iter().position(|(z, _)| item_id(z) == id);
        found.ok_or_else(|| {
            invalid(format!(
                "{} is not filled, so it has no place in the order",
                called(zone)
            ))
        })
    }

    fn overlap(&self, a: usize, b: usize) -> Area {
        let ((zone, area), (other, over)) = (&self.zones[a], &self.zones[b]);
        if shared_layers(zone, other).is_empty() {
            return Area::default();
        }
        area.common(over)
    }

    /// The zones that have their number in common with the one at `at`.
    fn level(&self, at: usize) -> std::ops::Range<usize> {
        let number = self.zones[at].0.int("priority");
        let below = self
            .zones
            .partition_point(|(z, _)| z.int("priority") < number);
        let upto = self
            .zones
            .partition_point(|(z, _)| z.int("priority") <= number);
        below..upto
    }

    /// The order in which the first is filled last, for the arguments of `reorder_zones`, and which zones
    /// were put there.
    fn wanted(
        &self,
        board: &Board,
        zones: &Zones,
        args: &Args,
    ) -> Result<(Vec<usize>, Vec<usize>), ApiError> {
        let find = |name: &str| self.place(&zones.all[zones.one(name)?]);
        let mut order: Vec<usize> = (0..self.zones.len()).collect();
        let listed = args.filter("order")?;
        if !listed.is_empty() {
            let mut wanted = listed
                .iter()
                .map(|n| find(n))
                .collect::<Result<Vec<_>, _>>()?;
            wanted.reverse();
            let mut slots = wanted.clone();
            slots.sort_unstable();
            slots.dedup();
            if slots.len() < wanted.len() {
                return Err(invalid("order names a zone twice"));
            }
            for (slot, zone) in slots.iter().zip(&wanted) {
                order[*slot] = *zone;
            }
            return Ok((order, wanted));
        }
        if args.flag("automatic")? == Some(true) {
            let order = self.automatic(board)?;
            let moved = order.clone();
            return Ok((order, moved));
        }
        let zone = find(args.needs_text("move")?)?;
        // Between two zones of the old order: the zone goes below the one at this place.
        let gap = if let Some(name) = args.text("above")? {
            self.level(find(name)?).end
        } else if let Some(name) = args.text("below")? {
            self.level(find(name)?).start
        } else {
            let meets = |other: &usize| !self.overlap(zone, *other).is_empty();
            match args.needs_text("to")? {
                "top" => self.zones.len(),
                "bottom" => 0,
                "up" => {
                    let next = (zone + 1..self.zones.len()).find(meets);
                    let next = next.ok_or_else(|| {
                        invalid("no zone that it overlaps is above it: it is on top there")
                    })?;
                    next + 1
                }
                _ => {
                    let next = (0..zone).rev().find(meets);
                    next.ok_or_else(|| {
                        invalid("no zone that it overlaps is below it: it is at the bottom there")
                    })?
                }
            }
        };
        order.retain(|z| *z != zone);
        let at = if gap > zone { gap - 1 } else { gap };
        order.insert(at.min(order.len()), zone);
        Ok((order, vec![zone]))
    }

    /// The zone with more of its own pads and vias in the overlap goes above the other, and where that decides
    /// nothing, the smaller one.
    fn automatic(&self, board: &Board) -> Result<Vec<usize>, ApiError> {
        let mut joints: Vec<Message> = board.items(&["KOT_PCB_VIA"])?;
        for (_, footprint) in board.footprints()? {
            joints.extend(parts(&footprint, "Pad"));
        }
        let count = self.zones.len();
        // For each zone those that have to be below it.
        let mut above = vec![BTreeSet::new(); count];
        for a in 0..count {
            for b in a + 1..count {
                let common = self.overlap(a, b);
                if common.is_empty() || net_of(self.zones[a].0) == net_of(self.zones[b].0) {
                    continue;
                }
                let shared = shared_layers(self.zones[a].0, self.zones[b].0);
                let inside: Vec<_> = joints
                    .iter()
                    .filter(|j| is_on(j, &shared))
                    .filter(|j| {
                        let place = j.message("position").map(point);
                        place.is_some_and(|p| common.contains(p))
                    })
                    .map(net_of)
                    .collect();
                let own = |z: usize| {
                    let net = net_of(self.zones[z].0);
                    let own = inside.iter().filter(|n| !net.is_empty() && **n == net);
                    own.count()
                };
                let (of_a, of_b) = (own(a), own(b));
                // As in KiCad: a fifth more is more.
                let clear = of_a != of_b && 5 * of_a.abs_diff(of_b) >= of_a.max(of_b);
                let a_wins = if clear {
                    of_a > of_b
                } else {
                    self.zones[a].1.size() < self.zones[b].1.size()
                };
                let (winner, loser) = if a_wins { (a, b) } else { (b, a) };
                above[winner].insert(loser);
            }
        }
        let mut left: Vec<usize> = (0..count).collect();
        let mut order = Vec::new();
        // Three zones can each win over the next, so there may be none that wins over nobody.
        while let Some(at) = (0..left.len()).min_by_key(|at| {
            let beats = &above[left[*at]];
            let still = left.iter().filter(|z| beats.contains(*z)).count();
            (still, left[*at])
        }) {
            order.push(left.remove(at));
        }
        Ok(order)
    }
}

fn reorder(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let ways = ["order", "move", "automatic"];
    let ways = ways.into_iter().filter(|k| args.get(k).is_some()).count();
    if ways != 1 {
        return Err(invalid("give one of order, move and automatic"));
    }
    let targets = ["to", "above", "below"];
    let targets = targets.into_iter().filter(|k| args.get(k).is_some());
    if targets.count() != usize::from(args.get("move").is_some()) {
        return Err(invalid("move goes with one of to, above and below"));
    }
    let board = to_edit(kicad, args)?;
    let zones = Zones::read(&board)?;
    let include_locked = args.flag("include_locked")?.unwrap_or(false);
    let filled = zones.all.iter().rev().filter(|z| is_filled_kind(z));
    let ladder = Ladder {
        zones: filled.map(|z| (z, outline_of(z))).collect(),
    };
    let (order, moved) = ladder.wanted(&board, &zones, args)?;
    let rungs: Vec<_> = order
        .iter()
        .map(|at| {
            let zone = ladder.zones[*at].0;
            Rung {
                priority: u32::try_from(zone.int("priority")).unwrap_or_default(),
                placed: moved.contains(at),
                fixed: zones.hidden(zone).locked && !include_locked,
            }
        })
        .collect();
    let numbers = priorities(&rungs).ok_or_else(|| {
        invalid("this order needs another priority for a locked zone: use include_locked")
    })?;
    let mut after = After::default();
    let mut changed = Vec::new();
    let mut rows = Vec::new();
    for (at, number) in order.iter().zip(&numbers).rev() {
        let zone = ladder.zones[*at].0;
        let old = zone.int("priority");
        let mut row = json!({ "id": item_id(zone), "priority": number });
        if !zone.text("name").is_empty() {
            row["name"] = json!(zone.text("name"));
        }
        row["net"] = json!(net_of(zone));
        if old != i64::from(*number) {
            row["was"] = json!(old);
            let mut zone = zone.clone();
            zone.set("priority", i64::from(*number));
            if zones.hidden(&zone).locked {
                after.lock.push(item_id(&zone).to_owned());
            }
            without_fill(&mut zone);
            changed.push(zone);
        }
        rows.push(row);
    }
    after.copper = !changed.is_empty();
    // One that was not changed may have lost its copper to another.
    let same = ladder.zones.iter().map(|(z, _)| *z);
    let same = same.filter(|z| changed.iter().all(|c| item_id(c) != item_id(z)));
    after.ids.extend(same.map(|z| item_id(z).to_owned()));
    let step = Step {
        changed,
        ..Step::default()
    };
    let mut out = write(&board, args, &zones, "Reorder zones", after, step)?;
    if let Some(out) = out.as_object_mut() {
        let changed = out.remove("changed");
        let changed = changed
            .as_ref()
            .and_then(Json::as_array)
            .map_or(0, Vec::len);
        out.insert("changed".into(), json!(changed));
        out.insert("order".into(), json!(rows));
    }
    Ok(out)
}

fn merge(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let zones = Zones::read(&board)?;
    let places = zones.named(&args.filter("zones")?)?;
    zones.check_free(&places, args.flag("include_locked")?.unwrap_or(false))?;
    let all: Vec<_> = places.iter().map(|at| &zones.all[*at]).collect();
    let [first, others @ ..] = all.as_slice() else {
        return Err(invalid("there are no zones to join"));
    };
    if others.is_empty() {
        return Err(invalid("joining needs two zones or more"));
    }
    if let Some(other) = others.iter().find(|o| !settings::are_alike(first, o)) {
        return Err(invalid(format!(
            "{} and {} differ in net, layers or type",
            called(first),
            called(other)
        )));
    }
    let whole = all.iter().map(|z| outline_of(z));
    let whole = whole.reduce(|a, b| a.plus(&b)).unwrap_or_default();
    let parts = whole.parts();
    let [whole] = parts.as_slice() else {
        return Err(invalid(format!(
            "the zones do not touch: together they are {} areas",
            parts.len()
        )));
    };
    let mut joined = (*first).clone();
    joined.set("outline", whole.message());
    let highest = all.iter().map(|z| z.int("priority")).max();
    joined.set("priority", highest.unwrap_or_default());
    without_fill(&mut joined);
    let mut after = After {
        copper: affects_copper(first),
        ..After::default()
    };
    if zones.hidden(first).locked {
        after.lock.push(item_id(first).to_owned());
    }
    let step = Step {
        changed: vec![joined],
        gone: others.to_vec(),
        ..Step::default()
    };
    write(&board, args, &zones, "Merge zones", after, step)
}

fn refill(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    if is_dry(args)? {
        return Err(invalid("filling zones has no dry run"));
    }
    let board = to_edit(kicad, args)?;
    let names = args.filter("zones")?;
    if args.flag("unfill")? == Some(true) {
        return unfill(&board, args, &names);
    }
    let mut ids = Vec::new();
    if !names.is_empty() {
        let zones = Zones::read(&board)?;
        for at in zones.named(&names)? {
            let zone = &zones.all[at];
            if is_rule_area(zone) {
                return Err(invalid(format!(
                    "{} is a rule area: it has no copper",
                    called(zone)
                )));
            }
            ids.push(item_id(zone).to_owned());
        }
    }
    let some: Vec<_> = ids.iter().map(String::as_str).collect();
    board.refill_zones(&some)?;
    let mut zones = board.items(&["KOT_PCB_ZONE"])?;
    zones.retain(|z| is_filled_kind(z) && (ids.is_empty() || some.contains(&item_id(z))));
    let rows: Vec<_> = zones.iter().map(fill_row).collect();
    Ok(json!({ "applied": true, "filled": rows }))
}

fn unfill(board: &Board, args: &Args, names: &[&str]) -> Result<Json, ApiError> {
    let zones = Zones::read(board)?;
    let mut places = zones.named(names)?;
    if names.is_empty() {
        places.extend(0..zones.all.len());
        places.retain(|at| is_filled_kind(&zones.all[*at]));
    }
    places.retain(|at| zones.all[*at].flag("filled"));
    zones.check_free(&places, args.flag("include_locked")?.unwrap_or(false))?;
    let mut after = After::default();
    let mut changed = Vec::new();
    for zone in places.iter().map(|at| &zones.all[*at]) {
        if zones.hidden(zone).locked {
            after.lock.push(item_id(zone).to_owned());
        }
        let mut zone = zone.clone();
        without_fill(&mut zone);
        changed.push(zone);
    }
    let step = Step {
        changed,
        ..Step::default()
    };
    write(board, args, &zones, "Unfill zones", after, step)
}
