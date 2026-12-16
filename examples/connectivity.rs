//! Checks that every wire end touches a pin, label, junction, sheet pin or another wire.

use std::collections::HashMap;
use std::path::Path;

use ecad_model::Point;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: connectivity <file.kicad_sch>");
    let design = kicad_tools::read_schematic(Path::new(&path)).expect("parse");
    for sheet in &design.schematic.unwrap().sheets {
        let mut ends: HashMap<Point, usize> = HashMap::new();
        for w in &sheet.wires {
            for p in [w.points.first(), w.points.last()].into_iter().flatten() {
                *ends.entry(*p).or_default() += 1;
            }
        }
        let mut anchors: Vec<Point> = sheet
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
            sheet.wires.iter().any(|w| {
                w.points.windows(2).any(|s| {
                    let (a, b) = (s[0], s[1]);
                    let cross = i128::from(b.x - a.x) * i128::from(p.y - a.y)
                        - i128::from(b.y - a.y) * i128::from(p.x - a.x);
                    cross == 0
                        && p.x >= a.x.min(b.x)
                        && p.x <= a.x.max(b.x)
                        && p.y >= a.y.min(b.y)
                        && p.y <= a.y.max(b.y)
                        && p != a
                        && p != b
                })
            })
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
                    -p.y as f64 / 1e6
                );
            }
        }
        let pins = sheet
            .symbols
            .iter()
            .flat_map(|s| &s.pins)
            .filter(|p| !p.hidden)
            .count();
        let pins_on_wires = sheet
            .symbols
            .iter()
            .flat_map(|s| &s.pins)
            .filter(|p| ends.contains_key(&p.position) || on_wire(p.position))
            .count();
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
