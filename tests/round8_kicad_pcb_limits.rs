//! Small files that ask for much time or memory.

use std::time::{Duration, Instant};

use ecad_model::board::{Board, PadCopper};
use ecad_model::layer::Layer;
use ecad_model::{Design, geometry::mm};
use kicad_tools::read_board;

const LAYERS: &str =
    r#"(layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user))"#;

fn board(version: u64, items: &str) -> Design {
    let text = format!("(kicad_pcb (version {version}) {LAYERS} {items})");
    read_board("t.kicad_pcb", &text).unwrap()
}

/// FZ8-10: pads on one spot that remove their unused lands never keep each other's; each used to
/// ask every other one.
#[test]
fn unused_lands_of_many_pads_on_one_spot_take_linear_time() {
    let pads = |n: usize, mode: &str, drill: f64| -> String {
        // Sizes differ, so that no two pads are the same.
        (0..n)
            .map(|i| {
                let size = 300.0 + i as f64 * 1e-5;
                format!(
                    r#"(pad "{i}" thru_hole circle (at 0 0) (size {size} 1) (drill {drill}) (layers "*.Cu") {mode})"#
                )
            })
            .collect::<Vec<_>>()
            .concat()
    };
    let removing = "(remove_unused_layers yes)";
    let bare = |b: &Board, i: usize, drill| {
        let land = b.pads[i].copper_on(Layer::Copper(1));
        matches!(land, Some(PadCopper { size, .. }) if size.width == mm(drill))
    };
    // The large hole covers too many grid cells to go through them.
    for drill in [0.8, 200.0] {
        let kept = pads(1, "", drill);
        let items = format!(
            r#"(footprint "A" (layer "F.Cu") {} {})"#,
            pads(12_000, removing, drill),
            pads(3_000, "", drill)
        );
        let start = Instant::now();
        let design = board(20_241_229, &items);
        let time = start.elapsed();
        assert!(time < Duration::from_secs(8), "{time:?}");
        let b = design.board.unwrap();
        assert!(bare(&b, 0, drill) && bare(&b, 11_999, drill));
        // A pad of another footprint still keeps them.
        let items = format!(
            r#"(footprint "A" (layer "F.Cu") {}) (footprint "B" (layer "F.Cu") {kept})"#,
            pads(10, removing, drill)
        );
        let b = board(20_241_229, &items).board.unwrap();
        assert!((0..10).all(|i| !bare(&b, i, drill)));
    }
}
