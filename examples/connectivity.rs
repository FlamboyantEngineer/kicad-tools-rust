//! Checks that every wire end touches a pin, label, junction, sheet pin or another wire.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use ecad_model::Point;
use ecad_model::schematic::Pin;

fn inside_segment(p: Point, a: Point, b: Point) -> bool {
    if p == a
        || p == b
        || !(a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
        || !(a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y)
    {
        return false;
    }
    // Inside the bounding box the signs agree on each axis. Unsigned
    // distances keep even the widest possible coordinate products exact.
    u128::from(b.x.abs_diff(a.x)) * u128::from(p.y.abs_diff(a.y))
        == u128::from(b.y.abs_diff(a.y)) * u128::from(p.x.abs_diff(a.x))
}

fn visible_pin_counts<'a>(
    pins: impl Iterator<Item = &'a Pin>,
    touches_wire: impl Fn(Point) -> bool,
) -> (usize, usize) {
    let mut visible = 0;
    let mut connected = 0;
    for pin in pins.filter(|pin| !pin.hidden) {
        visible += 1;
        connected += usize::from(touches_wire(pin.position));
    }
    (connected, visible)
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: connectivity <file.kicad_sch>");
    let design = kicad_tools::read_schematic(Path::new(&path)).expect("parse");
    for sheet in &design.schematic.unwrap().sheets {
        // Keep the first five diagnostics in coordinate order.
        let mut ends: BTreeMap<Point, usize> = BTreeMap::new();
        for w in &sheet.wires {
            for p in [w.points.first(), w.points.last()].into_iter().flatten() {
                *ends.entry(*p).or_default() += 1;
            }
        }
        // Hidden pins still anchor wires, even though the summary omits them.
        let mut anchors: HashSet<Point> = sheet
            .symbols
            .iter()
            .flat_map(|s| s.pins.iter().map(|p| p.position))
            .collect();
        anchors.extend(sheet.labels.iter().map(|l| l.text.position));
        anchors.extend(sheet.junctions.iter().map(|j| j.position));
        anchors.extend(sheet.no_connects.iter().copied());
        anchors.extend(
            sheet
                .sheet_symbols
                .iter()
                .flat_map(|s| s.pins.iter().map(|p| p.text.position)),
        );
        anchors.extend(
            sheet
                .bus_entries
                .iter()
                .flat_map(|w| w.points.iter().copied()),
        );
        let on_wire = |p: Point| {
            sheet
                .wires
                .iter()
                .any(|w| w.points.windows(2).any(|s| inside_segment(p, s[0], s[1])))
        };
        let mut dangling = 0;
        for (p, n) in &ends {
            if *n >= 2 || anchors.contains(p) || on_wire(*p) {
                continue;
            }
            dangling += 1;
            if dangling <= 5 {
                println!(
                    "  dangling wire end at ({:.2}, {:.2}) mm",
                    p.x as f64 / 1e6,
                    -(p.y as f64) / 1e6
                );
            }
        }
        let (pins_on_wires, pins) =
            visible_pin_counts(sheet.symbols.iter().flat_map(|s| &s.pins), |p| {
                ends.contains_key(&p) || on_wire(p)
            });
        println!(
            "{}: {} wire ends, {} dangling; {} of {} visible pins touch a wire",
            sheet.name,
            ends.len(),
            dangling,
            pins_on_wires,
            pins
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wired_hidden_pins_do_not_inflate_the_visible_count() {
        let pins = [
            Pin::default(),
            Pin {
                hidden: true,
                ..Pin::default()
            },
            Pin {
                position: Point::new(1, 0),
                ..Pin::default()
            },
        ];
        assert_eq!(
            visible_pin_counts(pins.iter(), |p| p == Point::ZERO),
            (1, 2)
        );
    }

    #[test]
    fn wire_interiors_handle_reversed_slopes_and_extreme_coordinates() {
        let a = Point::new(i64::MIN, i64::MAX);
        let b = Point::new(i64::MAX, i64::MIN);
        assert!(inside_segment(Point::new(0, -1), a, b));
        assert!(inside_segment(Point::new(-1, 0), b, a));
        assert!(!inside_segment(Point::ZERO, a, b));
        assert!(!inside_segment(a, a, b));
        assert!(!inside_segment(
            Point::new(0, 2),
            Point::ZERO,
            Point::new(0, 1)
        ));
    }
}
