//! Round-5 review fixes of the schematic and symbol reader (S5-1 … S5-7, D5-1, D5-4, D5-7,
//! D5-9).

use ecad_model::geometry::{Fill, LineEndingStyle, Point, Shape, mm};
use ecad_model::schematic::{LabelKind, Sheet};

fn read_one(text: &str) -> Sheet {
    let design = kicad_tools::read_any("one.kicad_sch", text).expect("readable");
    design.schematic.expect("schematic").sheets.remove(0)
}

fn sheet_v(version: u32, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"ROOT\") (paper \"A4\")\n(lib_symbols {lib})\n{body})"
    )
}

fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() < 1000 && (a.y - b.y).abs() < 1000
}

/// S5-1: KiCad's ellipse angles are clockwise on its Y-down sheet, for sheet and symbol items;
/// elliptical arcs are drawn.
#[test]
fn ellipses_turn_like_kicad_and_elliptical_arcs_are_drawn() {
    let lib = r#"(symbol "L:E" (symbol "E_1_1"
        (ellipse (center 0 0) (major_radius 4) (minor_radius 1) (rotation_angle 30))
        (ellipse_arc (center 0 0) (major_radius 2) (minor_radius 1) (start_angle 0) (end_angle 90))))"#;
    let body = r#"(ellipse (center 100 100) (major_radius 4) (minor_radius 1) (rotation_angle 30))
      (ellipse_arc (center 100 100) (major_radius 2) (minor_radius 1) (start_angle 0) (end_angle 90))
      (symbol (lib_id "L:E") (at 50 50 0) (unit 1))
      (symbol (lib_id "L:E") (at 50 80 0) (mirror x) (unit 1))"#;
    let sheet = read_one(&sheet_v(20_261_130, lib, body));
    let rotation = |s: &Shape| match s {
        Shape::Ellipse { rotation, .. } => *rotation,
        other => panic!("{other:?}"),
    };
    assert!((rotation(&sheet.graphics[0].shape) - 330.0).abs() < 1e-9);
    let Shape::Polyline { points } = &sheet.graphics[1].shape else {
        panic!()
    };
    assert!(near(points[0], Point::from_mm(102.0, -100.0)));
    assert!(near(*points.last().unwrap(), Point::from_mm(100.0, -101.0)));
    let plain = &sheet.symbols[0].graphics;
    assert!((rotation(&plain[0].shape).rem_euclid(360.0) - 330.0).abs() < 1e-9);
    let Shape::Polyline { points } = &plain[1].shape else {
        panic!()
    };
    assert!(near(*points.last().unwrap(), Point::from_mm(50.0, -51.0)));
    let mirrored = &sheet.symbols[1].graphics;
    assert!((rotation(&mirrored[0].shape).rem_euclid(360.0) - 30.0).abs() < 1e-9);
}

/// S5-2 / D5-4 / D5-7: bold base width and line spacing on sheet text.
#[test]
fn bold_sheet_text_pen_and_line_spacing() {
    let body = r#"(text "Bold" (at 10 10 0)
        (effects (font (size 2 2) (thickness 0.3) (line_spacing 2) bold)))"#;
    let style = |version| read_one(&sheet_v(version, "", body)).texts[0].style.clone();
    assert_eq!(style(20_260_825).thickness, mm(0.3));
    let new = style(20_261_130);
    assert_eq!(new.thickness, mm(0.48));
    assert!((new.line_spacing - 2.0).abs() < 1e-12);
}

/// S5-3: KiCad 6 library arcs over 180° are drawn the short way round.
#[test]
fn kicad6_symbol_arcs_take_the_short_way() {
    let lib = |version: u32| {
        format!(
            r#"(kicad_symbol_lib (version {version}) (generator kicad_symbol_editor)
            (symbol "A" (symbol "A_1_1"
              (arc (start 1 0) (mid -0.7071 -0.7071) (end 0 1) (stroke (width 0)) (fill (type none))))))"#
        )
    };
    let sweep = |version| {
        let d = kicad_tools::read_symbol_library("a.kicad_sym", &lib(version)).unwrap();
        match d.symbols[0].graphics[0].shape {
            Shape::Arc { sweep, .. } => sweep,
            ref other => panic!("{other:?}"),
        }
    };
    assert!(
        (sweep(20_211_014).abs() - 90.0).abs() < 0.01,
        "{}",
        sweep(20_211_014)
    );
    assert!((sweep(20_231_120).abs() - 270.0).abs() < 0.01);
}

/// S5-4: `~` in a KiCad 6 root instance list keeps the symbol's value and footprint.
#[test]
fn legacy_instance_tildes_are_empty() {
    let lib = r#"(symbol "Device:R" (symbol "R_1_1"
        (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))))"#;
    let body = r#"(symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "s1")
        (property "Reference" "R" (at 102 49 0))
        (property "Value" "R" (at 102 51 0)))
      (symbol_instances (path "/s1" (reference "R1") (unit 1) (value "~") (footprint "~")))"#;
    let sheet = read_one(&sheet_v(20_211_123, lib, body));
    let sym = &sheet.symbols[0];
    assert_eq!(sym.value, "R");
    assert_eq!(sym.footprint, None);
    assert_eq!(sym.designator, "R1");
}

/// S5-5: a symbol text box without margins uses 0.8 times the text height.
#[test]
fn symbol_text_box_legacy_margin() {
    let lib = r#"(symbol "L:T" (symbol "T_1_1"
        (text_box "x" (at 0 0 0) (size 10 5) (effects (font (size 2 2))))))"#;
    let body = r#"(symbol (lib_id "L:T") (at 50 50 0) (unit 1))
      (text_box "y" (at 0 0 0) (size 10 5) (effects (font (size 2 2))))"#;
    let sheet = read_one(&sheet_v(20_230_121, lib, body));
    assert_eq!(sheet.symbols[0].text_boxes[0].margins.left, mm(1.6));
    // A sheet text box keeps half the border plus 3/4 of the height.
    assert_eq!(sheet.text_boxes[0].margins.left, mm(1.5 + 0.0762));
}

/// S5-6: every power-input pin of a power symbol names the value net.
#[test]
fn power_symbols_name_the_net_at_every_power_pin() {
    let lib = r#"(symbol "power:GND" (power) (symbol "GND_1_1"
        (pin power_in line (at 0 0 270) (length 0) hide (name "GND") (number "1"))
        (pin power_in line (at 2.54 0 270) (length 0) hide (name "GND") (number "2"))))"#;
    let body = r##"(symbol (lib_id "power:GND") (at 50 50 0) (unit 1)
        (property "Reference" "#PWR01" (at 0 0 0)) (property "Value" "GND" (at 0 0 0)))"##;
    let sheet = read_one(&sheet_v(20_250_114, lib, body));
    let power: Vec<_> = sheet
        .labels
        .iter()
        .filter(|l| l.kind == LabelKind::Power)
        .collect();
    assert_eq!(power.len(), 2);
    assert!(power.iter().all(|l| l.text.text == "GND"));
}

/// S5-7 / D5-9: line endings on sheet and symbol graphics; image rotation and opacity.
#[test]
fn line_endings_and_image_rotation_and_opacity() {
    let lib = r#"(symbol "L:A" (symbol "A_1_1"
        (polyline (pts (xy 0 0) (xy 5 0)) (start_shape square) (stroke (width 0.2)))))"#;
    let body = r#"(polyline (pts (xy 0 0) (xy 10 0)) (end_shape arrow (length 2) (width 1))
        (stroke (width 0.2)))
      (rectangle (start 0 0) (end 1 1) (end_shape arrow))
      (symbol (lib_id "L:A") (at 50 50 0) (unit 1))
      (image (at 20 20) (rotate 90) (opacity 0.5) (data "AAAA"))"#;
    let sheet = read_one(&sheet_v(20_261_130, lib, body));
    let end = sheet.graphics[0].stroke.end_ending.unwrap();
    assert_eq!(
        (end.style, end.length, end.width),
        (LineEndingStyle::Arrow, mm(2.0), mm(1.0))
    );
    assert!(sheet.graphics[0].stroke.start_ending.is_none());
    assert!(!sheet.graphics[1].stroke.has_endings());
    let sym = &sheet.symbols[0].graphics[0].stroke;
    assert_eq!(sym.start_ending.unwrap().style, LineEndingStyle::Square);
    let image = &sheet.images[0];
    assert!((image.rotation - 270.0).abs() < 1e-9, "{}", image.rotation);
    assert!((image.opacity - 0.5).abs() < 1e-12);
}

/// D5-1: directive labels carry their stem and flag as graphics.
#[test]
fn directive_labels_draw_their_flag() {
    let body = r#"(netclass_flag "" (length 2.54) (shape dot) (at 100 50 0)
        (property "Netclass" "Power" (at 100.7 47 0)))
      (netclass_flag "" (length 2.54) (shape diamond) (at 100 60 90))"#;
    let sheet = read_one(&sheet_v(20_261_130, "", body));
    let dot = &sheet.labels[0];
    assert_eq!(dot.kind, LabelKind::Directive);
    assert_eq!(dot.graphics.len(), 2);
    let Shape::Polyline { points } = &dot.graphics[0].shape else {
        panic!()
    };
    assert_eq!(points[0], Point::from_mm(100.0, -50.0));
    assert!(near(
        points[1],
        Point::from_mm(100.0, -50.0 + 2.54 - 0.3556)
    ));
    assert_eq!(
        dot.graphics[1].shape,
        Shape::Circle {
            center: Point::from_mm(100.0, -47.46),
            radius: mm(0.3556)
        }
    );
    assert_eq!(dot.graphics[1].fill, Fill::Outline);
    // Angle 90: the flag points left.
    let mut points = Vec::new();
    for graphic in &sheet.labels[1].graphics {
        let Shape::Polyline { points: part } = &graphic.shape else {
            panic!()
        };
        points.extend_from_slice(part);
    }
    assert!(points.iter().all(|p| p.x <= mm(100.0)));
    assert!(
        points
            .iter()
            .any(|p| near(*p, Point::from_mm(100.0 - 2.54 - 0.508, -60.0)))
    );
}
