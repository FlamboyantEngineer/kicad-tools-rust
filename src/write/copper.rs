//! The copper of a footprint that belongs to a net: tracks and drawings that a file holds as pads.
//!
//! KiCad gives no net to a drawing of a footprint, also not on a copper layer, and its design rule check
//! then takes every pad and via the drawing touches for a short circuit. The copper of a free-form pad
//! has the net of its pad, so each connected piece of copper on a layer becomes one, with the number of
//! a pad on the same net.

use std::fmt::Write as _;

use ecad_model::board::{Board, Graphic, NetId};
use ecad_model::geometry::{BBox, Contour, Coord, Point, Polygon, Shape, signed_area};
use ecad_model::layer::Layer;

use super::holes::merged;
use super::{arc_parts, contour_points, drawn_track, layer_name, mm, on_circle, pts, quote, xy};
use crate::pcb::point_in_ring;

/// How far the straight edges that stand for a curve may be from it when copper is tested for contact.
const CURVE: f64 = 1_000.0;

/// The copper of a board that is written as pads, and the drawings that stay drawings.
pub(super) struct Copper {
    /// The pads.
    pub pads: String,
    /// The tracks and graphics that are none of them.
    pub drawings: Vec<Graphic>,
    /// How many of these have a net, which the file does not hold.
    pub without_net: usize,
    /// How many lines among the pads were filled, which they are not in the file.
    pub unfilled: usize,
}

impl Copper {
    /// Every track and drawing of `board` as a drawing.
    pub fn drawn(board: &Board) -> Self {
        let own = board
            .graphics
            .iter()
            .filter(|g| g.component.is_none_or(|c| c == 0));
        Self {
            pads: String::new(),
            without_net: 0,
            unfilled: 0,
            drawings: own
                .cloned()
                .chain(board.tracks.iter().map(drawn_track))
                .collect(),
        }
    }
}

/// One track or drawing.
struct Piece {
    drawing: Graphic,
    /// Its middle line, or its edge when it is filled.
    lines: Vec<Vec<Point>>,
    /// Half the width of its line.
    half: f64,
    around: BBox,
}

impl Piece {
    fn new(drawing: Graphic) -> Self {
        let half = drawing.stroke.width.max(0) as f64 / 2.0;
        let mut around = drawing.shape.bbox();
        let grow = half.ceil() as Coord;
        around.min = around.min - Point::new(grow, grow);
        around.max = around.max + Point::new(grow, grow);
        Self {
            lines: drawing.shape.lines(CURVE),
            drawing,
            half,
            around,
        }
    }

    fn covers(&self, p: Point) -> bool {
        self.drawing.filled
            && self
                .lines
                .iter()
                .filter(|ring| point_in_ring(ring, p))
                .count()
                % 2
                == 1
    }

    fn touches(&self, other: &Self) -> bool {
        let (a, b) = (&self.around, &other.around);
        if !overlap(a, b) {
            return false;
        }
        let first = |piece: &Self| piece.lines.first().and_then(|line| line.first()).copied();
        if first(other).is_some_and(|p| self.covers(p))
            || first(self).is_some_and(|p| other.covers(p))
        {
            return true;
        }
        let reach = self.half + other.half;
        let edges = |piece: &Self| -> Vec<[Point; 2]> {
            let pairs = piece.lines.iter().flat_map(|line| line.windows(2));
            pairs.map(|pair| [pair[0], pair[1]]).collect()
        };
        let theirs = edges(other);
        edges(self)
            .iter()
            .any(|&a| theirs.iter().any(|&b| gap(a, b) <= reach))
    }
}

/// Whether two boxes have a point in common.
pub(super) fn overlap(a: &BBox, b: &BBox) -> bool {
    a.max.x >= b.min.x && b.max.x >= a.min.x && a.max.y >= b.min.y && b.max.y >= a.min.y
}

/// The least distance between two straight lines.
fn gap(a: [Point; 2], b: [Point; 2]) -> f64 {
    let side = |[p, q]: [Point; 2], r: Point| {
        i128::from(q.x - p.x) * i128::from(r.y - p.y)
            - i128::from(q.y - p.y) * i128::from(r.x - p.x)
    };
    let splits =
        |line: [Point; 2], [p, q]: [Point; 2]| side(line, p).signum() * side(line, q).signum() < 0;
    if splits(a, b) && splits(b, a) {
        return 0.0;
    }
    let ends = [
        to_line(a[0], b),
        to_line(a[1], b),
        to_line(b[0], a),
        to_line(b[1], a),
    ];
    ends.into_iter().fold(f64::MAX, f64::min)
}

fn to_line(p: Point, [a, b]: [Point; 2]) -> f64 {
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let (px, py) = ((p.x - a.x) as f64, (p.y - a.y) as f64);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        ((px * dx + py * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - t * dx).hypot(py - t * dy)
}

/// The number of the first pad on `net`, which its copper gets too.
pub(super) fn number_of(board: &Board, net: Option<NetId>) -> Option<&str> {
    let net = net?;
    let mut pads = board.pads.iter().filter(|p| p.net == Some(net));
    pads.find(|p| !p.number.is_empty())
        .map(|p| p.number.as_str())
}

/// Sorts the tracks and drawings of `board`.
pub(super) fn sort(board: &Board) -> Copper {
    let own = board
        .graphics
        .iter()
        .filter(|g| g.component.is_none_or(|c| c == 0));
    let tracks = board.tracks.iter().map(|t| Graphic {
        net: t.net,
        ..drawn_track(t)
    });
    let mut drawings = Vec::new();
    let mut unfilled = 0;
    let mut groups: Vec<(Layer, &str, Vec<Piece>)> = Vec::new();
    for mut g in own.cloned().chain(tracks) {
        let is_copper = g.layer.is_copper() && !g.clear && g.keepout.is_none();
        // KiCad fills no line, which is copper by its width alone.
        let is_line = matches!(
            g.shape,
            Shape::Arc { .. } | Shape::Polyline { .. } | Shape::Bezier { .. } | Shape::Line { .. }
        );
        let number = number_of(board, g.net).filter(|_| is_copper && can_be_pad(&g));
        let Some(number) = number else {
            drawings.push(g);
            continue;
        };
        if let Shape::Rect {
            min,
            max,
            corner_radius,
        } = &g.shape
        {
            let outline = Contour::rounded_rect(*min, *max, *corner_radius);
            g.shape = Shape::Polygon(Polygon::simple(outline));
        }
        let layer = g.layer;
        unfilled += usize::from(is_line && g.filled);
        g.filled &= !is_line;
        let piece = Piece::new(g);
        match groups
            .iter_mut()
            .find(|(l, n, _)| (*l, *n) == (layer, number))
        {
            Some((.., pieces)) => pieces.push(piece),
            None => groups.push((layer, number, vec![piece])),
        }
    }
    let mut pads = String::new();
    for (layer, number, pieces) in groups {
        for group in connected(pieces) {
            write_group(&mut pads, layer, number, &group);
        }
    }
    let bare = |g: &&Graphic| g.net.is_some() && g.layer.is_copper();
    Copper {
        pads,
        without_net: drawings.iter().filter(bare).count(),
        unfilled,
        drawings,
    }
}

/// Whether KiCad has a form for the drawing in a free-form pad.
fn can_be_pad(g: &Graphic) -> bool {
    match &g.shape {
        Shape::Line { .. } | Shape::Arc { .. } | Shape::Bezier { .. } | Shape::Polyline { .. } => {
            g.stroke.width > 0
        }
        Shape::Circle { .. } => g.filled || g.stroke.width > 0,
        Shape::Polygon(_) | Shape::Rect { .. } => g.filled,
        Shape::Ellipse { .. } => false,
    }
}

/// The pieces in groups that hang together, in the order of their first one.
fn connected(mut rest: Vec<Piece>) -> Vec<Vec<Piece>> {
    let mut groups = Vec::new();
    while !rest.is_empty() {
        let mut group = vec![rest.remove(0)];
        let mut next = 0;
        while let Some(piece) = group.get(next) {
            let (joined, apart): (Vec<_>, Vec<_>) =
                rest.into_iter().partition(|other| piece.touches(other));
            rest = apart;
            group.extend(joined);
            next += 1;
        }
        groups.push(group);
    }
    groups
}

/// Writes one connected piece of copper as a pad. Its origin is on the copper, where a router starts.
fn write_group(o: &mut String, layer: Layer, number: &str, group: &[Piece]) {
    let line = group.iter().find_map(|piece| {
        let open = !piece.drawing.filled && piece.drawing.stroke.width > 0;
        let start = *piece.lines.first()?.first()?;
        open.then_some((start, piece.drawing.stroke.width))
    });
    let area = || {
        let shapes = group.iter().filter_map(|piece| match &piece.drawing.shape {
            Shape::Polygon(p) => inner_point(p),
            Shape::Circle { center, radius } => Some((*center, *radius)),
            _ => None,
        });
        let widest = shapes.max_by_key(|(_, reach)| *reach)?;
        Some((widest.0, 2 * widest.1))
    };
    let Some((at, size)) = line.or_else(area) else {
        return;
    };
    let mut primitives = String::new();
    for piece in group {
        primitive(&mut primitives, &piece.drawing, at);
    }
    let _ = writeln!(
        o,
        "\t(pad {} smd custom (at {}) (size {size} {size}) (layers {}) \
         (options (clearance outline) (anchor circle)) (primitives{primitives}))",
        quote(number),
        xy(at),
        quote(&layer_name(layer)),
        size = mm(size),
    );
}

/// Writes a drawing as copper of a pad at `origin`.
fn primitive(o: &mut String, g: &Graphic, origin: Point) {
    let shape = g.shape.translated(Point::ZERO - origin);
    let width = mm(g.stroke.width.max(0));
    let mut line = |a: Point, b: Point| {
        let _ = write!(
            o,
            " (gr_line (start {}) (end {}) (width {width}))",
            xy(a),
            xy(b)
        );
    };
    match &shape {
        Shape::Line { start, end } => line(*start, *end),
        Shape::Polyline { points } => {
            for pair in points.windows(2) {
                line(pair[0], pair[1]);
            }
        }
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            // KiCad joins the primitives of a pad to one area. Two halves are exact, also for a full turn.
            let parts = arc_parts(*start_angle, *sweep, 180.0)
                .unwrap_or_else(|| vec![(*start_angle, 180.0), (*start_angle + 180.0, 180.0)]);
            let at = |angle: f64| xy(on_circle(*center, *radius, angle));
            for (start, sweep) in parts {
                let _ = write!(
                    o,
                    " (gr_arc (start {}) (mid {}) (end {}) (width {width}))",
                    at(start),
                    at(start + sweep / 2.0),
                    at(start + sweep)
                );
            }
        }
        Shape::Bezier { points } => {
            let _ = write!(o, " (gr_curve {} (width {width}))", pts(points));
        }
        Shape::Circle { center, radius } => {
            let _ = write!(
                o,
                " (gr_circle (center {}) (end {}) (width {width}) (fill {}))",
                xy(*center),
                xy(Point::new(center.x + radius, center.y)),
                if g.filled { "yes" } else { "no" }
            );
        }
        Shape::Polygon(polygon) => {
            let _ = write!(
                o,
                " (gr_poly {} (width {width}) (fill yes))",
                pts(&without_holes(polygon))
            );
        }
        // `sort` makes polygons of the first and leaves the others with the drawings.
        Shape::Rect { .. } | Shape::Ellipse { .. } => {}
    }
}

/// The outline of a polygon with each hole joined to it by a cut without width, the form that KiCad
/// itself stores an area with holes in. Holes that overlap are one.
pub(super) fn without_holes(polygon: &Polygon) -> Vec<Point> {
    let mut ring = contour_points(&polygon.outline);
    let right = |hole: &[Point]| {
        let ends = hole.iter().enumerate().max_by_key(|(_, p)| p.x);
        ends.map(|(i, p)| (i, *p))
    };
    let turns_left = |ring: &[Point]| signed_area(ring) > 0.0;
    let leftward = |hole: &Contour| {
        let mut hole = contour_points(hole);
        if !turns_left(&hole) {
            hole.reverse();
        }
        hole
    };
    let mut holes = merged(&polygon.holes.iter().map(leftward).collect::<Vec<_>>());
    // Against the direction of the outline, for programs that count turns to tell inside from outside.
    if turns_left(&ring) {
        for hole in &mut holes {
            hole.reverse();
        }
    }
    // The rightmost first: the cut of a hole can then end at one that is already joined.
    holes.sort_by_key(|hole| std::cmp::Reverse(right(hole).map(|(_, p)| p.x)));
    for hole in holes {
        let Some((start, from)) = right(&hole) else {
            continue;
        };
        let next = |i: usize| ring[(i + 1) % ring.len()];
        let meets = ring.iter().enumerate().filter_map(|(i, &a)| {
            let b = next(i);
            if (a.y > from.y) == (b.y > from.y) {
                return None;
            }
            let t = (from.y - a.y) as f64 / (b.y - a.y) as f64;
            let x = a.x + ((b.x - a.x) as f64 * t).round() as Coord;
            (x >= from.x).then_some((x, i))
        });
        // A hole outside the outline takes nothing away.
        let Some((x, edge)) = meets.min() else {
            continue;
        };
        let at = Point::new(x, from.y);
        let mut cut = vec![at];
        cut.extend(hole[start..].iter().chain(&hole[..=start]));
        cut.push(at);
        ring.splice((edge + 1)..=edge, cut);
    }
    ring
}

/// A point well inside a polygon and its distance from the nearest edge.
pub(super) fn inner_point(polygon: &Polygon) -> Option<(Point, Coord)> {
    /// Lines across the polygon that are tried.
    const TRIES: i64 = 16;
    let rings: Vec<Vec<Point>> = std::iter::once(&polygon.outline)
        .chain(&polygon.holes)
        .map(contour_points)
        .collect();
    let around = polygon.outline.bbox();
    let mut best: Option<(Point, Coord)> = None;
    for step in 0..TRIES {
        let y = around.min.y + around.height() / (2 * TRIES) * (2 * step + 1);
        let mut crossings: Vec<Coord> = rings
            .iter()
            .flat_map(|ring| ring.iter().zip(ring.iter().cycle().skip(1)))
            .filter(|(a, b)| (a.y > y) != (b.y > y))
            .map(|(a, b)| {
                let t = (y - a.y) as f64 / (b.y - a.y) as f64;
                a.x + ((b.x - a.x) as f64 * t).round() as Coord
            })
            .collect();
        crossings.sort_unstable();
        for inside in crossings.as_chunks::<2>().0 {
            let at = Point::new(i64::midpoint(inside[0], inside[1]), y);
            let edges = rings
                .iter()
                .flat_map(|ring| ring.iter().zip(ring.iter().cycle().skip(1)));
            let nearest = edges
                .map(|(a, b)| to_line(at, [*a, *b]))
                .fold(f64::MAX, f64::min);
            let reach = nearest as Coord;
            if reach > best.map_or(0, |(_, reach)| reach) {
                best = Some((at, reach));
            }
        }
    }
    best
}
