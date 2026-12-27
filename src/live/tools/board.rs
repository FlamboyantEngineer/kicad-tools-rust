//! Tools that edit the open board.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value as Json, json};

use super::super::geometry::{self, Motion, point};
use super::super::ops::names;
use super::super::proto::Message;
use super::super::{ApiError, Board, ImportOptions, LibraryType, item_id, nm, to_mm, vector};
use super::items::{
    copper_layer, depth, field_text, is_on, layer, layer_name, layers, net_of, row, rows, same_net,
    within,
};
use super::{
    Args, Effect, Entry, Toolbox, at, created, delete, edit_step, existing, expect_revision, fits,
    invalid, is_dry, library_id, load_libraries, nanometres, nanometres_of, on_document, page,
    step, update, vector_nm,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "list_nets",
        description: "The nets of the open board with their class, number of pads, tracks, arcs and vias, and routed length in mm.",
        effect: Effect::Reads,
        properties: r#"
            "query": {"type": "string", "description": "Part of a name, or a pattern with * and ?."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: nets,
    },
    Entry {
        name: "get_footprint_pads",
        description: "The pads of footprints on the open board: number, net, place on the board, size, layers.",
        effect: Effect::Reads,
        properties: r#"
            "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids."},
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Only pads on these nets."}"#,
        required: &["footprints"],
        run: pads,
    },
    Entry {
        name: "edit_footprints",
        description: "Move, turn, flip and change footprints on the board in one undo step. Pads and texts go along; tracks stay. Each change names one footprint, or with footprints several that get the same change.",
        effect: Effect::Edits,
        properties: r#"
            "changes": {"type": "array", "items": {"type": "object", "properties": {
                "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids."},
                "reference": {"type": "string", "description": "One reference or id; when several footprints have it, an error."},
                "x": {"type": "number"}, "y": {"type": "number", "description": "x and y together are for one footprint."},
                "dx": {"type": "number"}, "dy": {"type": "number"},
                "angle": {"type": "number", "description": "The new angle, counterclockwise."},
                "turn": {"type": "number", "description": "Added to the angle."},
                "side": {"enum": ["front", "back"]},
                "locked": {"type": "boolean"},
                "dnp": {"type": "boolean"}, "exclude_from_bom": {"type": "boolean"},
                "exclude_from_position_files": {"type": "boolean"}, "not_in_schematic": {"type": "boolean"},
                "exempt_from_courtyard": {"type": "boolean"}, "allow_soldermask_bridges": {"type": "boolean"},
                "fields": {"type": "object", "description": "Field name to what changes: x and y on the board, or dx and dy from the footprint. Such as {\"Reference\": {\"dx\": 0, \"dy\": -2, \"size\": 0.8}}.", "additionalProperties": {"type": "object", "properties": {
                    "text": {"type": "string"},
                    "x": {"type": "number"}, "y": {"type": "number"}, "dx": {"type": "number"}, "dy": {"type": "number"},
                    "angle": {"type": "number"}, "size": {"type": "number"}, "thickness": {"type": "number"},
                    "visible": {"type": "boolean"}, "layer": {"type": "string"}}}},
                "add_models": {"type": "array", "items": {"type": "object", "properties": {
                    "file": {"type": "string"},
                    "offset": {"type": "array", "items": {"type": "number"}, "description": "[x, y, z]."},
                    "rotation": {"type": "array", "items": {"type": "number"}},
                    "scale": {"type": "array", "items": {"type": "number"}}}, "required": ["file"]}},
                "remove_models": {"type": "array", "items": {"type": "string"}, "description": "File names, paths or patterns of either."}}}},
            "move_locked": {"type": "boolean", "description": "Default false: moving a locked footprint is an error."}"#,
        required: &["changes"],
        run: footprints,
    },
    Entry {
        name: "add_footprints",
        description: "Place footprints from libraries that belong to no symbol, such as mounting holes, fiducials and logos. Parts of the schematic come with update_pcb_from_schematic.",
        effect: Effect::Edits,
        properties: r#"
            "footprints": {"type": "array", "items": {"type": "object", "properties": {
                "library_id": {"type": "string", "description": "Such as Resistor_SMD:R_0603_1608Metric."},
                "x": {"type": "number"}, "y": {"type": "number"}, "angle": {"type": "number"},
                "side": {"enum": ["front", "back"]}}, "required": ["library_id", "x", "y"]}}"#,
        required: &["footprints"],
        run: add_footprints,
    },
    Entry {
        name: "add_tracks",
        description: "Draw tracks and vias on a net in one undo step. Each track is a line through points on one layer; put a via where it changes layer. Sizes come from the net's class unless given. Run run_design_checks afterwards.",
        effect: Effect::Edits,
        properties: r#"
            "net": {"type": "string"},
            "tracks": {"type": "array", "items": {"type": "object", "properties": {
                "layer": {"type": "string"}, "width": {"type": "number"},
                "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "[x, y] in mm, two or more."}},
                "required": ["layer", "points"]}},
            "vias": {"type": "array", "items": {"type": "object", "properties": {
                "at": {"type": "array", "items": {"type": "number"}},
                "diameter": {"type": "number"}, "drill": {"type": "number"},
                "layers": {"type": "array", "items": {"type": "string"}, "description": "First and last layer of a blind, buried or micro via. Default through."},
                "micro": {"type": "boolean"}}, "required": ["at"]}}"#,
        required: &["net"],
        run: add_tracks,
    },
    Entry {
        name: "edit_tracks",
        description: "Change or delete the tracks, arcs and vias that fit every filter given, in one undo step. At least one filter is needed; an empty list and a name or id that is not there are errors. The reply counts them; use dry_run first for a wide filter.",
        effect: Effect::Edits,
        properties: r#"
            "ids": {"type": "array", "items": {"type": "string"}},
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns."},
            "layers": {"type": "array", "items": {"type": "string"}, "description": "Tracks and arcs on these layers. Vias are left out unless kinds names them; then those that go through one of the layers."},
            "kinds": {"type": "array", "items": {"enum": ["track", "arc", "via"]}},
            "region": {"type": "array", "items": {"type": "number"}, "description": "[left, top, right, bottom] in mm: items that lie inside."},
            "width": {"type": "number", "description": "New width of tracks and arcs."},
            "layer": {"type": "string", "description": "New layer of tracks and arcs."},
            "net": {"type": "string", "description": "New net."},
            "via_diameter": {"type": "number"}, "via_drill": {"type": "number"},
            "dx": {"type": "number"}, "dy": {"type": "number"},
            "locked": {"type": "boolean"},
            "delete": {"type": "boolean"},
            "include_locked": {"type": "boolean", "description": "Default false: locked items are left as they are, and counted. A call that only locks or unlocks reaches them anyway."}"#,
        required: &[],
        run: edit_tracks,
    },
    Entry {
        name: "add_zones",
        description: "Add copper zones, or rule areas that keep copper, tracks, vias, pads or footprints out. Then refill_zones.",
        effect: Effect::Edits,
        properties: r#"
            "zones": {"type": "array", "items": {"type": "object", "properties": {
                "net": {"type": "string", "description": "For copper."},
                "keep_out": {"type": "array", "items": {"enum": ["copper", "tracks", "vias", "pads", "footprints"]}, "description": "Makes it a rule area."},
                "layers": {"type": "array", "items": {"type": "string"}},
                "outline": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "Corners [x, y] in mm."},
                "holes": {"type": "array", "items": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}}, "description": "Areas inside the outline that are not part of the zone, each as its corners."},
                "name": {"type": "string"}, "priority": {"type": "integer", "description": "From 0, the default. The higher one is filled first."},
                "clearance": {"type": "number"}, "min_width": {"type": "number"},
                "pads": {"enum": ["thermal", "solid", "none", "thermal_for_through_holes"]},
                "thermal_gap": {"type": "number"}, "spoke_width": {"type": "number"}},
                "required": ["layers", "outline"]}}"#,
        required: &["zones"],
        run: add_zones,
    },
    Entry {
        name: "refill_zones",
        description: "Fill the copper zones of the open board again and wait for it.",
        effect: Effect::Edits,
        properties: r#""description": null"#,
        required: &[],
        run: |kicad, args| {
            if is_dry(args)? {
                return Err(invalid("filling zones has no dry run"));
            }
            to_edit(kicad, args)?.refill_zones(&[])?;
            Ok(json!({ "applied": true }))
        },
    },
    Entry {
        name: "create_groups",
        description: "Group items of the board: each group by name with footprints or item ids, or one group for each schematic sheet with per_sheet.",
        effect: Effect::Edits,
        properties: r#"
            "groups": {"type": "array", "items": {"type": "object", "properties": {
                "name": {"type": "string"},
                "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns or ids."},
                "ids": {"type": "array", "items": {"type": "string"}}}, "required": ["name"]}},
            "per_sheet": {"type": "boolean"}"#,
        required: &[],
        run: create_groups,
    },
    Entry {
        name: "create_placement_areas",
        description: "Add placement rule areas, which keep the footprints of a sheet, group or component class together and which KiCad's Repeat Layout uses. Each goes around its footprints with a margin, or over a region.",
        effect: Effect::Edits,
        properties: r#"
            "areas": {"type": "array", "items": {"type": "object", "properties": {
                "sheet": {"type": "string", "description": "A sheet path such as /Channel 1/."},
                "group": {"type": "string"}, "component_class": {"type": "string"},
                "footprints": {"type": "array", "items": {"type": "string"}, "description": "Which footprints a component_class area goes around."},
                "margin": {"type": "number", "description": "In mm. Default 1."},
                "region": {"type": "array", "items": {"type": "number"}, "description": "[left, top, right, bottom] in mm."}}}},
            "per_sheet": {"type": "boolean", "description": "One for each schematic sheet."}"#,
        required: &[],
        run: create_areas,
    },
    Entry {
        name: "repeat_layout",
        description: "Lay out other channels like a finished one. Each target sheet's footprints go where the same parts of the source sheet are, relative to an anchor footprint that stays where it is in the target. The channels have to use the same sheet file. Tracks, arcs, vias and zones that touch only source nets of the channel can be copied too, and rule areas around its parts.",
        effect: Effect::Edits,
        properties: r#"
            "source": {"type": "string", "description": "Sheet name or path of the finished channel, such as /Channel 1/."},
            "targets": {"type": "array", "items": {"type": "string"}, "description": "Sheets to lay out. Default all others with the same file."},
            "anchor": {"type": "string", "description": "Reference of the anchor in the source. Default the footprint with the most pads."},
            "copy_routing": {"type": "boolean", "description": "Default true."},
            "move_locked": {"type": "boolean"}"#,
        required: &["source"],
        run: repeat_layout,
    },
    Entry {
        name: "update_pcb_from_schematic",
        description: "Change the board to match the open schematic, as Update PCB from Schematic does. New footprints land beside the board. Both documents have to be open in the same KiCad.",
        effect: Effect::Writes,
        properties: r#"
            "dry_run": {"type": "boolean", "description": "Report what would change. Default false."},
            "match_by_reference": {"type": "boolean", "description": "Match footprints by reference, not by their link to the symbol."},
            "delete_extra": {"type": "boolean", "description": "Delete footprints without a symbol."},
            "replace_footprints": {"type": "boolean", "description": "Replace footprints whose symbol names another one. Default true."},
            "override_locks": {"type": "boolean"}"#,
        required: &[],
        run: update_from_schematic,
    },
];

/// The open board for a tool that edits it, when it is still at the revision the caller expects.
pub(super) fn to_edit(kicad: &Toolbox, args: &Args) -> Result<Board, ApiError> {
    let board = kicad.board()?;
    expect_revision(&board, args)?;
    Ok(board)
}

fn nets(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    #[derive(Default)]
    struct Count {
        pads: usize,
        tracks: usize,
        arcs: usize,
        vias: usize,
        length: f64,
    }
    let board = kicad.board()?;
    let mut counts: BTreeMap<String, Count> = BTreeMap::new();
    let query = args.text("query")?;
    let nets = board.nets(&[])?;
    let nets: Vec<_> = nets
        .into_iter()
        .filter(|n| !n.text("name").is_empty() && query.is_none_or(|q| fits(q, n.text("name"))))
        .collect();
    let copper = ["KOT_PCB_TRACE", "KOT_PCB_ARC", "KOT_PCB_VIA"];
    for item in board.items(&copper)? {
        let count = counts.entry(net_of(&item).to_owned()).or_default();
        match item.kind() {
            "Track" => {
                count.tracks += 1;
                let [a, b] =
                    ["start", "end"].map(|f| item.message(f).map(point).unwrap_or_default());
                count.length += distance(a, b);
            }
            "Arc" => {
                count.arcs += 1;
                count.length += arc_length(&item);
            }
            _ => count.vias += 1,
        }
    }
    for (_, footprint) in board.footprints()? {
        for pad in parts(&footprint, "Pad") {
            counts.entry(net_of(&pad).to_owned()).or_default().pads += 1;
        }
    }
    let classes: BTreeMap<_, _> = if nets.is_empty() {
        BTreeMap::new()
    } else {
        board.classes_of(&nets)?.into_iter().collect()
    };
    let rows = nets.iter().map(|net| {
        let name = net.text("name");
        let none = Count::default();
        let count = counts.get(name).unwrap_or(&none);
        json!({
            "name": name,
            "class": classes.get(name).map(|c| c.text("name")),
            "pads": count.pads, "tracks": count.tracks, "arcs": count.arcs, "vias": count.vias,
            "length": (count.length / 1000.0).round() / 1000.0,
        })
    });
    page(args, "nets", rows.collect(), 100)
}

fn distance(a: [i64; 2], b: [i64; 2]) -> f64 {
    ((a[0] - b[0]) as f64).hypot((a[1] - b[1]) as f64)
}

fn arc_length(arc: &Message) -> f64 {
    let [a, m, b] = ["start", "mid", "end"].map(|f| arc.message(f).map(point).unwrap_or_default());
    let (chord, half) = (distance(a, b), distance(a, m));
    let other = distance(m, b);
    let cross =
        (m[0] - a[0]) as f64 * (b[1] - a[1]) as f64 - (m[1] - a[1]) as f64 * (b[0] - a[0]) as f64;
    if cross == 0.0 {
        return half + other;
    }
    let radius = half * other * chord / (2.0 * cross.abs());
    let angle = |c: f64| 2.0 * (c / (2.0 * radius)).clamp(-1.0, 1.0).asin();
    radius * (angle(half) + angle(other))
}

/// Whether a net fits one of the names or patterns; any does when there are none.
pub(super) fn net_filter<'a>(names: &[&'a str]) -> impl Fn(&str) -> bool + use<'a> {
    let names = names.to_vec();
    move |net| {
        let fit = |n: &&str| *n == net || n.contains(['*', '?']) && fits(n, net);
        names.is_empty() || names.iter().any(fit)
    }
}

/// The items of one kind in a footprint.
pub(super) fn parts(footprint: &Message, kind: &'static str) -> impl Iterator<Item = Message> {
    let items = footprint.messages("definition.items");
    let items = items.filter_map(Message::unpack);
    items.filter(move |i| i.kind() == kind)
}

pub(super) fn reference(footprint: &Message) -> &str {
    field_text(footprint, "reference_field")
}

/// The footprints that references, patterns and ids name. A name that fits none is an error. A reference
/// that has a star in it, such as the `REF**` of a part without a number, is no pattern.
pub(super) fn named<'a>(
    all: &'a [(String, Message)],
    names: &[&str],
) -> Result<Vec<&'a Message>, ApiError> {
    let mut out: Vec<&Message> = Vec::new();
    for name in names {
        let names = all.iter().map(|(r, f)| (r.as_str(), item_id(f)));
        let found = names::named(names, name);
        if found.is_empty() {
            return Err(invalid(format!("there is no footprint {name}")));
        }
        for at in found {
            let (_, footprint) = &all[at];
            if !out.iter().any(|f| item_id(f) == item_id(footprint)) {
                out.push(footprint);
            }
        }
    }
    Ok(out)
}

fn pads(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = kicad.board()?;
    let nets = wanted_nets(&board, args)?;
    let all = board.footprints()?;
    let footprints = named(&all, &args.filter("footprints")?)?;
    let rows = footprints.into_iter().map(|footprint| {
        let pads = parts(footprint, "Pad")
            .filter(|p| nets.is_empty() || nets.iter().any(|n| same_net(n, net_of(p))))
            .map(|pad| {
                let mut out = row(&pad);
                let size = pad.messages("pad_stack.copper_layers").next();
                if let Some(out) = out.as_object_mut() {
                    out.remove("kind");
                    if let Some(number) = out.remove("name") {
                        out.insert("number".into(), number);
                    }
                    // A hole without copper has none.
                    if let Some(size) = size.and_then(|s| s.message("size")) {
                        out.insert("size".into(), at(point(size)));
                    }
                    let angle = pad.number("pad_stack.angle.value_degrees");
                    out.insert("angle".into(), json!(angle));
                }
                out
            });
        json!({ "reference": reference(footprint), "id": item_id(footprint), "pads": pads.collect::<Vec<_>>() })
    });
    Ok(json!({ "footprints": rows.collect::<Vec<_>>() }))
}

/// A change of [`footprints`] with the ids of those it is for.
type Plan<'a> = (Args<'a>, Vec<String>);

fn is_back(footprint: &Message) -> bool {
    footprint.enumeration("layer") == "BL_B_Cu"
}

fn footprints(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let changes = args.objects("changes")?;
    if changes.is_empty() {
        return Err(invalid("changes is empty: there is nothing to change"));
    }
    let board = to_edit(kicad, args)?;
    let all = board.footprints()?;
    let move_locked = args.flag("move_locked")?.unwrap_or(false);
    // By id, so that a footprint two changes name gets both.
    let mut old: BTreeMap<String, &Message> = BTreeMap::new();
    let mut sides: BTreeMap<String, bool> = BTreeMap::new();
    let mut plans: Vec<Plan> = Vec::new();
    for (index, change) in changes.into_iter().enumerate() {
        let which = format!("changes[{index}]");
        let chosen = chosen(&all, &change, &which)?;
        let names = ["footprints", "reference"];
        if !change
            .0
            .keys()
            .any(|k| change.get(k).is_some() && !names.contains(&k.as_str()))
        {
            return Err(invalid(format!("{which} says no change")));
        }
        let moves = ["x", "y", "dx", "dy", "angle", "turn", "side"];
        let moves = moves.iter().any(|k| change.get(k).is_some());
        for footprint in &chosen {
            if moves && !move_locked && footprint.enumeration("locked") == "LS_LOCKED" {
                return Err(invalid(format!("{} is locked", reference(footprint))));
            }
            let id = item_id(footprint).to_owned();
            if let Some(side) = change.text("side")? {
                sides.insert(id.clone(), side == "back");
            }
            old.insert(id, footprint);
        }
        let ids = chosen.into_iter().map(|f| item_id(f).to_owned()).collect();
        plans.push((change, ids));
    }
    let flip = sides
        .iter()
        .filter(|(id, back)| is_back(old[*id]) != **back);
    let flip: Vec<&str> = flip.map(|(id, _)| id.as_str()).collect();

    // All changes are made on copies first: a flip that has to be dropped can crash KiCad later.
    let mut new: BTreeMap<String, Message> = BTreeMap::new();
    for (id, footprint) in &old {
        let turned = flip.contains(&id.as_str());
        let footprint = if turned {
            flipped(footprint)
        } else {
            (*footprint).clone()
        };
        new.insert(id.clone(), footprint);
    }
    change_footprints(&board, &plans, &mut new)?;
    let same: Vec<_> = old
        .iter()
        .filter(|(id, footprint)| new.get(*id) == Some(**footprint))
        .map(|(_, footprint)| reference(footprint))
        .collect();
    if same.len() == old.len() {
        return Ok(json!({ "applied": false, "footprints": [], "unchanged": same }));
    }
    edit_step(&board, args, "Edit footprints", || {
        if !flip.is_empty() && !is_dry(args)? {
            // KiCad's own flip moves more than the side, so the changes start again from there.
            for (id, footprint) in &old {
                new.insert(id.clone(), (*footprint).clone());
            }
            for footprint in board.flip(&flip, false)? {
                new.insert(item_id(&footprint).to_owned(), footprint);
            }
            change_footprints(&board, &plans, &mut new)?;
        }
        new.retain(|id, footprint| flip.contains(&id.as_str()) || *old[id] != *footprint);
        let changed = update(&board, args, new.into_values().collect())?;
        let mut out = json!({ "footprints": rows(&changed) });
        if !same.is_empty() {
            out["unchanged"] = json!(same);
        }
        Ok(out)
    })
}

/// The footprints a change names. What only one can have is refused for several.
fn chosen<'a>(
    all: &'a [(String, Message)],
    change: &Args,
    which: &str,
) -> Result<Vec<&'a Message>, ApiError> {
    let mut names = change.filter("footprints")?;
    if let Some(name) = change.text("reference")? {
        let found = named(all, &[name])?;
        if found.len() > 1 {
            let ids: Vec<_> = found.iter().map(|f| item_id(f)).collect();
            let error = names::several("footprints", name, &ids);
            return Err(invalid(format!("{which}.reference: {error}")));
        }
        names.push(name);
    }
    if names.is_empty() {
        return Err(invalid(format!("{which} names no footprint")));
    }
    let found = named(all, &names)?;
    if found.len() > 1 && change.get("x").is_some() && change.get("y").is_some() {
        let ids: Vec<_> = found.iter().map(|f| item_id(f)).collect();
        return Err(invalid(format!(
            "{which} puts {} footprints on one place: {}",
            found.len(),
            ids.join(", ")
        )));
    }
    Ok(found)
}

/// Makes the changes on `footprints`, which are by id.
fn change_footprints(
    board: &Board,
    plans: &[Plan],
    footprints: &mut BTreeMap<String, Message>,
) -> Result<(), ApiError> {
    for (change, ids) in plans {
        let mut left = change.texts("remove_models")?;
        for id in ids {
            if let Some(footprint) = footprints.get_mut(id) {
                change_footprint(board, footprint, change, &mut left)?;
            }
        }
        if let Some(name) = left.first() {
            return Err(invalid(format!("there is no model {name} to remove")));
        }
    }
    Ok(())
}

/// How a footprint is shown in a dry run that turns it over. KiCad moves what is in it as well.
fn flipped(footprint: &Message) -> Message {
    let layer = if is_back(footprint) {
        "BL_F_Cu"
    } else {
        "BL_B_Cu"
    };
    footprint.clone().with("layer", layer)
}

/// Flips footprints. A dry run only says so, as [`update`] does.
fn flip_over(
    board: &Board,
    args: &Args,
    all: &[(String, Message)],
    ids: &[&str],
) -> Result<Vec<Message>, ApiError> {
    if !is_dry(args)? {
        return board.flip(ids, false);
    }
    let footprints = all.iter().filter(|(_, f)| ids.contains(&item_id(f)));
    Ok(footprints
        .map(|(_, footprint)| flipped(footprint))
        .collect())
}

/// Puts a footprint at a place with everything in it, or says which one cannot go there whole.
pub(super) fn put_at(
    footprint: &mut Message,
    place: [i64; 2],
    angle: Option<f64>,
) -> Result<(), ApiError> {
    let moved = geometry::try_place(footprint, place, angle);
    moved.map_err(|e| invalid(format!("{}: {e}", reference(footprint))))
}

/// Makes one change on a footprint. The models it removes are taken out of `left`.
fn change_footprint(
    board: &Board,
    footprint: &mut Message,
    change: &Args,
    left: &mut Vec<&str>,
) -> Result<(), ApiError> {
    let [x, y] = footprint.message("position").map(point).unwrap_or_default();
    let to = |now: i64, set: &str, add: &str| {
        let set = change.length(set)?.unwrap_or(now);
        Ok::<_, ApiError>(set + change.length(add)?.unwrap_or(0))
    };
    let place = on_document(
        &format!("the place of {}", reference(footprint)),
        [to(x, "x", "dx")?, to(y, "y", "dy")?],
    )?;
    let now = footprint.number("orientation.value_degrees");
    let angle = change.number("angle")?.unwrap_or(now) + change.number("turn")?.unwrap_or(0.0);
    if place != [x, y] || (angle - now).abs() > 1e-9 {
        put_at(footprint, place, Some(angle))?;
    }
    if let Some(locked) = change.flag("locked")? {
        footprint.set("locked", lock(locked));
    }
    for (key, field) in [
        ("dnp", "do_not_populate"),
        ("exclude_from_bom", "exclude_from_bill_of_materials"),
        ("exclude_from_position_files", "exclude_from_position_files"),
        ("not_in_schematic", "not_in_schematic"),
        ("exempt_from_courtyard", "exempt_from_courtyard_requirement"),
        ("allow_soldermask_bridges", "allow_soldermask_bridges"),
    ] {
        if let Some(value) = change.flag(key)? {
            footprint.set(&format!("attributes.{field}"), value);
        }
    }
    if let Some(fields) = change.object("fields")? {
        for name in fields.0.keys() {
            let values = fields.object(name)?;
            let values =
                values.ok_or_else(|| invalid(format!("the field {name} has no values")))?;
            change_field(board, footprint, name, &values)?;
        }
    }
    let remove = change.texts("remove_models")?;
    let add = change.objects("add_models")?;
    if !remove.is_empty() || !add.is_empty() {
        let mut items: Vec<Message> = footprint.messages("definition.items").cloned().collect();
        items.retain(|i| {
            let model = i.unpack().filter(|m| m.kind() == "Footprint3DModel");
            model.is_none_or(|m| {
                let path = m.text("filename");
                let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
                let is = |name: &str| {
                    let pattern = name.contains(['*', '?']);
                    name == path
                        || name == file
                        || pattern && (fits(name, path) || fits(name, file))
                };
                left.retain(|name| !is(name));
                !remove.iter().any(|name| is(name))
            })
        });
        for model in &add {
            let mut m = Message::new("board.types.Footprint3DModel")
                .with("filename", model.needs_text("file")?)
                .with("visible", true)
                .with("opacity", 1.0);
            for (key, usual) in [("offset", 0.0), ("rotation", 0.0), ("scale", 1.0)] {
                let given = model.typed(key, "a list [x, y, z]", |v| {
                    let v: Option<Vec<_>> = v.as_array()?.iter().map(Json::as_f64).collect();
                    <[f64; 3]>::try_from(v?).ok()
                })?;
                for (axis, value) in ["x", "y", "z"].iter().zip(given.unwrap_or([usual; 3])) {
                    // KiCad takes these as they are in its file, whatever the names say.
                    m.set(&format!("{key}.{axis}_nm"), value);
                }
            }
            items.push(m.pack());
        }
        footprint.clear("definition.items");
        for item in items {
            footprint.push("definition.items", item);
        }
    }
    Ok(())
}

pub(super) fn lock(locked: bool) -> &'static str {
    if locked { "LS_LOCKED" } else { "LS_UNLOCKED" }
}

/// Changes a field of a footprint, one of its own or one the user added.
fn change_field(
    board: &Board,
    footprint: &mut Message,
    name: &str,
    values: &Args,
) -> Result<(), ApiError> {
    let place = footprint.message("position").map(point).unwrap_or_default();
    let own = match name {
        "Reference" => Some("reference_field"),
        "Value" => Some("value_field"),
        "Datasheet" => Some("datasheet_field"),
        "Description" => Some("description_field"),
        _ => None,
    };
    let edit = |field: &mut Message| {
        if let Some(text) = values.text("text")? {
            field.set("text.text.text", text);
        }
        for (at, from, axis, origin) in
            [("x", "dx", "x_nm", place[0]), ("y", "dy", "y_nm", place[1])]
        {
            let to = match (values.length(at)?, values.length(from)?) {
                (Some(_), Some(_)) => {
                    return Err(invalid(format!(
                        "the field {name} has both {at} and {from}"
                    )));
                }
                (Some(to), None) => to,
                (None, Some(by)) => origin + by,
                (None, None) => continue,
            };
            nanometres(at, to_mm(to))?;
            field.set(&format!("text.text.position.{axis}"), to);
        }
        if let Some(angle) = values.number("angle")? {
            field.set("text.text.attributes.angle.value_degrees", angle);
        }
        if let Some(size) = values.size("size")? {
            field.set("text.text.attributes.size", vector_nm([size, size]));
        }
        if let Some(thickness) = values.distance("thickness")? {
            field.set("text.text.attributes.stroke_width.value_nm", thickness);
        }
        if let Some(visible) = values.flag("visible")? {
            field.set("visible", visible);
        }
        if let Some(name) = values.text("layer")? {
            field.set("text.layer", layer(board, name)?);
        }
        Ok::<_, ApiError>(())
    };
    if let Some(field) = own.and_then(|f| footprint.message_mut(f)) {
        return edit(field);
    }
    for item in footprint.messages_mut("definition.items") {
        let Some(mut field) = item.unpack().filter(|i| i.kind() == "Field") else {
            continue;
        };
        if field.text("name") == name {
            edit(&mut field)?;
            *item = field.pack();
            return Ok(());
        }
    }
    Err(invalid(format!(
        "{} has no field {name}",
        reference(footprint)
    )))
}

fn add_footprints(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut wanted = Vec::new();
    for one in args.objects("footprints")? {
        let (Some(x), Some(y)) = (one.length("x")?, one.length("y")?) else {
            return Err(invalid("a footprint has no x and y"));
        };
        let (library, name) = library_id(one.needs_text("library_id")?)?;
        let back = one.text("side")? == Some("back");
        let angle = one.number("angle")?.unwrap_or(0.0);
        wanted.push((library, name, [x, y].map(to_mm), angle, back));
    }
    if wanted.is_empty() {
        return Err(invalid("there are no footprints to add"));
    }
    let board = to_edit(kicad, args)?;
    load_libraries(board.client(), LibraryType::Footprint);
    step(&board, args, "Add footprints", || {
        let mut placed = Vec::new();
        for (library, name, at, angle, back) in &wanted {
            placed.push(board.place(library, name, *at, *angle, *back)?);
        }
        Ok(json!({ "footprints": rows(&placed) }))
    })
}

/// The net with this name.
fn net(board: &Board, name: &str) -> Result<Message, ApiError> {
    known_net(&board.nets(&[])?, name).cloned()
}

fn known_net<'n>(nets: &'n [Message], name: &str) -> Result<&'n Message, ApiError> {
    let found = nets.iter().find(|n| n.text("name") == name);
    found.ok_or_else(|| {
        let near = nets
            .iter()
            .map(|n| n.text("name"))
            .filter(|n| fits(name, n));
        let near: Vec<_> = near.take(5).collect();
        invalid(format!(
            "there is no net {name}; similar: {}",
            near.join(" ")
        ))
    })
}

/// The names and patterns of the argument `nets`; none when it is not given. A name that no net has is an
/// error, a pattern that fits none is not.
pub(super) fn wanted_nets<'a>(board: &Board, args: &Args<'a>) -> Result<Vec<&'a str>, ApiError> {
    let names = args.filter("nets")?;
    let exact = |n: &&&str| !n.is_empty() && !n.contains(['*', '?']);
    let mut exact = names.iter().filter(exact).peekable();
    if exact.peek().is_some() {
        let nets = board.nets(&[])?;
        for name in exact {
            known_net(&nets, name)?;
        }
    }
    Ok(names)
}

/// Gives a pad stack of a via its size and drill in millimetres.
pub(super) fn size_via(item: &mut Message, stack: &str, size: Option<f64>, drill: Option<f64>) {
    if !item.has(&format!("{stack}.type")) {
        item.set(&format!("{stack}.type"), "PST_NORMAL");
    }
    let copper = format!("{stack}.copper_layers");
    if !item.has(&copper) {
        let layer = Message::new("board.types.PadStackLayer");
        let layer = layer.with("layer", "BL_F_Cu").with("shape", "PSS_CIRCLE");
        item.push(&copper, layer);
    }
    if let Some(size) = size {
        for layer in item.messages_mut(&copper) {
            layer.set("size", vector(size, size));
        }
    }
    if let Some(drill) = drill {
        item.set(&format!("{stack}.drill.diameter"), vector(drill, drill));
        item.set(&format!("{stack}.drill.shape"), "DS_CIRCLE");
    }
}

/// The first and last layer of a via and its type in KiCad, from its two layers in either order. Without
/// layers it goes through the board.
fn via_span(layers: &[String], micro: bool) -> Result<(&str, &str, &'static str), ApiError> {
    let (a, b) = match layers {
        [] if micro => return Err(invalid("a micro via needs its two layers")),
        [] => ("BL_F_Cu", "BL_B_Cu"),
        [a, b] => (a.as_str(), b.as_str()),
        _ => return Err(invalid("layers of a via are its first and its last")),
    };
    let depth = |layer: &str| {
        let depth = depth(layer);
        depth.ok_or_else(|| invalid(format!("{} is not a copper layer", layer_name(layer))))
    };
    let (from, to) = (depth(a)?, depth(b)?);
    if from == to {
        return Err(invalid("a via goes from one layer to another one"));
    }
    let kind = match (from.min(to), from.max(to)) {
        _ if micro => "VT_MICRO",
        (0, u32::MAX) => "VT_THROUGH",
        (0, _) | (_, u32::MAX) => "VT_BLIND",
        _ => "VT_BURIED",
    };
    Ok(if from < to {
        (a, b, kind)
    } else {
        (b, a, kind)
    })
}

/// Refuses a via without a drill, or with one that leaves no copper on some layer.
fn check_via(via: &Message) -> Result<(), ApiError> {
    let sizes = via.messages("pad_stack.copper_layers");
    let size = sizes.map(|s| s.int("size.x_nm")).min().unwrap_or(0);
    let drill = via.int("pad_stack.drill.diameter.x_nm");
    if drill <= 0 || size <= drill {
        return Err(invalid(format!(
            "a via needs a drill and a larger diameter, not {} and {} mm",
            to_mm(drill),
            to_mm(size)
        )));
    }
    Ok(())
}

fn add_tracks(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let net = net(&board, args.needs_text("net")?)?;
    let class = board.classes_of(std::slice::from_ref(&net))?.pop();
    let class = class.map_or_else(|| Message::new("common.project.NetClass"), |c| c.1);
    let from_class = |path: &str| Some(class.int(path)).filter(|n| *n > 0);
    let mut items = Vec::new();
    for track in args.objects("tracks")? {
        let layer = copper_layer(&board, track.needs_text("layer")?)?;
        let width = track.size("width")?;
        let width = width.or_else(|| from_class("board.track_width.value_nm"));
        let width = width.ok_or_else(|| invalid("a track has no width"))?;
        let points = track.places("points")?;
        if points.len() < 2 {
            return Err(invalid("a track needs two points or more"));
        }
        for pair in points.windows(2) {
            if pair[0] == pair[1] {
                return Err(invalid(format!(
                    "a track has the point {} twice in a row",
                    at(pair[0])
                )));
            }
            items.push(
                Message::new("board.types.Track")
                    .with("start", vector_nm(pair[0]))
                    .with("end", vector_nm(pair[1]))
                    .with("width.value_nm", width)
                    .with("layer", layer.as_str())
                    .with("net", net.clone()),
            );
        }
    }
    for via in args.objects("vias")? {
        let place = via
            .place("at")?
            .ok_or_else(|| invalid("a via has no place"))?;
        let micro = via.flag("micro")? == Some(true);
        let ends = layers(&board, &via.filter("layers")?)?;
        let (first, last, kind) = via_span(&ends, micro)?;
        let mut item = Message::new("board.types.Via")
            .with("position", vector_nm(place))
            .with("net", net.clone())
            .with("type", kind);
        let stack = if micro {
            "board.microvia_stack"
        } else {
            "board.via_stack"
        };
        if let Some(stack) = class.message(stack) {
            item.set("pad_stack", stack.clone());
        }
        size_via(
            &mut item,
            "pad_stack",
            via.size("diameter")?.map(to_mm),
            via.size("drill")?.map(to_mm),
        );
        item.clear("pad_stack.layers");
        for layer in [first, last] {
            item.push("pad_stack.layers", layer);
        }
        item.set("pad_stack.drill.start_layer", first);
        item.set("pad_stack.drill.end_layer", last);
        check_via(&item)?;
        items.push(item);
    }
    if items.is_empty() {
        return Err(invalid("there are no tracks or vias to add"));
    }
    edit_step(&board, args, "Add tracks", || {
        Ok(json!({ "created": created(&board, args, &items)? }))
    })
}

fn edit_tracks(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let filters = ["ids", "nets", "layers", "kinds", "region"];
    if !filters.iter().any(|f| args.get(f).is_some()) {
        return Err(invalid("give at least one filter"));
    }
    let changes = [
        "width",
        "layer",
        "net",
        "via_diameter",
        "via_drill",
        "dx",
        "dy",
        "locked",
    ];
    let changes: Vec<_> = changes
        .into_iter()
        .filter(|c| args.get(c).is_some())
        .collect();
    let deletes = args.flag("delete")? == Some(true);
    match changes.first() {
        Some(change) if deletes => {
            return Err(invalid(format!("delete and {change} do not go together")));
        }
        None if !deletes => return Err(invalid("give a change or delete")),
        _ => {}
    }
    // Locking is what a locked item is open to.
    let include_locked = args.flag("include_locked")?.unwrap_or(false) || changes == ["locked"];
    let width = args.size("width")?;
    let (size, drill) = (args.size("via_diameter")?, args.size("via_drill")?);
    let shift = [args.length("dx")?, args.length("dy")?].map(|d| d.unwrap_or(0));
    let (ids, kinds, on) = (
        args.filter("ids")?,
        args.filter("kinds")?,
        args.filter("layers")?,
    );
    let board = to_edit(kicad, args)?;
    let nets = wanted_nets(&board, args)?;
    let on = layers(&board, &on)?;
    let region = args.region("region")?;
    let all = board.items(&["KOT_PCB_TRACE", "KOT_PCB_ARC", "KOT_PCB_VIA"])?;
    let gone = ids
        .iter()
        .filter(|id| !all.iter().any(|i| item_id(i) == **id));
    let gone: Vec<_> = gone.copied().collect();
    if !gone.is_empty() {
        return Err(invalid(format!(
            "there is no track, arc or via {}",
            gone.join(", ")
        )));
    }
    let kind = |item: &Message| item.kind().to_lowercase();
    let fitting = all.into_iter().filter(|item| {
        (ids.is_empty() || ids.contains(&item_id(item)))
            && (kinds.is_empty() || kinds.contains(&kind(item).as_str()))
            && (nets.is_empty() || nets.iter().any(|n| same_net(n, net_of(item))))
            && (on.is_empty()
                || is_on(item, &on) && (item.kind() != "Via" || kinds.contains(&"via")))
            && region.is_none_or(|r| within(item, r))
    });
    let (locked, items): (Vec<_>, Vec<_>) =
        fitting.partition(|i| !include_locked && i.enumeration("locked") == "LS_LOCKED");
    let summary = |items: &[Message]| {
        let count = |k: &str| items.iter().filter(|i| i.kind() == k).count();
        json!({ "tracks": count("Track"), "arcs": count("Arc"), "vias": count("Via"), "locked_left": locked.len() })
    };
    if items.is_empty() {
        return Ok(json!({ "applied": false, "changed": summary(&items) }));
    }
    if deletes {
        let ids: Vec<_> = items.iter().map(item_id).collect();
        return edit_step(&board, args, "Delete tracks", || {
            delete(&board, args, &ids)?;
            Ok(json!({ "deleted": summary(&items) }))
        });
    }
    let new_net = args.text("net")?.map(|n| net(&board, n)).transpose()?;
    let new_layer = args.text("layer")?;
    let new_layer = new_layer.map(|l| copper_layer(&board, l)).transpose()?;
    let locked_now = args.flag("locked")?;
    let motion = Motion {
        center: [0, 0],
        angle: 0.0,
        shift,
    };
    let mut changed = Vec::new();
    for old in &items {
        let mut item = old.clone();
        if let Some(net) = &new_net {
            item.set("net", net.clone());
        }
        if let Some(locked) = locked_now {
            item.set("locked", lock(locked));
        }
        if shift != [0, 0] {
            geometry::try_transform(&mut item, &motion)?;
            for end in ["position", "start", "mid", "end"] {
                if item.has_field(end) {
                    on_document(end, item.message(end).map(point).unwrap_or_default())?;
                }
            }
        }
        if item.kind() == "Via" {
            if size.is_some() || drill.is_some() {
                size_via(&mut item, "pad_stack", size.map(to_mm), drill.map(to_mm));
                check_via(&item)
                    .map_err(|e| invalid(format!("the via {}: {e}", item_id(&item))))?;
            }
        } else {
            if let Some(width) = width {
                item.set("width.value_nm", width);
            }
            if let Some(layer) = &new_layer {
                item.set("layer", layer.as_str());
            }
        }
        if item != *old {
            changed.push(item);
        }
    }
    let unchanged = items.len() - changed.len();
    if changed.is_empty() {
        return Ok(
            json!({ "applied": false, "changed": summary(&changed), "unchanged": unchanged }),
        );
    }
    edit_step(&board, args, "Edit tracks", || {
        let changed = update(&board, args, changed)?;
        Ok(json!({ "changed": summary(&changed), "unchanged": unchanged }))
    })
}

/// The corners of an outline that has an area.
fn corners(given: Vec<[i64; 2]>) -> Result<Vec<[i64; 2]>, ApiError> {
    let mut points = given;
    // The first corner may be given again at the end.
    points.dedup();
    while points.len() > 1 && points.first() == points.last() {
        points.pop();
    }
    if points.len() < 3 {
        return Err(invalid("an outline needs three corners or more"));
    }
    let next = points.iter().cycle().skip(1);
    let twice: i128 = points
        .iter()
        .zip(next)
        .map(|(a, b)| i128::from(a[0]) * i128::from(b[1]) - i128::from(a[1]) * i128::from(b[0]))
        .sum();
    if twice == 0 {
        return Err(invalid("the outline has no area"));
    }
    Ok(points)
}

fn closed_line(points: &[[i64; 2]]) -> Message {
    let nodes = points
        .iter()
        .map(|p| Message::new("common.types.PolyLineNode").with("point", vector_nm(*p)));
    Message::new("common.types.PolyLine")
        .with_all("nodes", nodes)
        .with("closed", true)
}

fn outline(points: &[[i64; 2]]) -> Message {
    Message::new("common.types.PolygonWithHoles").with("outline", closed_line(points))
}

/// The holes of a zone. An error says which one is none.
fn holes(zone: &Args) -> Result<Vec<Message>, ApiError> {
    let given = zone.point_lists("holes")?.into_iter().enumerate();
    given
        .map(|(at, points)| {
            let key = format!("holes[{at}]");
            let points = points.into_iter().map(|p| nanometres_of(&key, p));
            let points = points.collect::<Result<Vec<_>, _>>()?;
            let points = corners(points).map_err(|e| invalid(format!("{key}: {e}")))?;
            Ok(closed_line(&points))
        })
        .collect()
}

fn add_zones(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let mut items = Vec::new();
    for zone in args.objects("zones")? {
        let points = corners(zone.places("outline")?)?;
        let keep_out = zone.filter("keep_out")?;
        let names = zone.filter("layers")?;
        let on = if keep_out.is_empty() {
            let on = names.iter().map(|n| copper_layer(&board, n));
            on.collect::<Result<_, _>>()?
        } else {
            layers(&board, &names)?
        };
        let mut item = Message::new("board.types.Zone")
            .with_all("layers", on)
            .with(
                "outline.polygons",
                outline(&points).with_all("holes", holes(&zone)?),
            )
            .with("border.style", "ZBS_DIAGONAL_EDGE")
            .with("border.pitch.value_nm", nm(0.5));
        if let Some(name) = zone.text("name")? {
            item.set("name", name);
        }
        if keep_out.is_empty() {
            let net = net(&board, zone.needs_text("net")?)?;
            let pads = match zone.text("pads")?.unwrap_or("thermal") {
                "thermal" => "ZCS_THERMAL",
                "solid" => "ZCS_FULL",
                "none" => "ZCS_NONE",
                "thermal_for_through_holes" => "ZCS_PTH_THERMAL",
                other => return Err(invalid(format!("pads cannot be {other}"))),
            };
            let distance = |key: &str, usual| {
                Ok::<_, ApiError>(zone.distance(key)?.unwrap_or_else(|| nm(usual)))
            };
            let size =
                |key: &str, usual| Ok::<_, ApiError>(zone.size(key)?.unwrap_or_else(|| nm(usual)));
            // Whole, says the schema.
            let priority = zone.number("priority")?.unwrap_or(0.0);
            if !(0.0..=f64::from(u32::MAX)).contains(&priority) {
                return Err(invalid(format!(
                    "priority is {priority}: it is a whole number from 0; 0 is filled last"
                )));
            }
            item.set("type", "ZT_COPPER")
                .set("priority", priority as i64)
                .set("copper_settings.net", net)
                .set(
                    "copper_settings.clearance.value_nm",
                    distance("clearance", 0.2)?,
                )
                .set(
                    "copper_settings.min_thickness.value_nm",
                    size("min_width", 0.25)?,
                )
                .set("copper_settings.connection.zone_connection", pads)
                .set(
                    "copper_settings.connection.thermal_spokes.gap.value_nm",
                    distance("thermal_gap", 0.5)?,
                )
                .set(
                    "copper_settings.connection.thermal_spokes.width.value_nm",
                    size("spoke_width", 0.5)?,
                )
                .set("copper_settings.fill_mode", "ZFM_SOLID")
                .set("copper_settings.island_mode", "IRM_ALWAYS");
        } else {
            let of_copper = [
                "net",
                "priority",
                "clearance",
                "min_width",
                "pads",
                "thermal_gap",
                "spoke_width",
            ];
            if let Some(key) = of_copper.iter().find(|k| zone.get(k).is_some()) {
                return Err(invalid(format!("{key} is for copper, not with keep_out")));
            }
            item.set("type", "ZT_RULE_AREA");
            item.set("rule_area_settings.placement_enabled", false);
            for what in keep_out {
                let field = format!("rule_area_settings.keepout_{what}");
                if !item.has_field(&field) {
                    return Err(invalid(format!("nothing keeps {what} out")));
                }
                item.set(&field, true);
            }
        }
        items.push(item);
    }
    edit_step(&board, args, "Add zones", || {
        Ok(json!({ "created": created(&board, args, &items)? }))
    })
}

fn symbol_of(footprint: &Message) -> Option<&str> {
    footprint
        .messages("symbol_path.path")
        .last()
        .map(|p| p.text("value"))
}

/// The footprints of every sheet by the sheet's name, such as `/Channel 1/`.
fn by_sheet(all: &[(String, Message)]) -> BTreeMap<&str, Vec<&Message>> {
    let mut out: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
    for (_, footprint) in all {
        let sheet = footprint.text("symbol_sheet_name");
        if !sheet.is_empty() && symbol_of(footprint).is_some() {
            out.entry(sheet).or_default().push(footprint);
        }
    }
    out
}

fn create_groups(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let all = board.footprints()?;
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for group in args.objects("groups")? {
        let mut ids: Vec<String> = Vec::new();
        for footprint in named(&all, &group.texts("footprints")?)? {
            ids.push(item_id(footprint).to_owned());
        }
        let items = group.texts("ids")?;
        existing(&board, &items)?;
        ids.extend(items.into_iter().map(str::to_owned));
        groups.push((group.needs_text("name")?.to_owned(), ids));
    }
    if args.flag("per_sheet")? == Some(true) {
        for (sheet, footprints) in by_sheet(&all).into_iter().filter(|(s, _)| *s != "/") {
            let ids = footprints.iter().map(|f| item_id(f).to_owned()).collect();
            groups.push((sheet.trim_matches('/').to_owned(), ids));
        }
    }
    if groups.is_empty() || groups.iter().any(|g| g.1.is_empty()) {
        return Err(invalid("a group needs items"));
    }
    // KiCad takes an item that is in two groups and shows it in one.
    let old = board.items(&["KOT_PCB_GROUP"])?;
    let mut seen: BTreeSet<&str> = old
        .iter()
        .flat_map(|g| g.messages("items").map(|i| i.text("value")))
        .collect();
    for (name, ids) in &groups {
        if let Some(twice) = ids.iter().find(|i| !seen.insert(i)) {
            let what = all.iter().find(|(_, f)| item_id(f) == twice);
            let what = what.map_or(twice.as_str(), |(r, _)| r);
            return Err(invalid(format!("{what} of {name} is in another group")));
        }
    }
    let items: Vec<_> = groups
        .iter()
        .map(|(name, ids)| {
            let ids = ids.iter().map(|i| super::super::id(i));
            Message::new("board.types.Group")
                .with("name", name.as_str())
                .with_all("items", ids)
        })
        .collect();
    edit_step(&board, args, "Group items", || {
        Ok(json!({ "created": created(&board, args, &items)? }))
    })
}

/// What the rule area holds: the kind of source, its name, the items' ids, margin and region.
type Area = (&'static str, String, Vec<String>, f64, Option<[f64; 4]>);

fn create_areas(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let all = board.footprints()?;
    let sheets = by_sheet(&all);
    let groups = board.items(&["KOT_PCB_GROUP"])?;
    let mut areas: Vec<Area> = Vec::new();
    for area in args.objects("areas")? {
        let margin = area.distance("margin")?.map_or(1.0, to_mm);
        let region = area.region("region")?;
        let ids = |f: Vec<&Message>| f.into_iter().map(|f| item_id(f).to_owned()).collect();
        let (kind, name, inside): (_, _, Vec<String>) = if let Some(sheet) = area.text("sheet")? {
            let found = sheets
                .iter()
                .find(|(s, _)| s.trim_matches('/') == sheet.trim_matches('/'));
            let (name, footprints) = found.ok_or_else(|| {
                invalid(format!(
                    "no footprint is of the sheet {sheet}; the sheets are {}",
                    {
                        let names: Vec<_> = sheets.keys().copied().collect();
                        names.join(" ")
                    }
                ))
            })?;
            (
                "PRST_SHEET_NAME",
                (*name).to_owned(),
                ids(footprints.clone()),
            )
        } else if let Some(name) = area.text("group")? {
            let group = groups.iter().find(|g| g.text("name") == name);
            let group = group.ok_or_else(|| invalid(format!("there is no group {name}")))?;
            let items = group.messages("items").map(|i| i.text("value").to_owned());
            ("PRST_GROUP", name.to_owned(), items.collect())
        } else {
            let class = area.needs_text("component_class")?;
            let inside = named(&all, &area.texts("footprints")?)?;
            ("PRST_COMPONENT_CLASS", class.to_owned(), ids(inside))
        };
        areas.push((kind, name, inside, margin, region));
    }
    if args.flag("per_sheet")? == Some(true) {
        for (sheet, footprints) in sheets.iter().filter(|(s, _)| **s != "/") {
            let ids = footprints.iter().map(|f| item_id(f).to_owned()).collect();
            areas.push(("PRST_SHEET_NAME", (*sheet).to_owned(), ids, 1.0, None));
        }
    }
    if areas.is_empty() {
        return Err(invalid("there are no areas to add"));
    }
    let mut items = Vec::new();
    for (kind, name, inside, margin, region) in areas {
        let [left, top, right, bottom] = match region {
            Some(region) => region,
            None => around(&board, &inside, margin)?,
        };
        let edge = |mm| nanometres("an edge of the area", mm);
        let (left, top, right, bottom) = (edge(left)?, edge(top)?, edge(right)?, edge(bottom)?);
        let corners = corners(vec![
            [left, top],
            [right, top],
            [right, bottom],
            [left, bottom],
        ])?;
        items.push(
            Message::new("board.types.Zone")
                .with("type", "ZT_RULE_AREA")
                .with_all("layers", ["BL_F_Cu", "BL_B_Cu"])
                .with("name", name.trim_matches('/'))
                .with("outline.polygons", outline(&corners))
                .with("border.style", "ZBS_DIAGONAL_EDGE")
                .with("border.pitch.value_nm", nm(0.5))
                .with("rule_area_settings.placement_enabled", true)
                .with("rule_area_settings.placement_source_type", kind)
                .with("rule_area_settings.placement_source", name),
        );
    }
    edit_step(&board, args, "Add placement areas", || {
        Ok(json!({ "created": created(&board, args, &items)? }))
    })
}

/// The box around items with a margin.
fn around(board: &Board, ids: &[String], margin: f64) -> Result<[f64; 4], ApiError> {
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    if ids.is_empty() {
        return Err(invalid("an area needs footprints or a region"));
    }
    let start = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    let boxes = board.bounds(&ids, false)?;
    if boxes.is_empty() {
        return Err(invalid("KiCad does not say where the area's items are"));
    }
    let [l, t, r, b] = boxes.into_iter().fold(start, |all, (_, one)| {
        [
            all[0].min(one[0]),
            all[1].min(one[1]),
            all[2].max(one[2]),
            all[3].max(one[3]),
        ]
    });
    Ok([l - margin, t - margin, r + margin, b + margin])
}

fn repeat_layout(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let all = board.footprints()?;
    let sheets = by_sheet(&all);
    let find = |name: &str| {
        let found = sheets
            .iter()
            .find(|(s, _)| s.trim_matches('/') == name.trim_matches('/'));
        let names = || sheets.keys().copied().collect::<Vec<_>>().join(" ");
        found.ok_or_else(|| {
            invalid(format!(
                "no footprint is of the sheet {name}; the sheets are {}",
                names()
            ))
        })
    };
    let (source_name, source) = find(args.needs_text("source")?)?;
    let file = source[0].text("symbol_sheet_filename");
    let mut targets = Vec::new();
    for name in args.filter("targets")? {
        let target = find(name)?;
        if target.0 == source_name {
            return Err(invalid(format!("{name} is the source itself")));
        }
        // A sheet has a name and a path, and can be given by both.
        if !targets.iter().any(|(name, _)| *name == target.0) {
            targets.push(target);
        }
    }
    if targets.is_empty() {
        let same = |f: &[&Message]| f[0].text("symbol_sheet_filename") == file;
        targets.extend(sheets.iter().filter(|(s, f)| *s != source_name && same(f)));
    }
    if targets.is_empty() {
        return Err(invalid(format!("no other sheet uses {file}")));
    }
    let anchor = match args.text("anchor")? {
        Some(name) => source.iter().find(|f| reference(f) == name),
        None => source.iter().max_by_key(|f| parts(f, "Pad").count()),
    };
    let anchor = anchor.ok_or_else(|| invalid("the anchor is not on the source sheet"))?;
    let copper = if args.flag("copy_routing")?.unwrap_or(true) {
        board.items(&[
            "KOT_PCB_TRACE",
            "KOT_PCB_ARC",
            "KOT_PCB_VIA",
            "KOT_PCB_ZONE",
        ])?
    } else {
        Vec::new()
    };
    // What lies where, so that a copy is only compared with what has its ends.
    let mut taken: HashMap<Spot, Vec<Message>> = HashMap::new();
    for item in &copper {
        taken.entry(spot(item)).or_default().push(item.clone());
    }
    let move_locked = args.flag("move_locked")?.unwrap_or(false);
    let nets = |footprint: &Message| -> BTreeMap<String, String> {
        parts(footprint, "Pad")
            .map(|p| (p.text("number").to_owned(), net_of(&p).to_owned()))
            .collect()
    };
    let (mut moved, mut copies, mut report) = (Vec::new(), Vec::new(), Vec::new());
    let mut flip: Vec<&str> = Vec::new();
    for (name, target) in &targets {
        let twin = |f: &Message| {
            target
                .iter()
                .find(|t| symbol_of(t) == symbol_of(f))
                .copied()
        };
        let base = twin(anchor);
        let base =
            base.ok_or_else(|| invalid(format!("{name} has no part like {}", reference(anchor))))?;
        if base.enumeration("layer") != anchor.enumeration("layer") {
            return Err(invalid(format!(
                "{} and {} are on different sides",
                reference(base),
                reference(anchor)
            )));
        }
        let place = |f: &Message| f.message("position").map(point).unwrap_or_default();
        let angle = |f: &Message| f.number("orientation.value_degrees");
        let motion = Motion {
            center: place(anchor),
            angle: geometry::normalized(angle(base) - angle(anchor)),
            shift: [
                place(base)[0] - place(anchor)[0],
                place(base)[1] - place(anchor)[1],
            ],
        };
        // The nets of the source, by what they are called in this channel.
        let mut net_map: BTreeMap<String, String> = BTreeMap::new();
        let mut mixed = BTreeSet::new();
        let mut missing = Vec::new();
        for footprint in source {
            let Some(other) = twin(footprint) else {
                missing.push(reference(footprint).to_owned());
                continue;
            };
            let theirs = nets(other);
            for (pad, net) in nets(footprint) {
                let Some(to) = theirs.get(&pad).filter(|_| !net.is_empty()) else {
                    continue;
                };
                let before = net_map.insert(net.clone(), to.clone());
                if to.is_empty() || before.is_some_and(|old| old != *to) {
                    mixed.insert(net);
                }
            }
            if item_id(other) == item_id(base) {
                continue;
            }
            let to = motion.apply(place(footprint));
            let turned = geometry::normalized(angle(footprint) + motion.angle);
            let turns = other.enumeration("layer") != footprint.enumeration("layer");
            let off = geometry::normalized(turned - angle(other)).abs();
            if !turns && to == place(other) && off < 1e-6 {
                continue;
            }
            if other.enumeration("locked") == "LS_LOCKED" && !move_locked {
                return Err(invalid(format!("{} is locked", reference(other))));
            }
            on_document(&format!("the place of {}", reference(other)), to)?;
            // Looked at before anything is sent.
            put_at(&mut other.clone(), to, Some(turned))?;
            if turns {
                flip.push(item_id(other));
            }
            moved.push((other.clone(), to, turned));
        }
        // A net that other parts of the board share would get copper from every channel twice.
        let area = around(
            &board,
            &source
                .iter()
                .map(|f| item_id(f).to_owned())
                .collect::<Vec<_>>(),
            1.0,
        );
        let area = if copper.is_empty() { [0.0; 4] } else { area? };
        let mut count = 0;
        for item in &copper {
            let is_zone = item.kind() == "Zone";
            let kind = if is_zone {
                item.enumeration("type")
            } else {
                String::new()
            };
            let to = match kind.as_str() {
                // KiCad makes these itself.
                "ZT_TEARDROP" => continue,
                // It has no net to go by. The placement area of the source stays the source's.
                "ZT_RULE_AREA" => {
                    let placement = item.flag("rule_area_settings.placement_enabled");
                    if placement || !inside_area(item, area) {
                        continue;
                    }
                    None
                }
                _ => {
                    let net = net_of(item);
                    let Some(to) = net_map.get(net).filter(|_| !mixed.contains(net)) else {
                        continue;
                    };
                    if to == net && !inside_area(item, area) {
                        continue;
                    }
                    Some(to)
                }
            };
            let mut copy = item.clone();
            copy.clear("id").clear("parent");
            geometry::try_transform(&mut copy, &motion)?;
            if let Some(to) = to {
                let field = if is_zone {
                    "copper_settings.net"
                } else {
                    "net"
                };
                let net = Message::new("board.types.Net").with("name", to.as_str());
                copy.set(field, net);
            }
            if is_zone {
                copy.clear("filled_polygons").set("filled", false);
            }
            let there = taken.entry(spot(&copy)).or_default();
            if !there.iter().any(|c| same_place(c, &copy)) {
                there.push(copy.clone());
                copies.push(copy);
                count += 1;
            }
        }
        report.push(
            json!({ "sheet": name, "anchor": reference(base), "copied": count, "missing": missing,
            "nets_left_out": mixed }),
        );
    }
    if moved.is_empty() && copies.is_empty() {
        return Ok(json!({ "applied": false, "channels": report, "moved": [] }));
    }
    edit_step(&board, args, "Repeat layout", || {
        let mut flipped = BTreeMap::new();
        if !flip.is_empty() {
            for footprint in flip_over(&board, args, &all, &flip)? {
                flipped.insert(item_id(&footprint).to_owned(), footprint);
            }
        }
        let mut items = Vec::new();
        for (footprint, to, angle) in moved {
            let mut footprint = flipped.remove(item_id(&footprint)).unwrap_or(footprint);
            put_at(&mut footprint, to, Some(angle))?;
            items.push(footprint);
        }
        // Before the change of footprints: see [`update`] on dropping one.
        if !copies.is_empty() {
            created(&board, args, &copies)?;
        }
        let moved = if items.is_empty() {
            Vec::new()
        } else {
            update(&board, args, items)?
        };
        Ok(json!({ "channels": report, "moved": rows(&moved) }))
    })
}

fn inside_area(item: &Message, area: [f64; 4]) -> bool {
    if item.kind() != "Zone" {
        return within(item, area);
    }
    let corners = item
        .messages("outline.polygons")
        .flat_map(|p| p.messages("outline.nodes"));
    let mut corners = corners.filter_map(|n| n.message("point")).map(point);
    corners.all(|[x, y]| {
        let (x, y) = (to_mm(x), to_mm(y));
        (area[0]..=area[2]).contains(&x) && (area[1]..=area[3]).contains(&y)
    })
}

/// The kind of a copper item or rule area with its ends in either order; for a zone, a corner of it.
type Spot = (String, [Option<[i64; 2]>; 2]);

fn point_in(item: &Message, field: &str) -> Option<[i64; 2]> {
    let there = item.has_field(field).then(|| item.message(field));
    there.flatten().map(point)
}

fn spot(item: &Message) -> Spot {
    let first = if item.kind() == "Zone" {
        let mut corners = item.messages("outline.polygons.outline.nodes");
        corners.find_map(|n| n.message("point")).map(point)
    } else {
        point_in(item, "start").or(point_in(item, "position"))
    };
    let mut ends = [first, point_in(item, "end")];
    ends.sort_unstable();
    (item.kind().to_owned(), ends)
}

/// Whether two copper items or rule areas at one [`spot`] lie on each other.
fn same_place(a: &Message, b: &Message) -> bool {
    // The halves of a ring have the same ends. A micrometre is for places that KiCad worked out again.
    let bend = || match (point_in(a, "mid"), point_in(b, "mid")) {
        (Some(a), Some(b)) => distance(a, b) < 1000.0,
        _ => true,
    };
    let layers = |i: &Message| {
        let field = ["layer", "layers"].into_iter().find(|f| i.has_field(f));
        let mut layers = field.map_or_else(Vec::new, |f| i.enums(f));
        layers.sort_unstable();
        layers
    };
    let zones = || {
        a.kind() != "Zone"
            || a.message("outline") == b.message("outline")
                && a.enumeration("type") == b.enumeration("type")
    };
    layers(a) == layers(b) && bend() && zones()
}

fn update_from_schematic(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let flag = |key: &str, usual: bool| Ok::<_, ApiError>(args.flag(key)?.unwrap_or(usual));
    let options = ImportOptions {
        dry_run: flag("dry_run", false)?,
        by_reference: flag("match_by_reference", false)?,
        delete_extra: flag("delete_extra", false)?,
        update_footprints: flag("replace_footprints", true)?,
        transfer_groups: false,
        override_locks: flag("override_locks", false)?,
    };
    let report = kicad
        .board()?
        .update_from_schematic(&kicad.schematic()?, &options)?;
    Ok(json!({
        "applied": !options.dry_run,
        "errors": report.errors,
        "warnings": report.warnings,
        "new_footprints": report.new_footprints,
        "report": report.text.lines().collect::<Vec<_>>(),
    }))
}
