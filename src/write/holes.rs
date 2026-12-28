//! Holes of an area that overlap, as one.
//!
//! The form in which KiCad stores an area with holes counts how often an edge is crossed. Two holes that overlap
//! would leave copper where they do, so their common outline is cut out instead.

use std::collections::HashMap;

use ecad_model::geometry::{BBox, Coord, Point};

use super::copper::overlap;
use crate::pcb::point_in_ring;

/// The holes without what they share: each edge that is left has an area with copper on one side only. A ring runs
/// to the left around a hole, and to the right around copper that holes enclose together. `holes` run to the
/// left.
pub(super) fn merged(holes: &[Vec<Point>]) -> Vec<Vec<Point>> {
    let boxes: Vec<BBox> = (holes.iter())
        .map(|hole| hole.iter().copied().collect())
        .collect();
    let mut left: Vec<usize> = (0..holes.len()).collect();
    let mut out = Vec::with_capacity(holes.len());
    while !left.is_empty() {
        let mut group = vec![left.remove(0)];
        let mut next = 0;
        while let Some(&own) = group.get(next) {
            let near = |other: &usize| overlap(&boxes[own], &boxes[*other]);
            let (joined, apart): (Vec<_>, Vec<_>) = left.into_iter().partition(near);
            left = apart;
            group.extend(joined);
            next += 1;
        }
        // In the order of the holes.
        group.sort_unstable();
        let rings: Vec<&[Point]> = group.iter().map(|i| holes[*i].as_slice()).collect();
        match rings[..] {
            [ring] => out.push(ring.to_vec()),
            // Where rounding leaves a gap the holes stay as they are.
            _ => match chained(&outer_edges(&rings)) {
                Some(rings) => out.extend(rings),
                None => out.extend(rings.iter().map(|ring| ring.to_vec())),
            },
        }
    }
    out
}

fn edges(ring: &[Point]) -> impl Iterator<Item = [Point; 2]> + '_ {
    let pairs = ring.iter().zip(ring.iter().cycle().skip(1));
    pairs.map(|(a, b)| [*a, *b]).filter(|[a, b]| a != b)
}

/// The parts of all edges that lie in no other ring.
fn outer_edges(rings: &[&[Point]]) -> Vec<[Point; 2]> {
    let mut parts: Vec<(usize, [Point; 2])> = Vec::new();
    for (i, ring) in rings.iter().enumerate() {
        for own in edges(ring) {
            let mut stops = vec![own[0], own[1]];
            for (_, other) in rings.iter().enumerate().filter(|(j, _)| *j != i) {
                for edge in edges(other) {
                    meetings(own, edge, &mut stops);
                }
            }
            stops.sort_by_key(|p| {
                let (x, y) = (i128::from(p.x - own[0].x), i128::from(p.y - own[0].y));
                x * x + y * y
            });
            stops.dedup();
            parts.extend(stops.windows(2).map(|w| (i, [w[0], w[1]])));
        }
    }
    let mut known: HashMap<[Point; 2], usize> = HashMap::new();
    for (i, part) in &parts {
        known.entry(*part).or_insert(*i);
    }
    // Twice as large, so that the middle of a part is a whole number.
    let double: Vec<Vec<Point>> = rings
        .iter()
        .map(|ring| ring.iter().map(|p| Point::new(2 * p.x, 2 * p.y)).collect())
        .collect();
    let is_outer = |(i, [a, b]): &&(usize, [Point; 2])| {
        // Holes that touch along an edge are one there, and of an edge that two have one is enough.
        if known.contains_key(&[*b, *a]) || known.get(&[*a, *b]) != Some(i) {
            return false;
        }
        let middle = Point::new(a.x + b.x, a.y + b.y);
        let within = |ring: &Vec<Point>| {
            point_in_ring(ring, middle) && !edges(ring).any(|edge| is_on(edge, middle))
        };
        let mut others = double.iter().enumerate().filter(|(j, _)| j != i);
        !others.any(|(_, ring)| within(ring))
    };
    let outer = parts.iter().filter(is_outer);
    outer.map(|(_, part)| *part).collect()
}

/// Which side of a line a point is on, 0 on it.
fn side([a, b]: [Point; 2], p: Point) -> i128 {
    let (dx, dy) = (i128::from(b.x - a.x), i128::from(b.y - a.y));
    (dx * i128::from(p.y - a.y) - dy * i128::from(p.x - a.x)).signum()
}

fn is_on(edge: [Point; 2], p: Point) -> bool {
    let [a, b] = edge;
    side(edge, p) == 0
        && (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
        && (a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y)
}

/// Adds the points in which `own` meets `other`.
fn meetings(own: [Point; 2], other: [Point; 2], out: &mut Vec<Point>) {
    let [a, b] = own;
    let [c, d] = other;
    out.extend([c, d].into_iter().filter(|p| is_on(own, *p)));
    let sides = [side(other, a), side(other, b), side(own, c), side(own, d)];
    if sides[0] * sides[1] >= 0 || sides[2] * sides[3] >= 0 {
        return;
    }
    // From the same end for both edges, so that both get the same point.
    let ([a, b], [c, d]) = if (a, b) < (c, d) {
        (own, other)
    } else {
        (other, own)
    };
    let (x, y) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let (u, v) = ((d.x - c.x) as f64, (d.y - c.y) as f64);
    let t = ((c.x - a.x) as f64 * v - (c.y - a.y) as f64 * u) / (x * v - y * u);
    out.push(Point::new(
        a.x + (x * t).round() as Coord,
        a.y + (y * t).round() as Coord,
    ));
}

/// The rings that the edges form end to end. `None` when one does not close.
fn chained(edges: &[[Point; 2]]) -> Option<Vec<Vec<Point>>> {
    let mut from: HashMap<Point, Vec<Point>> = HashMap::new();
    for [a, b] in edges.iter().rev() {
        from.entry(*a).or_default().push(*b);
    }
    let mut out = Vec::new();
    for [start, _] in edges {
        let mut ring = vec![*start];
        let mut at = *start;
        while let Some(next) = from.get_mut(&at).and_then(Vec::pop) {
            if next == *start {
                break;
            }
            ring.push(next);
            at = next;
        }
        if ring.len() > 2 {
            out.push(ring);
        } else if ring.len() == 2 {
            return None;
        }
    }
    from.values().all(Vec::is_empty).then_some(out)
}

#[cfg(test)]
mod tests {
    use ecad_model::geometry::signed_area;

    use super::*;

    fn rect(x0: Coord, y0: Coord, x1: Coord, y1: Coord) -> Vec<Point> {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            .map(|(x, y)| Point::new(x, y))
            .to_vec()
    }

    fn areas(holes: &[Vec<Point>]) -> Vec<f64> {
        merged(holes).iter().map(|ring| signed_area(ring)).collect()
    }

    #[test]
    fn holes_that_overlap_become_one() {
        let one = || rect(0, 0, 10, 10);
        for (other, wanted) in [
            // Apart, across a corner, along an edge, inside, the same, and as a cross.
            (rect(20, 0, 30, 10), vec![100.0, 100.0]),
            (rect(5, 5, 15, 15), vec![175.0]),
            (rect(10, 0, 20, 10), vec![200.0]),
            (rect(2, 2, 4, 4), vec![100.0]),
            (one(), vec![100.0]),
            (rect(-5, 4, 15, 6), vec![120.0]),
            // One edge partly in common, on the same side.
            (rect(4, 0, 15, 5), vec![125.0]),
        ] {
            assert_eq!(areas(&[one(), other.clone()]), wanted, "{other:?}");
        }
    }

    #[test]
    fn holes_can_enclose_copper_together() {
        let sides = vec![
            rect(0, 0, 30, 10),
            rect(20, 0, 30, 30),
            rect(0, 20, 30, 30),
            rect(0, 0, 10, 30),
        ];
        assert_eq!(areas(&sides), [900.0, -100.0]);
    }

    #[test]
    fn slanted_edges_meet_in_one_point() {
        let turned = [(1, 5), (17, 3), (23, 19), (4, 21)].map(|(x, y)| Point::new(x, y));
        let area = areas(&[rect(0, 0, 10, 40), turned.to_vec()]);
        assert_eq!(area.len(), 1);
        assert!(area[0] > 500.0 && area[0] < 660.0, "{area:?}");
    }
}
