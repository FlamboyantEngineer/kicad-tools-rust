//! Prints what the reader found in a KiCad file.

use std::path::Path;

fn main() {
    let path = std::env::args().nth(1).expect("usage: summary <file>");
    let design = if path.ends_with(".kicad_sch") {
        kicad_tools::read_schematic(Path::new(&path))
    } else {
        let text = std::fs::read_to_string(&path).expect("read file");
        kicad_tools::read_any(&path, &text)
    }
    .expect("parse");
    if let Some(b) = &design.board {
        println!(
            "board: {} copper layers, {} components, {} pads, {} tracks, {} vias, {} zones, {} graphics, {} texts, {} nets, {} outlines, {} cutouts",
            b.copper_layer_count,
            b.components.len(),
            b.pads.len(),
            b.tracks.len(),
            b.vias.len(),
            b.zones.len(),
            b.graphics.len(),
            b.texts.len(),
            b.nets.len(),
            b.outlines.len(),
            b.cutouts.len()
        );
        let bb = b.bbox();
        println!(
            "bbox: {:.2} x {:.2} mm",
            bb.width() as f64 / 1e6,
            bb.height() as f64 / 1e6
        );
    }
    if let Some(s) = &design.schematic {
        for sheet in &s.sheets {
            let pins: usize = sheet.symbols.iter().map(|s| s.pins.len()).sum();
            println!(
                "sheet {}: {} symbols, {} pins, {} wires, {} labels, {} junctions",
                sheet.name,
                sheet.symbols.len(),
                pins,
                sheet.wires.len(),
                sheet.labels.len(),
                sheet.junctions.len()
            );
        }
    }
    for d in &design.diagnostics {
        println!("{:?} {}: {}", d.severity, d.code, d.message);
    }
}
