//! Corner cases of the board and footprint readers.

use ecad_model::Design;
use ecad_model::geometry::mm;
use kicad_tools::read_board;

/// The layer table of a two-layer board.
const LAYERS: &str =
    r#"(layers (0 "F.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user) (44 "Edge.Cuts" user))"#;

fn board(items: &str) -> Design {
    read_board("t.kicad_pcb", &format!("(kicad_pcb {items})")).unwrap()
}

fn messages(design: &Design) -> Vec<&str> {
    let messages = design.diagnostics.iter().map(|d| d.message.as_str());
    messages.collect()
}

/// KP8-1: KiCad 4 and 5 leave the drill out of a via that uses the one of its net class.
#[test]
fn a_via_without_a_drill_takes_the_one_of_its_net_class() {
    let vias = r#"(net 0 "") (net 1 GND) (net 2 V) (net 3 X)
        (via (at 1 1) (size 0.8) (layers F.Cu B.Cu) (net 1))
        (via (at 2 1) (size 0.8) (layers F.Cu B.Cu) (net 2))
        (via micro (at 3 1) (size 0.3) (layers F.Cu B.Cu) (net 1))
        (via (at 4 1) (size 0.8) (drill 0.6) (layers F.Cu B.Cu) (net 1))
        (via (at 5 1) (size 0.8) (layers F.Cu B.Cu) (net 3))
        (via (at 6 1) (size 0.8) (layers F.Cu B.Cu) (net 0))"#;
    // The classes come after the vias here: the order in the file does not matter.
    let classes = r#"(net_class Default "" (via_dia 0.8) (via_drill 0.4) (uvia_drill 0.1) (add_net V))
        (net_class P "" (via_dia 0.8) (via_drill 0.5) (uvia_drill 0.12) (add_net GND))
        (net_class Q "" (add_net X))"#;
    let drills = |d: &Design| -> Vec<_> {
        let vias = &d.board.as_ref().unwrap().vias;
        vias.iter().map(|v| v.drill).collect()
    };
    let design = board(&format!("(version 20171130) {LAYERS} {vias} {classes}"));
    assert_eq!(
        drills(&design),
        [0.5, 0.4, 0.12, 0.6, 0.4, 0.4].map(mm),
        "own class, Default, micro, own drill, class without a drill, no net"
    );
    assert_eq!(messages(&design), [""; 0]);

    let design = board(&format!("(version 20171130) {LAYERS} {vias}"));
    assert_eq!(drills(&design), [0.0, 0.0, 0.0, 0.6, 0.0, 0.0].map(mm));
    assert_eq!(
        messages(&design),
        ["via without a drill (net class default unknown, 0 used): 5 item(s)"]
    );
}
