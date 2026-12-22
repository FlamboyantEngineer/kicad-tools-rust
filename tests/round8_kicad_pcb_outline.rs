//! Board outlines from the drawings on Edge.Cuts.

use ecad_model::Design;
use ecad_model::geometry::{Contour, Shape, to_mm};
use kicad_tools::read_board;

fn board(items: &str) -> Design {
    let text = format!(
        r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (31 "B.Cu" signal)
        (37 "F.SilkS" user) (44 "Edge.Cuts" user)) {items})"#
    );
    read_board("t.kicad_pcb", &text).unwrap()
}

/// Lines on Edge.Cuts through `points`.
fn lines(points: &[(f64, f64)]) -> String {
    let line = |w: &[(f64, f64)]| {
        format!(
            r#"(gr_line (start {} {}) (end {} {}) (stroke (width 0.1)) (layer "Edge.Cuts"))"#,
            w[0].0, w[0].1, w[1].0, w[1].1
        )
    };
    points.windows(2).map(line).collect::<Vec<_>>().concat()
}

/// A square of 10 mm drawn as four lines, or as three when it is `open`.
fn square(x: f64, open: bool) -> String {
    let points = [(x, 0.), (x + 10., 0.), (x + 10., 10.), (x, 10.), (x, 0.)];
    lines(&points[..if open { 4 } else { 5 }])
}

/// Left, right, and the size across, in mm, sorted.
fn boxes(contours: &[Contour]) -> Vec<[f64; 3]> {
    let of = |c: &Contour| {
        let b = c.bbox();
        [to_mm(b.min.x), to_mm(b.max.x), to_mm(b.height())]
    };
    let mut boxes: Vec<_> = contours.iter().map(of).collect();
    boxes.sort_by(|a, b| a[0].total_cmp(&b[0]));
    boxes
}

fn outlines_and_cutouts(design: &Design) -> (Vec<[f64; 3]>, Vec<[f64; 3]>) {
    let board = design.board.as_ref().unwrap();
    (boxes(&board.outlines), boxes(&board.cutouts))
}

fn codes(design: &Design) -> Vec<&str> {
    design.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

/// MG8-1: a panel without gaps has each shared edge twice.
#[test]
fn boards_that_share_an_edge_are_all_read() {
    let design = board(&(square(0., false) + &square(10., false) + &square(20., false)));
    let expected = vec![[0., 10., 10.], [10., 20., 10.], [20., 30., 10.]];
    assert_eq!(outlines_and_cutouts(&design), (expected, vec![]));
    assert_eq!(codes(&design), [""; 0]);
}

const ARC: &str =
    r#"(gr_arc (start 5 0) (mid -5 0) (end 5 0) (stroke (width 0.1)) (layer "Edge.Cuts"))"#;

/// KP8-10, MG8-5: equal ends and another point between them are a whole circle.
#[test]
fn a_circle_written_as_one_arc_is_a_board_a_cutout_or_a_drawing() {
    let design = board(ARC);
    assert_eq!(
        outlines_and_cutouts(&design),
        (vec![[-5., 5., 10.]], vec![])
    );
    assert_eq!(codes(&design), [""; 0]);

    let square = lines(&[(-9., -9.), (9., -9.), (9., 9.), (-9., 9.), (-9., -9.)]);
    let design = board(&(square + ARC));
    assert_eq!(
        outlines_and_cutouts(&design),
        (vec![[-9., 9., 18.]], vec![[-5., 5., 10.]])
    );

    let design = board(&format!(
        r#"{} (footprint "A" (layer "F.Cu") (at 20 0 90) {}
          (pad "1" smd custom (at 0 0) (size 1 1) (layers "F.Cu") (primitives {})))
        (zone (net 0) (layer "F.Cu") (polygon (pts (arc (start 5 0) (mid -5 0) (end 5 0)))))"#,
        ARC.replace("Edge.Cuts", "F.SilkS"),
        ARC.replace("gr_arc", "fp_arc"),
        ARC,
    ));
    assert_eq!(
        outlines_and_cutouts(&design),
        (vec![[15., 25., 10.]], vec![])
    );
    let board = design.board.unwrap();
    for graphic in &board.graphics {
        let Shape::Arc { radius, sweep, .. } = graphic.shape else {
            panic!("{:?}", graphic.shape)
        };
        assert_eq!((to_mm(radius), sweep.abs()), (5., 360.));
    }
    assert_eq!(boxes(&[board.zones[0].outline.clone()])[0][0], -5.);
}

/// The box around open drawings takes in the closed shapes inside it, not the boards beside it.
#[test]
fn a_closed_board_beside_an_open_one_stays_a_board() {
    let hole = r#"(gr_circle (center 3 3) (end 4 3) (layer "Edge.Cuts"))"#;
    let island = r#"(gr_circle (center 3 3) (end 3.5 3) (layer "Edge.Cuts"))"#;
    let hole_beside = r#"(gr_circle (center 25 3) (end 26 3) (layer "Edge.Cuts"))"#;
    let items = square(0., true) + hole + island + &square(20., false) + hole_beside;
    let design = board(&items);
    assert_eq!(
        outlines_and_cutouts(&design),
        (
            vec![[0., 10., 10.], [2.5, 3.5, 1.], [20., 30., 10.]],
            vec![[2., 4., 2.], [24., 26., 2.]]
        )
    );
    assert_eq!(codes(&design), ["kicad.pcb.open-outline"]);
}

/// Stray lines do not turn a closed board into a hole.
#[test]
fn stray_lines_leave_a_closed_board_as_it_is() {
    for stray in [
        lines(&[(2., 2.), (4., 3.)]),
        lines(&[(5., 5.), (14., 5.)]),
        lines(&[(9., 5.), (40., 5.)]),
        lines(&[(0., 0.), (10., 10.)]),
    ] {
        let design = board(&(square(0., false) + &stray));
        assert_eq!(
            outlines_and_cutouts(&design),
            (vec![[0., 10., 10.]], vec![]),
            "{stray}"
        );
        assert_eq!(codes(&design), ["kicad.pcb.open-outline"], "{stray}");
    }
}

/// MG8-11: closed shapes that enclose nothing.
#[test]
fn flat_closed_shapes_on_the_edge_layer_are_reported() {
    let flat = r#"(gr_circle (center 5 5) (end 5 5) (layer "Edge.Cuts"))
        (gr_rect (start 1 1) (end 1 4) (layer "Edge.Cuts"))"#;
    let design = board(&(square(0., false) + flat));
    assert_eq!(
        outlines_and_cutouts(&design),
        (vec![[0., 10., 10.]], vec![])
    );
    assert_eq!(codes(&design), ["kicad.pcb.unsupported"]);
    let message = &design.diagnostics[0].message;
    assert!(message.ends_with("(not in the outline): 2 item(s)"));
}
