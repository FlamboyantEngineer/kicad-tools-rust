//! Tools that look over and tidy what is on the open board.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value as Json, json};

use super::super::geometry::{self, Motion};
use super::super::ops::fillet::ends;
use super::super::ops::items::{field_text, net_of, parts, put_at};
use super::super::ops::{self, Corner, FilletOptions};
use super::super::proto::{Message, Value};
use super::super::{ApiError, LibraryType, item_id, nm, to_mm};
use super::board::named;
use super::board::to_edit;
use super::items::{layer_name, row, rows};
use super::{
    Args, Effect, Entry, Scope, Toolbox, at, done, edit_step, existing, invalid, load_libraries,
    on_document, page, step_of, tried, update,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "check_connectivity",
        description: "The nets whose pads copper does not join yet, with the pads of each separate part. Zones count as last filled.",
        effect: Effect::Reads,
        scope: Scope::Board,
        properties: r#"
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns with * and ?. Default all."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 50."}"#,
        required: &[],
        run: connectivity,
    },
    Entry {
        name: "list_track_corners",
        description: "Where two tracks meet at a right angle or sharper, outside of pads.",
        effect: Effect::Reads,
        scope: Scope::Board,
        properties: r#"
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns. Default all."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: |kicad, args| {
            let corners = ops::sharp_corners(&kicad.board()?, &args.filter("nets")?)?;
            page(args, "corners", corners.iter().map(corner).collect(), 100)
        },
    },
    Entry {
        name: "fillet_tracks",
        description: "Round the corners where exactly two straight tracks of one net, layer and width meet, with an arc of the given radius. Corners at pads, vias, branches and locked tracks stay, and so do those with too little track for the radius or with something else on the piece the arc replaces; the reply says why. Run run_design_checks afterwards.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: r#"
            "radius": {"type": "number", "description": "In mm."},
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns."},
            "ids": {"type": "array", "items": {"type": "string"}, "description": "Only corners between these tracks."},
            "right_angles_only": {"type": "boolean", "description": "Leave corners that are flatter. Default false."}"#,
        required: &["radius"],
        run: fillet,
    },
    Entry {
        name: "snap_to_grid",
        description: "Put footprints, vias and track ends on the grid, counted from the board's grid origin. Each place is rounded by itself, so tracks can change their angle or lose contact: look at a dry_run first.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: r#"
            "grid": {"type": "number", "description": "In mm."},
            "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns or ids."},
            "ids": {"type": "array", "items": {"type": "string"}, "description": "Tracks and vias."},
            "include_locked": {"type": "boolean", "description": "Default false: locked items stay, and are counted."}"#,
        required: &["grid"],
        run: snap,
    },
    Entry {
        name: "refresh_footprints",
        description: "Give placed footprints the current drawing, pads and models of their library footprint, or of another one with library_id. Place, side, lock, fields, attributes, link to the symbol and the nets by pad number stay. The reply names pads that lost or have no net.",
        effect: Effect::Edits,
        scope: Scope::Board,
        properties: r#"
            "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns or ids."},
            "library_id": {"type": "string", "description": "Use this footprint in place of the one they have."}"#,
        required: &["footprints"],
        run: refresh,
    },
];

fn connectivity(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let open = ops::connectivity(&kicad.board()?, &args.filter("nets")?)?;
    let open = open.into_iter();
    let open = open.map(|n| json!({ "net": n.net, "parts": n.parts }));
    page(args, "unconnected", open.collect(), 50)
}

/// What the tools say about a corner.
fn corner(corner: &Corner) -> Json {
    json!({ "at": at(corner.at), "net": corner.net, "layer": layer_name(&corner.layer),
        "angle": (corner.angle * 10.0).round() / 10.0, "tracks": corner.tracks })
}

fn fillet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let options = FilletOptions {
        radius: args.size("radius")?.unwrap_or(0),
        nets: &args.filter("nets")?,
        ids: &args.filter("ids")?,
        right_angles_only: args.flag("right_angles_only")?.unwrap_or(false),
    };
    if options.ids.is_empty() && options.nets.is_empty() {
        return Err(invalid("give nets or ids"));
    }
    let report = ops::fillet(&to_edit(kicad, args)?, &options, &step_of(args)?)?;
    let skipped = report.skipped.iter().map(|s| {
        let mut one = corner(&s.corner);
        one["why"] = json!(s.why.to_string());
        one["code"] = json!(s.why.code());
        one
    });
    let skipped: Vec<_> = skipped.collect();
    Ok(done(
        report.applied,
        json!({ "arcs": report.arcs.len(), "skipped": skipped }),
    ))
}

fn snap(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let grid = args.size("grid")?;
    let grid = grid.ok_or_else(|| invalid("grid is a length in mm above 0"))?;
    let (names, mut ids) = (args.filter("footprints")?, args.filter("ids")?);
    if names.is_empty() && ids.is_empty() {
        return Err(invalid("give footprints or ids"));
    }
    ids.sort_unstable();
    ids.dedup();
    let board = to_edit(kicad, args)?;
    let origin = board.origin(false)?.map(nm);
    let on = |p: [i64; 2]| {
        let to = [0, 1].map(|i| {
            let off = p[i] - origin[i];
            origin[i] + (off + grid.div_euclid(2)).div_euclid(grid) * grid
        });
        on_document("a place on the grid", to)
    };
    let all = board.footprints()?;
    let mut items: Vec<Message> = named(&all, &names)?.into_iter().cloned().collect();
    for item in existing(&board, &ids)? {
        if !items.iter().any(|i| item_id(i) == item_id(&item)) {
            items.push(item);
        }
    }
    // Other kinds have no lock to ask for, or no place of their own.
    let kinds = ["FootprintInstance", "Via", "Track"];
    if let Some(item) = items.iter().find(|i| !kinds.contains(&i.kind())) {
        return Err(invalid(format!("a {} is not put on a grid", item.kind())));
    }
    let locked = args.flag("include_locked")? != Some(true);
    let before = items.len();
    items.retain(|i| !locked || i.enumeration("locked") != "LS_LOCKED");
    let left = before - items.len();
    let mut changed = Vec::new();
    for mut item in items {
        let old = item.clone();
        match item.kind() {
            "FootprintInstance" => {
                let to = on(geometry::position(&item).unwrap_or_default())?;
                put_at(&mut item, to, None)?;
            }
            "Via" => {
                let now = geometry::position(&item).unwrap_or_default();
                let to = on(now)?;
                let shift = [to[0] - now[0], to[1] - now[1]];
                geometry::try_transform(
                    &mut item,
                    &Motion {
                        center: [0, 0],
                        angle: 0.0,
                        shift,
                    },
                )?;
            }
            _ => {
                let [start, end] = ends(&item);
                let to = [on(start)?, on(end)?];
                if to[0] == to[1] {
                    return Err(invalid(format!(
                        "the track {} would have no length",
                        item_id(&item)
                    )));
                }
                for (field, [x, y]) in [("start", to[0]), ("end", to[1])] {
                    item.set(&format!("{field}.x_nm"), x)
                        .set(&format!("{field}.y_nm"), y);
                }
            }
        }
        if item != old {
            changed.push(item);
        }
    }
    if changed.is_empty() {
        return Ok(json!({ "applied": false, "moved": [], "locked_left": left }));
    }
    edit_step(&board, args, "Snap to grid", || {
        let moved = update(&board, args, changed)?;
        Ok(json!({ "moved": rows(&moved), "locked_left": left }))
    })
}

// KiCad collects embedded files by name when it saves the board. Never let a
// different file in that store shadow the new model or change another part.
fn refresh_models<'a>(
    placed: &mut Message,
    fresh: &'a Message,
    taken: &mut BTreeMap<String, &'a Message>,
) -> Result<BTreeMap<&'a str, String>, ApiError> {
    let mut names = BTreeMap::new();
    for file in fresh
        .messages("embedded_files.files")
        .filter(|f| f.enumeration("type") == "EFT_MODEL")
    {
        let name = file.text("name");
        if name.is_empty()
            || !matches!(file.list("data").last(), Some(Value::Bytes(data)) if !data.is_empty())
        {
            return Err(invalid(format!(
                "the library footprint lacks data for model {name}"
            )));
        }
        let unique = crate::embedded::available_name(name, |candidate| {
            taken.get(candidate).is_some_and(|old| {
                old.enumeration("type") != "EFT_MODEL"
                    || if file.text("data_hash").is_empty() {
                        file.list("data") != old.list("data")
                    } else {
                        file.text("data_hash") != old.text("data_hash")
                    }
            })
        });
        taken.insert(unique.clone(), file);
        names.insert(name, unique);
    }
    if !names.is_empty() {
        let destinations: BTreeSet<_> = names.values().map(String::as_str).collect();
        let mut replaced = BTreeSet::new();
        for model in parts(placed, "Footprint3DModel") {
            if let Some(name) = model
                .text("filename")
                .strip_prefix(crate::embedded::EMBEDDED)
            {
                replaced.insert(name.to_owned());
            }
        }
        let mut files = Message::new("common.types.EmbeddedFiles");
        for file in placed.messages("embedded_files.files") {
            let name = file.text("name");
            if file.enumeration("type") != "EFT_MODEL"
                || (!replaced.contains(name)
                    && !names.contains_key(name)
                    && !destinations.contains(name))
            {
                files.push("files", file.clone());
            }
        }
        for name in destinations {
            files.push("files", taken[name].clone().with("name", name));
        }
        placed.set("embedded_files", files);
    }
    Ok(names)
}

fn refresh(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = to_edit(kicad, args)?;
    let all = board.footprints()?;
    let chosen = named(&all, &args.filter("footprints")?)?;
    let other = args
        .text("library_id")?
        .map(super::library_id)
        .transpose()?;
    load_libraries(board.client(), LibraryType::Footprint);
    // Placed for a moment, so that KiCad turns and flips the drawing.
    let fresh = tried(&board, || {
        let mut fresh = Vec::new();
        for footprint in &chosen {
            let own = |f: &str| footprint.text(&format!("definition.id.{f}"));
            let (library, name) = other.unwrap_or((own("library_nickname"), own("entry_name")));
            let place = geometry::position(footprint).unwrap_or_default().map(to_mm);
            let back = footprint.enumeration("layer") == "BL_B_Cu";
            let angle = footprint.number("orientation.value_degrees");
            fresh.push(board.place(library, name, place, angle, back)?);
        }
        Ok(fresh)
    })?;
    let (mut items, mut report) = (Vec::new(), Vec::new());
    let files;
    let mut taken = BTreeMap::new();
    if fresh.iter().any(|f| f.has("embedded_files.files")) {
        files = board.embedded_files()?;
        let local = all
            .iter()
            .flat_map(|(_, fp)| fp.messages("embedded_files.files"));
        for file in local.chain(&files) {
            taken.insert(file.text("name").to_owned(), file);
        }
    }
    for (old, new) in chosen.iter().zip(&fresh) {
        let old_pads: Vec<_> = parts(old, "Pad").collect();
        let mut nets: BTreeMap<&str, &Message> = BTreeMap::new();
        for pad in &old_pads {
            nets.insert(pad.text("number"), pad);
        }
        let mut left: BTreeSet<_> = nets
            .iter()
            .filter(|(_, p)| !net_of(p).is_empty())
            .map(|(n, _)| *n)
            .collect();
        // The footprint's own fields, by name, in the place of the library's.
        let own: Vec<_> = parts(old, "Field").collect();
        let mut placed = BTreeSet::new();
        let mut no_net = BTreeSet::new();
        let mut inside = Vec::new();
        let mut placed_item = (*old).clone();
        let models = refresh_models(&mut placed_item, new, &mut taken)?;
        for part in new.messages("definition.items") {
            let Some(mut item) = part.unpack() else {
                inside.push(part.clone());
                continue;
            };
            if item.kind() == "Footprint3DModel"
                && let Some(name) = item
                    .text("filename")
                    .strip_prefix(crate::embedded::EMBEDDED)
            {
                let file = models.get(name).ok_or_else(|| {
                    invalid(format!(
                        "the library footprint lacks the embedded model {name}"
                    ))
                })?;
                item.set("filename", format!("{}{file}", crate::embedded::EMBEDDED));
            }
            if item.kind() == "Field" {
                let same = own.iter().filter(|f| f.text("name") == item.text("name"));
                let same: Vec<_> = same.map(Message::pack).collect();
                if !same.is_empty() {
                    if placed.insert(item.text("name").to_owned()) {
                        inside.extend(same);
                    }
                    continue;
                }
            }
            if item.has_field("id") {
                item.clear("id");
            }
            if item.has_field("parent") {
                item.set("parent.value", item_id(old));
            }
            if item.kind() == "Pad" {
                let number = item.text("number").to_owned();
                left.remove(number.as_str());
                match nets.get(number.as_str()).and_then(|p| p.message("net")) {
                    Some(net) => {
                        item.set("net", net.clone());
                    }
                    None if !number.is_empty() => {
                        no_net.insert(number);
                    }
                    None => {}
                }
            }
            inside.push(item.pack());
        }
        let others = own.iter().filter(|f| !placed.contains(f.text("name")));
        inside.extend(others.map(Message::pack));
        let mut definition = new
            .message("definition")
            .cloned()
            .unwrap_or_else(|| Message::new("board.types.Footprint"));
        definition.clear("items");
        for part in inside {
            definition.push("items", part);
        }
        placed_item.set("definition", definition);
        let mut one = row(old);
        one["lost_nets"] = json!(left);
        one["pads_without_net"] = json!(no_net);
        one["value"] = json!(field_text(old, "value_field"));
        report.push(one);
        items.push(placed_item);
    }
    edit_step(&board, args, "Refresh footprints", || {
        update(&board, args, items)?;
        Ok(json!({ "footprints": report }))
    })
}
