//! Corners of tracks, and arcs in their place.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Board, item_id, to_mm};
use super::items::{check_nets, is_on, net_filter, net_of, parts};
use super::{Step, invalid};

/// Where two tracks meet.
#[derive(Debug, Clone, PartialEq)]
pub struct Corner {
    /// The place.
    pub at: [i64; 2],
    /// The net of both.
    pub net: String,
    /// The layer of both, such as `BL_F_Cu`.
    pub layer: String,
    /// The angle between them: 180 is straight on.
    pub angle: f64,
    /// Their ids.
    pub tracks: [String; 2],
}

/// Which corners [`fillet`] rounds, and how far.
#[derive(Debug, Clone, Copy, Default)]
pub struct FilletOptions<'a> {
    /// The radius of the arcs.
    pub radius: i64,
    /// Names or patterns of nets; without any it is all of them.
    pub nets: &'a [&'a str],
    /// Only corners between these tracks; without any it is all of them.
    pub ids: &'a [&'a str],
    /// Leaves the corners that are flatter than a right angle.
    pub right_angles_only: bool,
}

/// Why a corner stays as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NotRounded {
    /// The two tracks have different widths.
    WidthsDiffer,
    /// One of them is locked.
    Locked,
    /// One of them is too short for the radius.
    TooShort,
    /// Something else of the net joins them where the arc would be, and would lose its contact.
    Joined,
}

impl NotRounded {
    /// A short name that stays the same between versions.
    pub fn code(self) -> &'static str {
        match self {
            Self::WidthsDiffer => "widths-differ",
            Self::Locked => "locked",
            Self::TooShort => "too-short",
            Self::Joined => "joined",
        }
    }
}

impl fmt::Display for NotRounded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WidthsDiffer => "the widths differ",
            Self::Locked => "a track is locked",
            Self::TooShort => "too little track for the radius",
            Self::Joined => "something else joins the track near the corner",
        })
    }
}

/// A corner that stays as it is.
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedCorner {
    /// The corner.
    pub corner: Corner,
    /// Why it stays.
    pub why: NotRounded,
}

/// What [`fillet`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct FilletReport {
    /// Whether the board was changed: not in a dry run, nor when no corner can be rounded.
    pub applied: bool,
    /// The new arcs. In a dry run they have no id.
    pub arcs: Vec<Message>,
    /// The corners that stay.
    pub skipped: Vec<SkippedCorner>,
}

/// The corners of a right angle or sharper where two tracks and no more meet, outside of pads and vias.
/// `nets` are names or patterns; without any it is all of them.
///
/// # Errors
/// When there is no net of a name, and as [`Client::call`](super::super::Client::call).
pub fn sharp_corners(board: &Board, nets: &[&str]) -> Result<Vec<Corner>, ApiError> {
    let copper = Copper::read(board, nets)?;
    let corners = copper.corners(true);
    Ok(corners.iter().map(|c| copper.describe(c)).collect())
}

/// Where two tracks meet, by their numbers.
struct Bend {
    at: [i64; 2],
    tracks: [usize; 2],
    /// Between the tracks: 180 is straight on.
    angle: f64,
}

/// An arc as lines through points on it, with half its width.
type Bow = (Vec<[f64; 2]>, f64);

struct Copper {
    tracks: Vec<Message>,
    /// The ends of the tracks as they are after the corners rounded so far, and half their width.
    lines: Vec<([[f64; 2]; 2], f64)>,
    /// The numbers of the tracks by net and layer.
    on: BTreeMap<(String, String), Vec<usize>>,
    arcs: BTreeMap<(String, String), Vec<Bow>>,
    /// Vias by net, with half their diameter.
    through: BTreeMap<String, Vec<(Message, [f64; 2], f64)>>,
    /// Net, layer and place of the ends of tracks and arcs. The number of a track or, for an arc,
    /// none.
    ends: BTreeMap<(String, String, [i64; 2]), Vec<Option<usize>>>,
    vias: BTreeSet<[i64; 2]>,
    /// The boxes of pads by net.
    pads: Vec<(String, [f64; 4])>,
}

pub(in crate::live) fn ends(track: &Message) -> [[i64; 2]; 2] {
    ["start", "end"].map(|f| track.message(f).map(point).unwrap_or_default())
}

fn length([x, y]: [f64; 2]) -> f64 {
    x.hypot(y)
}

/// The net and the layer of a track or an arc.
fn side_of(track: &Message) -> (String, String) {
    (net_of(track).to_owned(), track.enumeration("layer"))
}

fn exact(p: [i64; 2]) -> [f64; 2] {
    p.map(|c| c as f64)
}

type Line = [[f64; 2]; 2];

/// The distance of a point from a line.
fn off([x, y]: [f64; 2], [a, b]: Line) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let size = dx * dx + dy * dy;
    let part = if size > 0.0 {
        (((x - a[0]) * dx + (y - a[1]) * dy) / size).clamp(0.0, 1.0)
    } else {
        0.0
    };
    length([x - a[0] - dx * part, y - a[1] - dy * part])
}

/// The distance between two lines.
fn between([a, b]: Line, [c, d]: Line) -> f64 {
    let turn = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    if turn(a, b, c) * turn(a, b, d) < 0.0 && turn(c, d, a) * turn(c, d, b) < 0.0 {
        return 0.0;
    }
    let ends = [
        off(a, [c, d]),
        off(b, [c, d]),
        off(c, [a, b]),
        off(d, [a, b]),
    ];
    ends.into_iter().fold(f64::MAX, f64::min)
}

/// The distance between a line and a box `[left, top, right, bottom]`.
fn to_box(line: Line, [l, t, r, b]: [f64; 4]) -> f64 {
    let [x, y] = line[0];
    if (l..=r).contains(&x) && (t..=b).contains(&y) {
        return 0.0;
    }
    let corners = [[l, t], [r, t], [r, b], [l, b]];
    let sides = (0..4).map(|i| between(line, [corners[i], corners[(i + 1) % 4]]));
    sides.fold(f64::MAX, f64::min)
}

/// Points on the arc from `start` through `mid` to `end`, close enough to measure distances from.
fn along_arc(start: [f64; 2], mid: [f64; 2], end: [f64; 2]) -> Vec<[f64; 2]> {
    const PIECES: u32 = 64;
    let from = |p: [f64; 2]| [p[0] - start[0], p[1] - start[1]];
    let ([ax, ay], [bx, by]) = (from(mid), from(end));
    let twice = 2.0 * (ax * by - ay * bx);
    if twice.abs() < 1.0 {
        return vec![start, mid, end];
    }
    let (a, b) = (ax * ax + ay * ay, bx * bx + by * by);
    let center = [(by * a - ay * b) / twice, (ax * b - bx * a) / twice];
    let radius = length(center);
    let angle = |[x, y]: [f64; 2]| (y - center[1]).atan2(x - center[0]);
    let first = angle([0.0, 0.0]);
    let turn = |p| (angle(p) - first).rem_euclid(std::f64::consts::TAU);
    let mut sweep = turn([bx, by]);
    if turn([ax, ay]) > sweep {
        sweep -= std::f64::consts::TAU;
    }
    let on = |i: u32| {
        let (sin, cos) = (first + sweep * f64::from(i) / f64::from(PIECES)).sin_cos();
        [
            start[0] + center[0] + radius * cos,
            start[1] + center[1] + radius * sin,
        ]
    };
    let mut points: Vec<_> = (0..=PIECES).map(on).collect();
    // Exactly, for what ends there.
    points[0] = start;
    points[PIECES as usize] = end;
    points
}

impl Copper {
    fn read(board: &Board, nets: &[&str]) -> Result<Self, ApiError> {
        check_nets(board, nets)?;
        let wanted = net_filter(nets);
        let items = board.items(&["KOT_PCB_TRACE", "KOT_PCB_ARC", "KOT_PCB_VIA"])?;
        let mut out = Self {
            tracks: Vec::new(),
            lines: Vec::new(),
            on: BTreeMap::new(),
            arcs: BTreeMap::new(),
            through: BTreeMap::new(),
            ends: BTreeMap::new(),
            vias: BTreeSet::new(),
            pads: Vec::new(),
        };
        for item in items.into_iter().filter(|i| wanted(net_of(i))) {
            if item.kind() == "Via" {
                let at = item.message("position").map(point).unwrap_or_default();
                let sizes = item.messages("pad_stack.copper_layers");
                let size = sizes.map(|s| s.int("size.x_nm")).max().unwrap_or(0);
                let half = size as f64 / 2.0;
                let of_net = out.through.entry(net_of(&item).to_owned()).or_default();
                of_net.push((item, exact(at), half));
                out.vias.insert(at);
                continue;
            }
            let number = (item.kind() == "Track").then_some(out.tracks.len());
            for end in ends(&item) {
                let key = (net_of(&item).to_owned(), item.enumeration("layer"), end);
                out.ends.entry(key).or_default().push(number);
            }
            if let Some(number) = number {
                let half = item.int("width.value_nm") as f64 / 2.0;
                out.lines.push((ends(&item).map(exact), half));
                out.on.entry(side_of(&item)).or_default().push(number);
                out.tracks.push(item);
            } else {
                out.add_arc(&item);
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

    fn add_arc(&mut self, arc: &Message) {
        let [start, mid, end] =
            ["start", "mid", "end"].map(|f| exact(arc.message(f).map(point).unwrap_or_default()));
        let half = arc.int("width.value_nm") as f64 / 2.0;
        let of_side = self.arcs.entry(side_of(arc)).or_default();
        of_side.push((along_arc(start, mid, end), half));
    }

    /// Whether taking the piece `cut` off each of two tracks that meet leaves something of their net
    /// that touches it without copper: an end, a crossing track, a via or a pad. `kept` is what stays of
    /// them.
    fn joined(&self, tracks: [usize; 2], cut: &[Line; 2], kept: &[Line; 2]) -> bool {
        let first = &self.tracks[tracks[0]];
        let (side, half) = (side_of(first), self.lines[tracks[0]].1);
        // `far` is the distance to a line, `reach` how far the other's copper goes.
        let loose = |far: &dyn Fn(Line) -> f64, reach: f64| {
            let touches = cut.iter().any(|line| far(*line) < half + reach);
            // Its own line or place has to be on copper that stays: that is what KiCad connects by.
            touches && !kept.iter().any(|line| far(*line) <= half)
        };
        let lines = self.on.get(&side).into_iter().flatten();
        let mut lines = lines.filter(|t| !tracks.contains(t));
        let mut arcs = self.arcs.get(&side).into_iter().flatten();
        let mut vias = self.through.get(&side.0).into_iter().flatten();
        let mut pads = self.pads.iter().filter(|(net, _)| *net == side.0);
        lines.any(|t| {
            let ([a, b], reach) = self.lines[*t];
            loose(&|line| between(line, [a, b]), reach)
        }) || arcs.any(|(points, reach)| {
            let far = |line| {
                let pieces = points.windows(2).map(|p| between(line, [p[0], p[1]]));
                pieces.fold(f64::MAX, f64::min)
            };
            loose(&far, *reach)
        }) || vias.any(|(via, at, reach)| {
            is_on(via, std::slice::from_ref(&side.1)) && loose(&|line| off(*at, line), *reach)
        }) || pads.any(|(_, area)| loose(&|line| to_box(line, area.map(|mm| mm * 1e6)), 0.0))
    }

    fn away(&self, track: usize, from: [i64; 2]) -> [f64; 2] {
        let [a, b] = ends(&self.tracks[track]);
        let to = if a == from { b } else { a };
        [(to[0] - from[0]) as f64, (to[1] - from[1]) as f64]
    }

    /// The bends between two tracks and no more, outside pads and vias.
    fn corners(&self, sharp: bool) -> Vec<Bend> {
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
                out.push(Bend {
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

    fn describe(&self, bend: &Bend) -> Corner {
        let (net, layer) = side_of(&self.tracks[bend.tracks[0]]);
        Corner {
            at: bend.at,
            net,
            layer,
            angle: bend.angle,
            tracks: bend.tracks.map(|t| item_id(&self.tracks[t]).to_owned()),
        }
    }
}

/// Rounds the corners where exactly two straight tracks of one net, layer and width meet, with an arc.
/// Corners at pads, vias and branches stay as they are; [`FilletReport::skipped`] has the others that stay.
///
/// # Errors
/// When the radius is not a micrometre or more, there is no net or track of a name or id, and as
/// [`Document::commit`](super::super::Document::commit).
pub fn fillet(
    board: &Board,
    options: &FilletOptions,
    step: &Step,
) -> Result<FilletReport, ApiError> {
    let radius = options.radius as f64;
    if radius < 1000.0 {
        return Err(invalid("radius is a length in mm above 0"));
    }
    let ids = options.ids;
    let mut copper = Copper::read(board, options.nets)?;
    let known: BTreeSet<_> = copper.tracks.iter().map(item_id).collect();
    if let Some(gone) = ids.iter().find(|i| !known.contains(**i)) {
        return Err(invalid(format!("there is no track {gone} on these nets")));
    }
    let mut corners = copper.corners(options.right_angles_only);
    let chosen = |c: &Bend| {
        c.tracks
            .iter()
            .all(|t| ids.contains(&item_id(&copper.tracks[*t])))
    };
    corners.retain(|c| ids.is_empty() || chosen(c));
    let (mut arcs, mut skipped, mut changed) = (Vec::new(), Vec::new(), BTreeSet::new());
    for corner in &corners {
        let [a, b] = corner.tracks;
        let mut skip = |copper: &Copper, why: NotRounded| {
            let corner = copper.describe(corner);
            skipped.push(SkippedCorner { corner, why });
        };
        let (first, second) = (&copper.tracks[a], &copper.tracks[b]);
        if first.int("width.value_nm") != second.int("width.value_nm") {
            skip(&copper, NotRounded::WidthsDiffer);
            continue;
        }
        if [first, second]
            .iter()
            .any(|t| t.enumeration("locked") == "LS_LOCKED")
        {
            skip(&copper, NotRounded::Locked);
            continue;
        }
        let half = corner.angle.to_radians() / 2.0;
        let cut = radius / half.tan();
        let (u, v) = (copper.away(a, corner.at), copper.away(b, corner.at));
        // `away` already has what other corners took.
        if cut >= length(u) - 1000.0 || cut >= length(v) - 1000.0 {
            skip(&copper, NotRounded::TooShort);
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
        let (corner_at, from_at, to_at) = (exact(corner.at), exact(from), exact(to));
        let far = |d: [f64; 2]| [x + d[0], y + d[1]];
        let cut_off = [[corner_at, from_at], [corner_at, to_at]];
        if copper.joined([a, b], &cut_off, &[[from_at, far(u)], [to_at, far(v)]]) {
            skip(&copper, NotRounded::Joined);
            continue;
        }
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
            let line = ends(track_item).map(exact);
            copper.lines[track].0 = line;
            changed.insert(track);
        }
        copper.add_arc(&arc);
        arcs.push(arc);
    }
    if arcs.is_empty() {
        return Ok(FilletReport {
            applied: false,
            arcs,
            skipped,
        });
    }
    let changed = changed.into_iter();
    let tracks: Vec<_> = changed.map(|t| copper.tracks[t].clone()).collect();
    let arcs = step.send(board, "Round track corners", || {
        let arcs = step.create(board, &arcs)?;
        step.update(board, tracks)?;
        Ok(arcs)
    })?;
    Ok(FilletReport {
        applied: !step.dry_run,
        arcs,
        skipped,
    })
}
