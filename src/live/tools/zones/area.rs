//! The areas of zones: reading and writing outlines, and what two areas have in common.

use ecad_model::geometry::{Contour, PathSegment, Point, Shape};
use i_overlay::core::{fill_rule::FillRule, overlay_rule::OverlayRule};
use i_overlay::float::{simplify::SimplifyShape, single::SingleFloatOverlay};

use super::super::super::geometry::point;
use super::super::super::proto::Message;
use super::super::{ApiError, invalid, vector_nm};

/// How far a straight piece may be from the arc it stands for, in nanometres.
const ARC_TOLERANCE: f64 = 2_000.0;

/// What is left of edges that lie on each other after rounding, in square nanometres, is no area.
const NOTHING: f64 = 1e6;

type Ring = Vec<[f64; 2]>;

/// Shapes that do not overlap, in nanometres. The first ring of each is its edge, the others are holes.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Area(Vec<Vec<Ring>>);

/// A place or a corner in whole nanometres.
pub(in super::super) type Corner = [i64; 2];

fn float(points: &[Corner]) -> Ring {
    points.iter().map(|p| p.map(|n| n as f64)).collect()
}

fn doubled_area(ring: &[[f64; 2]]) -> f64 {
    let next = ring.iter().cycle().skip(1);
    let pairs = ring.iter().zip(next);
    pairs.map(|(a, b)| a[0] * b[1] - a[1] * b[0]).sum()
}

/// The corners of a `common.types.PolyLine`. An arc becomes short straight pieces.
pub(super) fn corners_of(line: &Message) -> Vec<Corner> {
    let mut out: Vec<Corner> = Vec::new();
    for node in line.messages("nodes") {
        if let Some(at) = node.message("point") {
            out.push(point(at));
            continue;
        }
        let of = |field: &str| {
            let [x, y] = node.message(field).map(point).unwrap_or_default();
            Point::new(x, y)
        };
        let (start, end) = (of("arc.start"), of("arc.end"));
        let segment = match Shape::arc_through(start, of("arc.mid"), end) {
            Shape::Arc { center, sweep, .. } => PathSegment::Arc {
                center,
                to: end,
                sweep,
            },
            _ => PathSegment::Line { to: end },
        };
        let arc = Contour {
            start,
            segments: vec![segment],
        };
        out.extend(arc.flatten(ARC_TOLERANCE).iter().map(|p| [p.x, p.y]));
        // `flatten` leaves the end out where it is the start, and it closes the arc then.
        out.push([end.x, end.y]);
    }
    out.dedup();
    while out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    out
}

/// How many arcs a `common.types.PolySet` has.
pub(super) fn arcs(polygons: &Message) -> usize {
    let of = |path: &str| polygons.messages(path).filter(|n| n.has("arc")).count();
    of("polygons.outline.nodes") + of("polygons.holes.nodes")
}

/// The corners of an outline that has an area.
///
/// # Errors
/// When it has none.
pub(in super::super) fn corners(given: Vec<Corner>) -> Result<Vec<Corner>, ApiError> {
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

/// Corners as a closed `common.types.PolyLine`.
pub(super) fn closed_line(points: &[Corner]) -> Message {
    let nodes = points
        .iter()
        .map(|p| Message::new("common.types.PolyLineNode").with("point", vector_nm(*p)));
    Message::new("common.types.PolyLine")
        .with_all("nodes", nodes)
        .with("closed", true)
}

/// Corners as a `common.types.PolygonWithHoles` without holes.
pub(in super::super) fn polygon(points: &[Corner]) -> Message {
    Message::new("common.types.PolygonWithHoles").with("outline", closed_line(points))
}

/// The area of a `common.types.PolySet` whose parts do not overlap, such as a fill, in square nanometres, and
/// how many parts it has.
pub(super) fn size_of(polygons: &Message) -> (f64, usize) {
    let size = |line: &Message| doubled_area(&float(&corners_of(line))).abs() / 2.0;
    let (mut total, mut parts) = (0.0, 0);
    for polygon in polygons.messages("polygons") {
        total += polygon.message("outline").map_or(0.0, size);
        total -= polygon.messages("holes").map(size).sum::<f64>();
        parts += 1;
    }
    (total, parts)
}

impl Area {
    /// The area inside a closed line, in either direction.
    pub(super) fn inside(points: &[Corner]) -> Self {
        Self::union(vec![float(points)])
    }

    fn union(mut rings: Vec<Ring>) -> Self {
        rings.retain(|r| r.len() > 2);
        for ring in &mut rings {
            if doubled_area(ring) < 0.0 {
                ring.reverse();
            }
        }
        if rings.is_empty() {
            return Self::default();
        }
        Self(rings.simplify_shape(FillRule::NonZero)).cleaned()
    }

    /// The area of a `common.types.PolySet`.
    pub(super) fn of(polygons: &Message) -> Self {
        let mut all = Self::default();
        for polygon in polygons.messages("polygons") {
            let outline = polygon.message("outline").map(corners_of);
            let holes = polygon.messages("holes").map(|h| float(&corners_of(h)));
            let holes = Self::union(holes.collect());
            let outline = Self::inside(&outline.unwrap_or_default());
            all = all.plus(&outline.minus(&holes));
        }
        all
    }

    /// Leaves out what only rounding made.
    fn cleaned(mut self) -> Self {
        for shape in &mut self.0 {
            let mut edge = true;
            shape.retain(|ring| {
                let first = std::mem::take(&mut edge);
                first || doubled_area(ring).abs() / 2.0 > NOTHING
            });
        }
        self.0.retain(|shape| {
            shape
                .first()
                .is_some_and(|r| doubled_area(r).abs() / 2.0 > NOTHING)
        });
        self
    }

    fn overlay(&self, other: &Self, rule: OverlayRule) -> Self {
        match (self.is_empty(), other.is_empty(), rule) {
            (true, _, OverlayRule::Union) => return other.clone(),
            (true, ..) | (_, true, OverlayRule::Intersect) => return Self::default(),
            (_, true, _) => return self.clone(),
            _ => {}
        }
        Self(self.0.overlay(&other.0, rule, FillRule::NonZero)).cleaned()
    }

    pub(super) fn plus(&self, other: &Self) -> Self {
        self.overlay(other, OverlayRule::Union)
    }

    pub(super) fn minus(&self, other: &Self) -> Self {
        self.overlay(other, OverlayRule::Difference)
    }

    pub(super) fn common(&self, other: &Self) -> Self {
        self.overlay(other, OverlayRule::Intersect)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Its size in square nanometres.
    pub(super) fn size(&self) -> f64 {
        let of = |shape: &Vec<Ring>| {
            let mut rings = shape.iter().map(|r| doubled_area(r).abs() / 2.0);
            rings.next().unwrap_or_default() - rings.sum::<f64>()
        };
        self.0.iter().map(of).sum()
    }

    /// `[left, top, right, bottom]`.
    pub(super) fn bounds(&self) -> Option<[f64; 4]> {
        let mut points = self.0.iter().flatten().flatten();
        let first = points.next()?;
        let start = [first[0], first[1], first[0], first[1]];
        Some(points.fold(start, |b, p| {
            [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ]
        }))
    }

    pub(super) fn contains(&self, [x, y]: Corner) -> bool {
        let (x, y) = (x as f64, y as f64);
        let mut inside = false;
        for ring in self.0.iter().flatten() {
            for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                let crosses = (a[1] > y) != (b[1] > y);
                if crosses && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] {
                    inside = !inside;
                }
            }
        }
        inside
    }

    /// Each connected part, the largest first.
    pub(super) fn parts(self) -> Vec<Self> {
        let mut parts: Vec<_> = self.0.into_iter().map(|s| Self(vec![s])).collect();
        parts.sort_by(|a, b| b.size().total_cmp(&a.size()));
        parts
    }

    /// The area as a `common.types.PolySet`.
    pub(super) fn message(&self) -> Message {
        let whole = |ring: &Ring| -> Vec<Corner> {
            let mut points: Vec<_> = ring.iter().map(|p| p.map(|n| n.round() as i64)).collect();
            points.dedup();
            points
        };
        let shapes = self.0.iter().filter_map(|shape| {
            let (outline, holes) = shape.split_first()?;
            let holes = holes.iter().map(|h| closed_line(&whole(h)));
            Some(polygon(&whole(outline)).with_all("holes", holes))
        });
        Message::new("common.types.PolySet").with_all("polygons", shapes)
    }
}

/// Refuses an outline that KiCad cannot fill as one area.
///
/// # Errors
/// When it crosses or touches itself.
pub(super) fn one_area(points: &[Corner]) -> Result<(), ApiError> {
    let rings = vec![float(points)];
    let shapes = Area(rings.simplify_shape(FillRule::EvenOdd)).cleaned();
    if matches!(shapes.0.as_slice(), [shape] if shape.len() == 1) {
        return Ok(());
    }
    Err(invalid(
        "the outline crosses or touches itself: give one simple line, and areas to leave out in holes",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: i64, y: i64, side: i64) -> Vec<Corner> {
        let mm = 1_000_000;
        [[x, y], [x + side, y], [x + side, y + side], [x, y + side]]
            .map(|p| p.map(|n| n * mm))
            .to_vec()
    }

    const MM2: f64 = 1e12;

    #[test]
    fn areas_are_joined_and_cut() {
        let (a, b) = (
            Area::inside(&square(0, 0, 10)),
            Area::inside(&square(5, 5, 10)),
        );
        assert!((a.plus(&b).size() / MM2 - 175.0).abs() < 1e-6);
        assert!((a.common(&b).size() / MM2 - 25.0).abs() < 1e-6);
        let ring = a.minus(&Area::inside(&square(2, 2, 2)));
        assert_eq!(ring.message().list("polygons.holes").len(), 1);
        assert!(!ring.contains([3_000_000; 2]) && ring.contains([6_000_000; 2]));
        assert_eq!(Area::of(&ring.message()), ring);
        // Neighbours have an edge in common and no area.
        assert!(a.common(&Area::inside(&square(10, 0, 10))).is_empty());
        let slit: Vec<_> = [[4, -1], [5, -1], [5, 11], [4, 11]]
            .map(|p: Corner| p.map(|n| n * 1_000_000))
            .to_vec();
        let parts = a.minus(&Area::inside(&slit)).parts();
        let sizes: Vec<_> = parts.iter().map(|p| (p.size() / MM2).round()).collect();
        assert_eq!(sizes, [50.0, 40.0]);
    }

    #[test]
    fn a_line_that_crosses_itself_is_no_outline() {
        let mut points = square(0, 0, 10);
        assert!(one_area(&points).is_ok());
        points.reverse();
        assert!(one_area(&points).is_ok());
        points.swap(0, 1);
        assert!(one_area(&points).is_err());
    }

    #[test]
    fn an_arc_becomes_corners() {
        let at = |x: i64, y: i64| vector_nm([x * 1_000_000, y * 1_000_000]);
        let half = |a, m, b| {
            Message::new("common.types.PolyLineNode")
                .with("arc.start", a)
                .with("arc.mid", m)
                .with("arc.end", b)
        };
        let line = Message::new("common.types.PolyLine").with_all(
            "nodes",
            [
                half(at(10, 0), at(0, 10), at(-10, 0)),
                half(at(-10, 0), at(0, -10), at(10, 0)),
            ],
        );
        let circle = Area::inside(&corners_of(&line)).size() / MM2;
        assert!((circle - 314.159).abs() < 0.2, "{circle}");
    }
}
