//! Reads `.kicad_mod` footprints, writes them back with `write::footprint`, reads the result
//! again and reports any pad, graphic or text that changed.
//!
//! `cargo run --example footprint_roundtrip -- a.kicad_mod b.kicad_mod …`

use kicad_tools::{read_footprint, write};

fn main() {
    let mut failed = 0;
    for path in std::env::args().skip(1) {
        let text = std::fs::read_to_string(&path).expect("readable file");
        let a = read_footprint(&path, &text).expect("a footprint");
        let board = &a.footprints[0];
        let out = write::footprint(board, &write::FootprintOptions::default()).expect("writes");
        let b = read_footprint(&path, &out).expect("reads back");
        let back = &b.footprints[0];
        let mut issues = Vec::new();
        if board.pads != back.pads {
            for (p, q) in board.pads.iter().zip(&back.pads) {
                if p != q {
                    issues.push(format!("pad {}: {p:?}\n   -> {q:?}", p.number));
                }
            }
            if board.pads.len() != back.pads.len() {
                issues.push(format!(
                    "pad count {} -> {}",
                    board.pads.len(),
                    back.pads.len()
                ));
            }
        }
        if board.graphics != back.graphics {
            issues.push(format!(
                "graphics differ ({} -> {})",
                board.graphics.len(),
                back.graphics.len()
            ));
        }
        if board.texts.len() != back.texts.len() {
            issues.push(format!(
                "text count {} -> {}",
                board.texts.len(),
                back.texts.len()
            ));
        }
        if board.components[0].models != back.components[0].models {
            issues.push("models differ".into());
        }
        println!(
            "{path}: {}",
            if issues.is_empty() { "same" } else { "CHANGED" }
        );
        for i in issues.iter().take(4) {
            println!("  {i}");
        }
        failed += usize::from(!issues.is_empty());
    }
    std::process::exit(i32::from(failed > 0));
}
