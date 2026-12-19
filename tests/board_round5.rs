//! Round-5 review fixes of the board and footprint reader (K5-1 … K5-10, D5-4, D5-7, D5-9).

use ecad_model::board::{Board, PadShape};
use ecad_model::geometry::{LineEndingStyle, Point, Shape, mm};
use ecad_model::layer::Layer;
use kicad_tools::{read_board, read_footprint};

fn board(text: &str) -> Board {
    read_board("t.kicad_pcb", text).unwrap().board.unwrap()
}

const FOUR_LAYERS: &str =
    r#"(layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))"#;

/// K5-1: the K4-1 hole-only lands stay for non-plated pads, footprint files and footprints
/// with their own stack-up.
#[test]
fn listed_layers_still_hold_where_kicad_keeps_them() {
    let b = board(&format!(
        r#"(kicad_pcb (version 20241229) {FOUR_LAYERS}
        (footprint "A" (layer "F.Cu")
          (pad "1" np_thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "B.Cu" "B.Mask")))
        (footprint "B" (layer "F.Cu") (stackup (layer "F.Cu") (layer "B.Cu"))
          (pad "1" thru_hole circle (at 5 0) (size 2 2) (drill 1) (layers "B.Cu" "B.Mask"))))"#
    ));
    let hole_only = |pad: &ecad_model::board::Pad, layer: Layer| {
        pad.layer_overrides
            .iter()
            .any(|(l, c)| *l == layer && c.size.width == mm(1.0))
    };
    for pad in &b.pads {
        assert!(!hole_only(pad, Layer::BOTTOM_COPPER), "{pad:?}");
        assert!(hole_only(pad, Layer::Copper(1)), "{pad:?}");
    }
    let fp = read_footprint(
        "A.kicad_mod",
        r#"(footprint "A" (layer "F.Cu")
          (pad "1" thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "F&B.Cu" "*.Mask"))
          (pad "2" thru_hole circle (at 5 0) (size 2 2) (drill 1) (layers "In1.Cu" "*.Mask")))"#,
    )
    .unwrap();
    let pad = &fp.footprints[0].pads[0];
    assert!(hole_only(pad, Layer::Copper(1)), "{pad:?}");
}

/// K5-2: footprint zone fills are in board coordinates, also in affine (20260616+) files.
#[test]
fn footprint_zone_fills_are_not_moved_twice() {
    let b = board(
        r#"(kicad_pcb (version 20261031)
        (footprint "Z" (layer "F.Cu") (transform (translate 100 50) (rotate 90))
          (zone (layer "F.Cu")
            (polygon (pts (xy -1 -1) (xy 1 -1) (xy 1 1) (xy -1 1)))
            (filled_polygon (layer "F.Cu") (pts (xy 99 49) (xy 101 49) (xy 101 51) (xy 99 51))))))"#,
    );
    let zone = &b.zones[0];
    let o = zone.outline.bbox();
    assert_eq!(
        (o.min, o.max),
        (Point::from_mm(99.0, -51.0), Point::from_mm(101.0, -49.0))
    );
    let f = zone.fill[0].outline.bbox();
    assert_eq!(
        (f.min, f.max),
        (Point::from_mm(99.0, -51.0), Point::from_mm(101.0, -49.0))
    );
}

/// K5-3: a KiCad 11 rectangle text box turns about its centre by the text angle.
#[test]
fn kicad11_text_boxes_turn_with_their_angle() {
    let b = board(
        r#"(kicad_pcb (version 20261031)
        (gr_text_box "T" (start 0 0) (end 10 4) (angle 90) (layer "F.SilkS") (border yes)
          (stroke (width 0.1)) (effects (justify left top))))"#,
    );
    let border = b.graphics[0].shape.bbox();
    assert_eq!(border.min, Point::from_mm(3.0, -7.0));
    assert_eq!(border.max, Point::from_mm(7.0, 3.0));
    // KiCad 10 files keep the stored rectangle.
    let old = board(
        r#"(kicad_pcb (version 20250101)
        (gr_text_box "T" (start 0 0) (end 10 4) (angle 90) (layer "F.SilkS") (border yes)
          (stroke (width 0.1)) (effects (justify left top))))"#,
    );
    let border = old.graphics[0].shape.bbox();
    assert_eq!(
        (border.min, border.max),
        (Point::from_mm(0.0, -4.0), Point::from_mm(10.0, 0.0))
    );
}

/// K5-4 / D5-4 / D5-7: bold base width and line spacing on board text.
#[test]
fn board_text_bold_pen_and_line_spacing() {
    let text = |version: u32| {
        board(&format!(
            r#"(kicad_pcb (version {version})
            (gr_text "B" (at 0 0) (layer "F.SilkS")
              (effects (font (size 1 1) (thickness 0.15) (line_spacing 1.5) bold))))"#
        ))
        .texts[0]
            .text
            .style
            .clone()
    };
    assert_eq!(text(20_260_825).thickness, mm(0.15));
    let new = text(20_261_031);
    assert_eq!(new.thickness, mm(0.24));
    assert!((new.line_spacing - 1.5).abs() < 1e-12);
}

/// K5-5: KiCad 5 overbars in texts and net names.
#[test]
fn kicad5_overbars_are_converted() {
    let b = board(
        r#"(kicad_pcb (version 20171130)
        (net 0 "") (net 1 "/~RESET~")
        (gr_text "~CS~ x" (at 0 0) (layer F.SilkS)))"#,
    );
    assert_eq!(b.texts[0].text.text, "~{CS} x");
    assert!(b.nets.iter().any(|n| n.name == "/~{RESET}"), "{:?}", b.nets);
    let new = board(r#"(kicad_pcb (version 20221018) (gr_text "~CS~" (at 0 0) (layer F.SilkS)))"#);
    assert_eq!(new.texts[0].text.text, "~CS~");
}

/// K5-6: dimensions, targets and tables are drawn as lines and texts.
#[test]
fn dimensions_targets_and_tables_are_drawn() {
    let b = board(
        r#"(kicad_pcb (version 20241229)
        (dimension (type aligned) (layer "F.Fab")
          (pts (xy 0 0) (xy 10 0)) (height -5)
          (gr_text "10 mm" (at 5 -6 0) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15))))
          (format (units 2) (units_format 1) (precision 4))
          (style (thickness 0.1) (arrow_length 1.27) (text_position_mode 0)
            (arrow_direction outward) (extension_height 0.58642) (extension_offset 0.5)))
        (dimension (type center) (layer "F.Fab") (pts (xy 20 0) (xy 21 0)) (style (thickness 0.1)))
        (target plus (at 30 0) (size 3) (width 0.1) (layer "Edge.Cuts"))
        (table (column_count 2) (layer "F.Fab")
          (border (external yes) (header yes) (stroke (width 0.2)))
          (separators (rows yes) (cols yes) (stroke (width 0.1)))
          (cells
            (table_cell "A" (start 0 10) (end 5 12) (layer "F.Fab") (effects (font (size 1 1))))
            (table_cell "B" (start 5 10) (end 10 12) (layer "F.Fab") (effects (font (size 1 1))))
            (table_cell "C" (start 0 12) (end 5 14) (layer "F.Fab") (effects (font (size 1 1))))
            (table_cell "D" (start 5 12) (end 10 14) (layer "F.Fab") (effects (font (size 1 1)))))))"#,
    );
    let fab: Vec<_> = b
        .graphics
        .iter()
        .filter(|g| g.layer == Layer::Fabrication(ecad_model::layer::Side::Top))
        .collect();
    // Aligned: two extension lines, the crossbar, two arrows of two strokes each.
    let lines = |y: f64| {
        fab.iter()
            .filter(|g| match g.shape {
                Shape::Line { start, end } => {
                    start.y == Point::from_mm(0.0, y).y && end.y == start.y
                }
                _ => false,
            })
            .count()
    };
    assert_eq!(lines(5.0), 1, "crossbar at the height (file y = -5)");
    let ext = fab
        .iter()
        .filter(|g| match g.shape {
            Shape::Line { start, end } => start.x == end.x && start.x == 0 && start.y != end.y,
            _ => false,
        })
        .count();
    assert_eq!(ext, 1, "one extension line at x = 0");
    assert_eq!(fab[0].stroke.width, mm(0.1));
    assert!(b.texts.iter().any(|t| t.text.text == "10 mm"));
    // Centre mark: a cross of two lines.
    assert!(fab.iter().any(|g| g.shape
        == Shape::Line {
            start: Point::from_mm(19.0, 0.0),
            end: Point::from_mm(21.0, 0.0)
        }));
    // Target: two lines and a circle on its layer.
    let target: Vec<_> = b
        .graphics
        .iter()
        .filter(|g| g.layer == Layer::BoardOutline)
        .collect();
    assert_eq!(target.len(), 3);
    assert!(target.iter().any(|g| g.shape
        == Shape::Circle {
            center: Point::from_mm(30.0, 0.0),
            radius: mm(1.0)
        }));
    // Table: four cell texts, the outer border and the separators.
    for t in ["A", "B", "C", "D"] {
        assert!(b.texts.iter().any(|x| x.text.text == t), "{t}");
    }
    assert!(
        fab.iter()
            .any(|g| matches!(g.shape, Shape::Rect { .. }) && g.stroke.width == mm(0.2))
    );
    assert!(
        fab.iter()
            .filter(|g| g.stroke.width == mm(0.1) && matches!(g.shape, Shape::Line { .. }))
            .count()
            >= 3
    );
}

/// K5-6: KiCad 5 dimensions draw the lines they store.
#[test]
fn kicad5_dimensions_draw_their_stored_lines() {
    let b = board(
        r#"(kicad_pcb (version 20171130)
        (dimension 10 (width 0.15) (layer Dwgs.User)
          (gr_text "10 mm" (at 5 -2) (layer Dwgs.User) (effects (font (size 1 1) (thickness 0.15))))
          (feature1 (pts (xy 10 0) (xy 10 -1)))
          (feature2 (pts (xy 0 0) (xy 0 -1)))
          (crossbar (pts (xy 0 -1) (xy 10 -1)))
          (arrow1a (pts (xy 10 -1) (xy 9 -1.5)))
          (arrow1b (pts (xy 10 -1) (xy 9 -0.5)))
          (arrow2a (pts (xy 0 -1) (xy 1 -1.5)))
          (arrow2b (pts (xy 0 -1) (xy 1 -0.5)))))"#,
    );
    assert_eq!(b.graphics.len(), 7);
    assert!(b.graphics.iter().all(|g| g.stroke.width == mm(0.15)));
}

/// K5-7: a hostile ellipse arc angle does not hang the reader.
#[test]
fn ellipse_arc_with_a_huge_start_angle_reads() {
    let b = board(
        r#"(kicad_pcb (version 20261031)
        (gr_ellipse_arc (center 0 0) (major_radius 1) (minor_radius 1) (start_angle 1e20)
          (end_angle 0) (layer "F.SilkS") (stroke (width 0.1))))"#,
    );
    assert_eq!(b.graphics.len(), 1);
}

/// K5-8: chamfered round-rectangle pads keep their other corners' radius; the ratio is
/// clamped to 0.5; chamfer corners without a ratio use 0.2.
#[test]
fn chamfered_pads_keep_their_rounding() {
    let b = board(
        r#"(kicad_pcb (version 20241229)
        (footprint "A" (layer "F.Cu")
          (pad "1" smd roundrect (at 0 0) (size 2 2) (layers "F.Cu")
            (roundrect_rratio 0.25) (chamfer_ratio 0.2) (chamfer top_left))
          (pad "2" smd roundrect (at 5 0) (size 2 2) (layers "F.Cu") (roundrect_rratio 0.9))
          (pad "3" smd rect (at 10 0) (size 2 2) (layers "F.Cu") (chamfer bottom_right))))"#,
    );
    assert_eq!(
        b.pads[0].shape,
        PadShape::Chamfered {
            chamfer: mm(0.4),
            corners: [true, false, false, false],
            corner_radius: mm(0.5),
        }
    );
    assert_eq!(
        b.pads[1].shape,
        PadShape::RoundRect {
            corner_radius: mm(1.0)
        }
    );
    assert_eq!(
        b.pads[2].shape,
        PadShape::Chamfered {
            chamfer: mm(0.4),
            corners: [false, false, false, true],
            corner_radius: 0,
        }
    );
}

/// K5-10 / D5-9: footprint height and line endings.
#[test]
fn footprint_height_and_line_endings() {
    let b = board(
        r#"(kicad_pcb (version 20261031)
        (footprint "A" (layer "F.Cu") (height 3.5)
          (fp_line (start 0 0) (end 5 0) (layer "F.SilkS") (stroke (width 0.1))
            (start_shape circle) (end_shape arrow (length 1) (width 0.8))))
        (gr_circle (center 0 0) (end 1 0) (layer "F.SilkS") (stroke (width 0.1))
          (end_shape arrow)))"#,
    );
    assert_eq!(b.components[0].height, Some(mm(3.5)));
    let line = &b.graphics[0].stroke;
    assert_eq!(line.start_ending.unwrap().style, LineEndingStyle::Circle);
    let end = line.end_ending.unwrap();
    assert_eq!(
        (end.style, end.length, end.width),
        (LineEndingStyle::Arrow, mm(1.0), mm(0.8))
    );
    // Closed shapes have no endings.
    assert!(!b.graphics[1].stroke.has_endings());
}
