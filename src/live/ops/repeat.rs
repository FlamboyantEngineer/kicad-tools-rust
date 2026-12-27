//! The layout of one channel for the others.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::geometry::{self, Motion, point};
use super::super::proto::Message;
use super::super::{ApiError, Board, item_id, to_mm};
use super::items::{
    around, by_sheet, distance, flipped, net_of, parts, put_at, reference, symbol_of, within,
};
use super::step::on_document;
use super::{Step, invalid};

/// What [`repeat_layout`] copies, and where to.
#[derive(Debug, Clone, Copy)]
pub struct RepeatOptions<'a> {
    /// The name or path of the sheet that is laid out, such as `/Channel 1/`.
    pub source: &'a str,
    /// The sheets to lay out like it; without any it is all others that use the same file.
    pub targets: &'a [&'a str],
    /// The reference of a footprint of the source whose counterparts stay where they are. Without one it
    /// is the footprint with the most pads.
    pub anchor: Option<&'a str>,
    /// Copies tracks, arcs, vias, zones and rule areas too.
    pub copy_routing: bool,
    /// Moves locked footprints. Without it a locked one that would have to move is an error.
    pub move_locked: bool,
}

impl<'a> RepeatOptions<'a> {
    /// Lays out every other sheet of the same file, with its routing.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            targets: &[],
            anchor: None,
            copy_routing: true,
            move_locked: false,
        }
    }
}

/// One channel that was laid out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatedChannel {
    /// The name of its sheet.
    pub sheet: String,
    /// The footprint that stayed where it was.
    pub anchor: String,
    /// How many copper items and rule areas were added.
    pub copied: usize,
    /// The references of footprints of the source that have no counterpart here.
    pub missing: Vec<String>,
    /// Nets of the source whose copper was not copied, since they have no net or several here.
    pub nets_left_out: BTreeSet<String>,
}

/// What [`repeat_layout`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct RepeatReport {
    /// Whether the board was changed: not in a dry run, nor when all is in its place already.
    pub applied: bool,
    /// Each target.
    pub channels: Vec<RepeatedChannel>,
    /// The footprints that moved, as they are now.
    pub moved: Vec<Message>,
}

/// Lays out other channels like a finished one. The footprints of each target go where the same parts of
/// the source are, as seen from the anchor. Copper is copied when all its nets have a counterpart; what is
/// there already is not added again.
///
/// # Errors
/// When a sheet or the anchor is not there or no other sheet uses the file, when a footprint is locked or
/// cannot go to its place whole, and as [`Document::commit`](super::super::Document::commit).
pub fn repeat_layout(
    board: &Board,
    options: &RepeatOptions,
    step: &Step,
) -> Result<RepeatReport, ApiError> {
    let all = board.footprints()?;
    let sheets = by_sheet(&all);
    let find = |name: &str| {
        let found = sheets
            .iter()
            .find(|(s, _)| s.trim_matches('/') == name.trim_matches('/'));
        found.ok_or_else(|| {
            let names: Vec<_> = sheets.keys().copied().collect();
            invalid(format!(
                "no footprint is of the sheet {name}; the sheets are {}",
                names.join(" ")
            ))
        })
    };
    let (source_name, source) = find(options.source)?;
    let file = source[0].text("symbol_sheet_filename");
    let mut targets = Vec::new();
    for &name in options.targets {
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
    let anchor = match options.anchor {
        Some(name) => source.iter().find(|f| reference(f) == name),
        None => source.iter().max_by_key(|f| parts(f, "Pad").count()),
    };
    let anchor = anchor.ok_or_else(|| invalid("the anchor is not on the source sheet"))?;
    let copper = if options.copy_routing {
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
    let mut taken: HashMap<Spot, Vec<usize>> = HashMap::new();
    for (at, item) in copper.iter().enumerate() {
        taken.entry(spot(item)).or_default().push(at);
    }
    let nets = |footprint: &Message| -> BTreeMap<String, String> {
        parts(footprint, "Pad")
            .map(|p| (p.text("number").to_owned(), net_of(&p).to_owned()))
            .collect()
    };
    let (mut moved, mut copies, mut channels) = (Vec::new(), Vec::new(), Vec::new());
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
            if other.enumeration("locked") == "LS_LOCKED" && !options.move_locked {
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
            board,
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
            let on_board = |at: &usize| copper.get(*at).or_else(|| copies.get(at - copper.len()));
            if !there
                .iter()
                .filter_map(on_board)
                .any(|c| same_place(c, &copy))
            {
                there.push(copper.len() + copies.len());
                copies.push(copy);
                count += 1;
            }
        }
        channels.push(RepeatedChannel {
            sheet: (**name).to_owned(),
            anchor: reference(base).to_owned(),
            copied: count,
            missing,
            nets_left_out: mixed,
        });
    }
    if moved.is_empty() && copies.is_empty() {
        return Ok(RepeatReport {
            applied: false,
            channels,
            moved: Vec::new(),
        });
    }
    let moved = step.send(board, "Repeat layout", || {
        let mut flipped: BTreeMap<_, _> = if flip.is_empty() {
            BTreeMap::new()
        } else {
            let flipped = flip_over(board, step, &all, &flip)?.into_iter();
            flipped.map(|f| (item_id(&f).to_owned(), f)).collect()
        };
        let mut items = Vec::new();
        for (footprint, to, angle) in moved {
            let mut footprint = flipped.remove(item_id(&footprint)).unwrap_or(footprint);
            put_at(&mut footprint, to, Some(angle))?;
            items.push(footprint);
        }
        // Before the change of footprints: see [`Step::update`] on dropping one.
        if !copies.is_empty() {
            step.create(board, &copies)?;
        }
        if items.is_empty() {
            return Ok(items);
        }
        step.update(board, items)
    })?;
    Ok(RepeatReport {
        applied: !step.dry_run,
        channels,
        moved,
    })
}

/// Flips footprints. A dry run only says so, as [`Step::update`] does.
fn flip_over(
    board: &Board,
    step: &Step,
    all: &[(String, Message)],
    ids: &[&str],
) -> Result<Vec<Message>, ApiError> {
    if !step.dry_run {
        return board.flip(ids, false);
    }
    let footprints = all.iter().filter(|(_, f)| ids.contains(&item_id(f)));
    Ok(footprints
        .map(|(_, footprint)| flipped(footprint))
        .collect())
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
