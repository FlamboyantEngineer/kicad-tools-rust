//! Tools that look over and tidy what is on the open board.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value as Json, json};

use super::super::geometry::{self, Motion, point};
use super::super::proto::Message;
use super::super::{ApiError, Board, LibraryType, item_id, nm, to_mm};
use super::board::{named, net_filter, parts, reference, wanted_nets};
use super::items::{field_text, layer_name, net_of, row, rows};
use super::{
    Args, Effect, Entry, Toolbox, at, created, edit_step, existing, invalid, load_libraries,
    on_document, page, tried, update,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "check_connectivity",
        description: "The nets whose pads copper does not join yet, with the pads of each separate part. Zones count as last filled.",
        effect: Effect::Reads,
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
        properties: r#"
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Names or patterns. Default all."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: |kicad, args| {
            let copper = Copper::read(&kicad.board()?, args)?;
            let corners = copper.corners(true).into_iter();
            page(
                args,
                "corners",
                corners.map(|c| copper.describe(&c)).collect(),
                100,
            )
        },
    },
    Entry {
        name: "fillet_tracks",
        description: "Round the corners where exactly two straight tracks of one net, layer and width meet, with an arc of the given radius. Corners at pads, vias, branches and locked tracks stay, and so do those with too little track for the radius; the reply says why. Run run_design_checks afterwards.",
        effect: Effect::Edits,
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
        properties: r#"
            "footprints": {"type": "array", "items": {"type": "string"}, "description": "References, patterns or ids."},
            "library_id": {"type": "string", "description": "Use this footprint in place of the one they have."}"#,
        required: &["footprints"],
        run: refresh,
    },
];

fn connectivity(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = kicad.board()?;
    let wanted = net_filter(&wanted_nets(&board, args)?);
    let mut nets: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (_, footprint) in board.footprints()? {
        for pad in parts(&footprint, "Pad") {
            let net = net_of(&pad);
            if !net.is_empty() && wanted(net) {
                let name = format!("{}.{}", reference(&footprint), pad.text("number"));
                let pads = nets.entry(net.to_owned()).or_default();
                pads.push((item_id(&pad).to_owned(), name));
            }
        }
    }
    let mut open = Vec::new();
    for (net, pads) in nets.iter().filter(|(_, pads)| pads.len() > 1) {
        let mut left: BTreeMap<&str, &str> = pads.iter().map(|(i, n)| (&**i, &**n)).collect();
        let mut islands = Vec::new();
        while let Some((first, name)) = left.pop_first() {
            let mut island = BTreeSet::from([name]);
            // KiCad gives the neighbours, so go on from what is new.
            let mut seen = BTreeSet::from([first.to_owned()]);
            let mut next = vec![first.to_owned()];
            while !next.is_empty() {
                let ids: Vec<_> = next.iter().map(String::as_str).collect();
                let found = board.connected(&ids, &[])?;
                next = found
                    .iter()
                    .map(|i| item_id(i).to_owned())
                    .filter(|i| seen.insert(i.clone()))
                    .collect();
                island.extend(next.iter().filter_map(|i| left.remove(i.as_str())));
            }
            islands.push(island);
        }
        if islands.len() > 1 {
            open.push(json!({ "net": net, "parts": islands }));
        }
    }
    page(args, "unconnected", open, 50)
}

/// Where two tracks meet.
struct Corner {
    at: [i64; 2],
    tracks: [usize; 2],
    /// Between the tracks: 180 is straight on.
    angle: f64,
}

struct Copper {
    tracks: Vec<Message>,
    /// Net, layer and place of the ends of tracks and arcs. The number of a track or, for an arc,
    /// none.
    ends: BTreeMap<(String, String, [i64; 2]), Vec<Option<usize>>>,
    vias: BTreeSet<[i64; 2]>,
    /// The boxes of pads by net.
    pads: Vec<(String, [f64; 4])>,
}

fn ends(track: &Message) -> [[i64; 2]; 2] {
    ["start", "end"].map(|f| track.message(f).map(point).unwrap_or_default())
}

fn length([x, y]: [f64; 2]) -> f64 {
    x.hypot(y)
}

impl Copper {
    fn read(board: &Board, args: &Args) -> Result<Self, ApiError> {
        let wanted = net_filter(&wanted_nets(board, args)?);
        let items = board.items(&["KOT_PCB_TRACE", "KOT_PCB_ARC", "KOT_PCB_VIA"])?;
        let mut out = Self {
            tracks: Vec::new(),
            ends: BTreeMap::new(),
            vias: BTreeSet::new(),
            pads: Vec::new(),
        };
        for item in items.into_iter().filter(|i| wanted(net_of(i))) {
            if item.kind() == "Via" {
                out.vias.extend(item.message("position").map(point));
                continue;
            }
            let number = (item.kind() == "Track").then_some(out.tracks.len());
            for end in ends(&item) {
                let key = (net_of(&item).to_owned(), item.enumeration("layer"), end);
                out.ends.entry(key).or_default().push(number);
            }
            if number.is_some() {
                out.tracks.push(item);
            }
        }
        let mut nets = BTreeMap::new();
        for (_, footprint) in board.footprints()? {
            for pad in parts(&footprint, "Pad") {
                nets.insert(item_id(&pad).to_owned(), net_of(&pad).to_owned());
            }
        }
        let ids: Vec<_> = nets.keys().map(String::as_str).collect();
        if !ids.is_empty() {
            let boxes = board.bounds(&ids, false)?.into_iter();
            out.pads = boxes
                .filter_map(|(id, b)| Some((nets.get(&id)?.clone(), b)))
                .collect();
        }
        Ok(out)
    }

    fn away(&self, track: usize, from: [i64; 2]) -> [f64; 2] {
        let [a, b] = ends(&self.tracks[track]);
        let to = if a == from { b } else { a };
        [(to[0] - from[0]) as f64, (to[1] - from[1]) as f64]
    }

    /// The bends between two tracks and no more, outside pads and vias.
    fn corners(&self, sharp: bool) -> Vec<Corner> {
        let mut out = Vec::new();
        for ((net, _, at), here) in &self.ends {
            let [Some(a), Some(b)] = here[..] else {
                continue;
            };
            let (u, v) = (self.away(a, *at), self.away(b, *at));
            let size = length(u) * length(v);
            if a == b || size == 0.0 || self.vias.contains(at) || self.on_pad(net, *at) {
                continue;
            }
            let angle = ((u[0] * v[0] + u[1] * v[1]) / size)
                .clamp(-1.0, 1.0)
                .acos()
                .to_degrees();
            if angle < 179.9 && (!sharp || angle < 90.1) {
                out.push(Corner {
                    at: *at,
                    tracks: [a, b],
                    angle,
                });
            }
        }
        out
    }

    fn on_pad(&self, net: &str, p: [i64; 2]) -> bool {
        let [x, y] = p.map(to_mm);
        self.pads
            .iter()
            .any(|(n, [l, t, r, b])| n == net && (*l..=*r).contains(&x) && (*t..=*b).contains(&y))
    }

    fn describe(&self, corner: &Corner) -> Json {
        let track = &self.tracks[corner.tracks[0]];
        json!({ "at": at(corner.at), "net": net_of(track), "layer": layer_name(&track.enumeration("layer")),
            "angle": (corner.angle * 10.0).round() / 10.0, "tracks": corner.tracks.map(|t| item_id(&self.tracks[t])) })
    }
}

fn fillet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let radius = args.size("radius")?.unwrap_or(0) as f64;
    if radius < 1000.0 {
        return Err(invalid("radius is a length in mm above 0"));
    }
    let ids = args.filter("ids")?;
    if ids.is_empty() && args.filter("nets")?.is_empty() {
        return Err(invalid("give nets or ids"));
    }
    let board = kicad.board()?;
    let mut copper = Copper::read(&board, args)?;
    let known: BTreeSet<_> = copper.tracks.iter().map(item_id).collect();
    if let Some(gone) = ids.iter().find(|i| !known.contains(**i)) {
        return Err(invalid(format!("there is no track {gone} on these nets")));
    }
    let mut corners = copper.corners(args.flag("right_angles_only")?.unwrap_or(false));
    let chosen = |c: &Corner| {
        c.tracks
            .iter()
            .all(|t| ids.contains(&item_id(&copper.tracks[*t])))
    };
    corners.retain(|c| ids.is_empty() || chosen(c));
    let (mut arcs, mut skipped, mut changed) = (Vec::new(), Vec::new(), BTreeSet::new());
    for corner in &corners {
        let [a, b] = corner.tracks;
        let mut skip = |copper: &Copper, why: &str| {
            let mut one = copper.describe(corner);
            one["why"] = json!(why);
            skipped.push(one);
        };
        let (first, second) = (&copper.tracks[a], &copper.tracks[b]);
        if first.int("width.value_nm") != second.int("width.value_nm") {
            skip(&copper, "the widths differ");
            continue;
        }
        if [first, second]
            .iter()
            .any(|t| t.enumeration("locked") == "LS_LOCKED")
        {
            skip(&copper, "a track is locked");
            continue;
        }
        let half = corner.angle.to_radians() / 2.0;
        let cut = radius / half.tan();
        let (u, v) = (copper.away(a, corner.at), copper.away(b, corner.at));
        // `away` already has what other corners took.
        if cut >= length(u) - 1000.0 || cut >= length(v) - 1000.0 {
            skip(&copper, "too little track for the radius");
            continue;
        }
        let [x, y] = corner.at.map(|c| c as f64);
        let along = |d: [f64; 2], by: f64| {
            let size = length(d);
            [
                (x + d[0] / size * by).round() as i64,
                (y + d[1] / size * by).round() as i64,
            ]
        };
        let (from, to) = (along(u, cut), along(v, cut));
        let (nu, nv) = (length(u), length(v));
        let middle = [u[0] / nu + v[0] / nv, u[1] / nu + v[1] / nv];
        let mid = along(middle, radius / half.sin() - radius);
        let mut arc = Message::new("board.types.Arc");
        for field in ["width", "layer", "net", "solder_mask"] {
            if let Some(value) = first.message(field) {
                arc.set(field, value.clone());
            }
        }
        arc.set("layer", first.enumeration("layer").as_str());
        for (field, [x, y]) in [("start", from), ("mid", mid), ("end", to)] {
            arc.set(&format!("{field}.x_nm"), x)
                .set(&format!("{field}.y_nm"), y);
        }
        for (track, [x, y]) in [(a, from), (b, to)] {
            let end = if ends(&copper.tracks[track])[0] == corner.at {
                "start"
            } else {
                "end"
            };
            let track_item = &mut copper.tracks[track];
            track_item
                .set(&format!("{end}.x_nm"), x)
                .set(&format!("{end}.y_nm"), y);
            changed.insert(track);
        }
        arcs.push(arc);
    }
    if arcs.is_empty() {
        return Ok(json!({ "applied": false, "arcs": 0, "skipped": skipped }));
    }
    let tracks: Vec<_> = changed
        .into_iter()
        .map(|t| copper.tracks[t].clone())
        .collect();
    edit_step(&board, args, "Round track corners", || {
        created(&board, args, &arcs)?;
        update(&board, args, tracks)?;
        Ok(json!({ "arcs": arcs.len(), "skipped": skipped }))
    })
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
    let board = kicad.board()?;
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
                geometry::place(&mut item, to, None);
            }
            "Via" => {
                let now = geometry::position(&item).unwrap_or_default();
                let to = on(now)?;
                let shift = [to[0] - now[0], to[1] - now[1]];
                geometry::transform(
                    &mut item,
                    &Motion {
                        center: [0, 0],
                        angle: 0.0,
                        shift,
                    },
                );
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

fn refresh(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let board = kicad.board()?;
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
    for (old, new) in chosen.iter().zip(fresh) {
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
        let mut no_net = BTreeSet::new();
        let mut inside = Vec::new();
        for part in new.messages("definition.items") {
            let Some(mut item) = part.unpack() else {
                inside.push(part.clone());
                continue;
            };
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
        // The texts the user added are kept, the library's come new.
        let mut item = (*old).clone();
        let mut definition = new
            .message("definition")
            .cloned()
            .unwrap_or_else(|| Message::new("board.types.Footprint"));
        definition.clear("items");
        for part in inside {
            definition.push("items", part);
        }
        for field in parts(old, "Field") {
            let known = |i: Message| i.kind() == "Field" && i.text("name") == field.text("name");
            if !definition
                .messages("items")
                .filter_map(Message::unpack)
                .any(known)
            {
                definition.push("items", field.pack());
            }
        }
        item.set("definition", definition);
        let mut one = row(old);
        one["lost_nets"] = json!(left);
        one["pads_without_net"] = json!(no_net);
        one["value"] = json!(field_text(old, "value_field"));
        report.push(one);
        items.push(item);
    }
    edit_step(&board, args, "Refresh footprints", || {
        update(&board, args, items)?;
        Ok(json!({ "footprints": report }))
    })
}
