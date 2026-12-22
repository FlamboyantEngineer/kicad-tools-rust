//! Corner cases of the board and footprint readers.

use ecad_model::Design;
use ecad_model::geometry::{PathSegment, Point, Shape, mm};
use ecad_model::layer::{Layer, Side};
use kicad_tools::{read_board, read_footprint, read_project_with};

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

/// KP8-2: a board text has no reference and no value to put in place of `%R` and `%V`.
#[test]
fn percent_signs_of_board_texts_stay_as_written() {
    for version in ["20171130", "20240108"] {
        let design = board(&format!(
            r#"(version {version}) {LAYERS} (gr_text "0-95%RH 10%VDD" (at 0 0) (layer "F.SilkS"))
            (footprint "A" (layer "F.Cu") (at 0 0)
              (fp_text reference "R1" (at 0 0) (layer "F.SilkS"))
              (fp_text user "%R" (at 0 0) (layer "F.SilkS")))"#
        ));
        let texts = design.board.unwrap().texts;
        let texts: Vec<_> = texts.iter().map(|t| t.text.text.as_str()).collect();
        assert_eq!(texts, ["0-95%RH 10%VDD", "R1", "R1"], "{version}");
    }
}

/// KP8-3: a KiCad 5 footprint reads the same from its file, which has no version, and from a board.
#[test]
fn a_footprint_file_without_a_version_is_read_like_kicad_5() {
    let body = r"(layer F.Cu) (tedit 5B301BBD)
        (fp_text user ~CS~ (at 0 0) (layer F.SilkS) (effects (font (size 1 1) (thickness 0.1) bold)))
        (pad 1 smd rect (at 0 0) (size 1 1) (layers F.Cu F.Mask F.Paste) (solder_mask_margin 0))";
    let placed = board(&format!("(version 20171130) {LAYERS} (module R {body})"));
    let placed = placed.board.unwrap();
    assert_eq!(placed.texts[0].text.text, "~{CS}");
    assert_eq!(placed.texts[0].text.style.thickness, mm(0.1));
    assert_eq!(placed.pads[0].mask_margin, None);
    for keyword in ["module", "footprint"] {
        let text = format!("({keyword} R {body})");
        let library = read_footprint("R.kicad_mod", &text).unwrap();
        assert_eq!(library.footprints[0].texts, placed.texts, "{keyword}");
        assert_eq!(library.footprints[0].pads, placed.pads, "{keyword}");
    }
    let text = format!("(footprint R (version 20241229) {body})");
    let new = read_footprint("R.kicad_mod", &text).unwrap();
    assert_eq!(new.footprints[0].texts[0].text.text, "~CS~");
    assert_eq!(new.footprints[0].pads[0].mask_margin, Some(0));
}

/// KP8-4: a board opened without its project has the project's text variables as `property` items.
#[test]
fn text_variables_stored_in_the_board_are_used() {
    let text = format!(
        r#"(kicad_pcb (version 20240108) {LAYERS} (property "HW_REV" "C3") (property "TITLE" "x")
        (title_block (title "T")) (gr_text "Rev ${{HW_REV}} ${{TITLE}} ${{NONE}}" (at 0 0) (layer "F.SilkS")))"#
    );
    let shown = |design: Design| design.board.unwrap().texts[0].text.text.clone();
    let alone = read_board("p.kicad_pcb", &text).unwrap();
    assert_eq!(shown(alone), "Rev C3 T ${NONE}");
    // The project is the source, the board has a copy.
    let project = read_project_with("p.kicad_pro", |name| match name {
        "p.kicad_pro" => Some(r#"{"text_variables": {"HW_REV": "D"}}"#.to_owned()),
        "p.kicad_pcb" => Some(text.clone()),
        _ => None,
    });
    assert_eq!(shown(project.unwrap()), "Rev D T ${NONE}");
}

/// KP8-5: a copper layer is known by its name; only renamed ones go by their place in the table.
#[test]
fn copper_layers_resolve_by_name_in_a_table_of_any_order() {
    let resolved = |table: &[&str], names: &[&str]| -> Vec<Layer> {
        let entries: Vec<_> = table
            .iter()
            .map(|n| format!("(0 \"{n}\" signal)"))
            .collect();
        let entries = entries.concat();
        let tracks: Vec<_> = names
            .iter()
            .map(|n| format!("(segment (start 0 0) (end 1 0) (width 0.2) (layer \"{n}\"))"))
            .collect();
        let tracks = tracks.concat();
        let design = board(&format!("(version 20241229) (layers {entries}) {tracks}"));
        assert_eq!(messages(&design), [""; 0], "{table:?}");
        let tracks = design.board.unwrap().tracks;
        tracks.iter().map(|t| t.layer).collect()
    };
    let (top, bottom) = (Layer::TOP_COPPER, Layer::BOTTOM_COPPER);
    let sorted = ["F.Cu", "B.Cu", "In1.Cu", "In2.Cu"];
    assert_eq!(
        resolved(&sorted, &sorted),
        [top, bottom, Layer::Copper(1), Layer::Copper(2)]
    );
    let renamed = ["Front", "GND", "In1.Cu", "Back"];
    assert_eq!(
        resolved(&renamed, &renamed),
        [top, Layer::Copper(2), Layer::Copper(1), bottom]
    );
    let bottom_first = ["B.Cu", "Inside", "Front"];
    assert_eq!(
        resolved(&bottom_first, &bottom_first),
        [bottom, Layer::Copper(1), top]
    );
    let design = board(
        r#"(version 20241229) (layers (2 "B.Cu" signal)) (footprint "a" (layer "B.Cu") (at 0 0))"#,
    );
    assert_eq!(design.board.unwrap().components[0].side, Side::Bottom);
}

/// KP8-12: what a layer name leaves out is reported.
#[test]
fn texts_pads_and_footprints_without_a_known_layer_are_reported() {
    let design = board(&format!(
        r#"(version 20241229) {LAYERS} (gr_text "x" (at 0 0))
        (footprint "a" (layer "X.Cu") (at 0 0)
          (pad "1" smd rect (at 0 0) (size 1 1) (layers "In5.Cu" "F.Foo"))
          (pad "2" thru_hole circle (at 3 0) (size 1 1) (drill 0.5) (layers "*In.Cu" "F.Cu")))"#
    ));
    assert!(
        design
            .diagnostics
            .iter()
            .all(|d| d.code == "kicad.pcb.unknown-layer")
    );
    assert_eq!(
        messages(&design),
        [
            "footprint on unknown layer `X.Cu` (placed on the top): 1 item(s)",
            "item on unknown layer ``: 1 item(s)",
            "unknown pad layer `F.Foo`: 1 item(s)",
            "unknown pad layer `In5.Cu`: 1 item(s)",
        ]
    );
    let design = board(&format!(
        r"(version 20171130) {LAYERS} (module a (layer B.Cu) (at 0 0)
          (pad 1 thru_hole circle (at 0 0) (size 1 1) (drill 0.5) (layers *.Cu *.Mask F.SilkS))
          (pad 2 smd rect (at 3 0) (size 1 1) (layers F&B.Cu B.Paste B.Mask)))"
    ));
    assert_eq!(messages(&design), [""; 0]);
}

/// KP8-11: the lines of a table that is turned, on the board or with its footprint.
#[test]
fn the_lines_of_a_turned_table_turn_with_it() {
    let shapes = |design: Design| -> Vec<Shape> {
        let graphics = design.board.unwrap().graphics;
        graphics.into_iter().map(|g| g.shape).collect()
    };
    // Three rows of two cells, turned by 90 degrees: the rows follow each other along X.
    let cells: Vec<_> = [0, 5, 10]
        .into_iter()
        .flat_map(|x| [0, -10].map(|y| (x, y)))
        .map(|(x, y)| {
            let (x1, y1) = (x + 5, y - 10);
            format!(
                r#"(table_cell "c" (pts (xy {x} {y}) (xy {x} {y1}) (xy {x1} {y1}) (xy {x1} {y})) (angle 90) (span 1 1))"#
            )
        })
        .collect();
    let cells = cells.concat();
    let table = |lines: [&str; 4]| {
        let [external, header, rows, cols] = lines;
        shapes(board(&format!(
            r#"(version 20241229) {LAYERS} (table (column_count 2) (layer "F.SilkS")
            (border (external {external}) (header {header})) (separators (rows {rows}) (cols {cols}))
            (cells {cells}))"#
        )))
    };
    let vertical = |x: f64, y: f64| Shape::Line {
        start: Point::from_mm(x, y),
        end: Point::from_mm(x, y + 10.0),
    };
    assert_eq!(
        table(["no", "yes", "no", "no"]),
        [vertical(5.0, 0.0), vertical(5.0, 10.0)]
    );
    let rows = table(["no", "yes", "yes", "no"]);
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[2..],
        [vertical(10.0, 0.0), vertical(10.0, 10.0)],
        "the last row"
    );
    let horizontal = |x: f64| Shape::Line {
        start: Point::from_mm(x + 5.0, 10.0),
        end: Point::from_mm(x, 10.0),
    };
    assert_eq!(
        table(["no", "no", "no", "yes"]),
        [0.0, 5.0, 10.0].map(horizontal)
    );
    let outer = table(["yes", "no", "no", "no"]);
    assert_eq!(outer.len(), 1);
    let bounds = outer[0].bbox();
    assert_eq!(bounds.min, Point::ZERO);
    assert_eq!(bounds.max, Point::from_mm(15.0, 20.0));

    // Two cells side by side in a footprint at 45 degrees.
    let design = board(&format!(
        r#"(version 20241229) {LAYERS} (footprint "a" (layer "F.Cu") (at 0 0 45)
        (table (column_count 2) (layer "F.SilkS") (cells
          (table_cell "a" (start 0 0) (end 10 5) (span 1 1))
          (table_cell "b" (start 10 0) (end 20 5) (span 1 1)))))"#
    ));
    let turned = |x: f64, y: f64| Point::from_mm(x, y).rotated(Point::ZERO, 45.0);
    let near = |a: Point, b: Point| (a.x - b.x).abs() <= 3 && (a.y - b.y).abs() <= 3;
    let [Shape::Line { start, end }, Shape::Polygon(border)] = &shapes(design)[..] else {
        panic!("one separator and the border")
    };
    assert!(near(*start, turned(10.0, -5.0)) && near(*end, turned(10.0, 0.0)));
    let corners: Vec<_> = border
        .outline
        .segments
        .iter()
        .map(PathSegment::end)
        .collect();
    for corner in [(0.0, 0.0), (20.0, 0.0), (20.0, -5.0), (0.0, -5.0)] {
        let corner = turned(corner.0, corner.1);
        assert!(corners.iter().any(|&c| near(c, corner)), "{corners:?}");
    }
}
