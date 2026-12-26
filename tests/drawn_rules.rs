//! What the reader draws for items whose file entry leaves the drawing to the program:
//! dimensions (KT-BOARD-8), directive labels (KT-SCH-2.4), overbars of old files (KT-MAP-4.5)
//! and color names (KT-BOARD-9). Drawings are compared as sets of strokes, so the tests pin what
//! is seen, not the order or the grouping of the lines.

use ecad_model::geometry::{Color, Fill, Point, Shape};
use ecad_model::schematic::SchGraphic;

type Xy = (f64, f64);

/// Millimetres in the file's frame, Y down.
fn file_xy(p: Point) -> Xy {
    (p.x as f64 / 1e6, -p.y as f64 / 1e6)
}

fn near(a: Xy, b: Xy) -> bool {
    (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5
}

fn same_stroke(a: &[Xy; 2], b: &[Xy; 2]) -> bool {
    (near(a[0], b[0]) && near(a[1], b[1])) || (near(a[0], b[1]) && near(a[1], b[0]))
}

/// The straight strokes of some shapes, each once, and the circles.
fn strokes<'a>(shapes: impl Iterator<Item = &'a Shape>) -> (Vec<[Xy; 2]>, Vec<(Xy, f64)>) {
    let (mut lines, mut circles) = (Vec::<[Xy; 2]>::new(), Vec::new());
    for shape in shapes {
        let points = match shape {
            Shape::Line { start, end } => vec![*start, *end],
            Shape::Polyline { points } => points.clone(),
            Shape::Circle { center, radius } => {
                circles.push((file_xy(*center), *radius as f64 / 1e6));
                continue;
            }
            other => panic!("unexpected {other:?}"),
        };
        for pair in points.windows(2) {
            let line = [file_xy(pair[0]), file_xy(pair[1])];
            if !lines.iter().any(|l| same_stroke(l, &line)) {
                lines.push(line);
            }
        }
    }
    (lines, circles)
}

fn assert_strokes(what: &str, got: &[[Xy; 2]], want: &[[Xy; 2]]) {
    for w in want {
        assert!(
            got.iter().any(|g| same_stroke(g, w)),
            "{what}: no stroke {w:?} in {got:#?}"
        );
    }
    assert_eq!(got.len(), want.len(), "{what}: {got:#?}");
}

/// Reads one dimension, `body` after its type and layer.
fn dimension(kind: &str, body: &str) -> (Vec<[Xy; 2]>, Vec<(Xy, f64)>) {
    let text = format!(
        r#"(kicad_pcb (version 20241229) (dimension (type {kind}) (layer "Dwgs.User") {body}))"#
    );
    let design = kicad_tools::read_board("d.kicad_pcb", &text).unwrap();
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let board = design.board.unwrap();
    strokes(board.graphics.iter().map(|g| &g.shape))
}

/// The barbs of an arrowhead of length 2 along an axis: 2 cos 27.5° and 2 sin 27.5°.
const ALONG: f64 = 1.774_021_6;
const ASIDE: f64 = 0.923_497_2;

/// An arrowhead of length 2 with its tip at `tip`, opening along the unit vector `to`.
fn head(tip: Xy, to: Xy) -> [[Xy; 2]; 2] {
    [1.0, -1.0].map(|side| {
        let end = (
            tip.0 + ALONG * to.0 - side * ASIDE * to.1,
            tip.1 + ALONG * to.1 + side * ASIDE * to.0,
        );
        [tip, end]
    })
}

const LEFT: Xy = (-1.0, 0.0);
const RIGHT: Xy = (1.0, 0.0);
const DOWN: Xy = (0.0, 1.0);

/// KT-BOARD-8.2, 8.3, 8.5, 8.6.
#[test]
fn aligned_dimensions_have_a_bar_at_right_angles_two_extensions_and_two_arrows() {
    let style = |more: &str| {
        format!("(style (arrow_length 2) (extension_offset 0.3) (extension_height 0.7) {more})")
    };
    // To the right, a positive height is down.
    let below = dimension(
        "aligned",
        &format!("(pts (xy 1 1) (xy 13 1)) (height 4) {}", style("")),
    );
    let mut want = vec![
        [(1.0, 1.3), (1.0, 5.7)],
        [(13.0, 1.3), (13.0, 5.7)],
        [(1.0, 5.0), (13.0, 5.0)],
    ];
    want.extend(head((1.0, 5.0), RIGHT));
    want.extend(head((13.0, 5.0), LEFT));
    assert_strokes("below", &below.0, &want);

    let above = dimension(
        "aligned",
        &format!(
            "(pts (xy 1 1) (xy 13 1)) (height -4) {}",
            style("(arrow_direction inward)")
        ),
    );
    let mut want = vec![
        [(1.0, 0.7), (1.0, -3.7)],
        [(13.0, 0.7), (13.0, -3.7)],
        [(1.0, -3.0), (13.0, -3.0)],
        // Inward arrows open outside and have a tail of twice their length.
        [(1.0, -3.0), (-3.0, -3.0)],
        [(13.0, -3.0), (17.0, -3.0)],
    ];
    want.extend(head((1.0, -3.0), LEFT));
    want.extend(head((13.0, -3.0), RIGHT));
    assert_strokes("above", &above.0, &want);

    // A slanted line of slope 3:4, its normal is (-0.6, 0.8).
    let (lines, _) = dimension(
        "aligned",
        &format!("(pts (xy 0 0) (xy 16 12)) (height 5) {}", style("")),
    );
    for want in [
        [(-3.0, 4.0), (13.0, 16.0)],
        [(-0.18, 0.24), (-3.42, 4.56)],
        [(15.82, 12.24), (12.58, 16.56)],
    ] {
        assert!(
            lines.iter().any(|l| same_stroke(l, &want)),
            "{want:?} in {lines:?}"
        );
    }
}

/// KT-BOARD-8.4 to 8.6, and the default lengths.
#[test]
fn orthogonal_dimensions_measure_along_one_axis() {
    let style = "(style (arrow_length 2) (extension_offset 0.5) (extension_height 1))";
    let along_x = dimension(
        "orthogonal",
        &format!("(pts (xy 2 0) (xy 12 6)) (height -3) (orientation 0) {style}"),
    );
    let mut want = vec![
        [(2.0, -0.5), (2.0, -4.0)],
        [(12.0, 5.5), (12.0, -4.0)],
        [(2.0, -3.0), (12.0, -3.0)],
    ];
    want.extend(head((2.0, -3.0), RIGHT));
    want.extend(head((12.0, -3.0), LEFT));
    assert_strokes("along X", &along_x.0, &want);

    // Along Y; the bar lies between the two points, so the extensions go towards each other.
    let along_y = dimension(
        "orthogonal",
        &format!("(pts (xy 2 0) (xy 12 9)) (height 4) (orientation 1) {style}"),
    );
    let mut want = vec![
        [(2.5, 0.0), (7.0, 0.0)],
        [(11.5, 9.0), (5.0, 9.0)],
        [(6.0, 0.0), (6.0, 9.0)],
    ];
    want.extend(head((6.0, 0.0), DOWN));
    want.extend(head((6.0, 9.0), (0.0, -1.0)));
    assert_strokes("along Y", &along_y.0, &want);

    // Without a style: arrows of 1.27 mm, no offset, 1.27 sin 27.5° past the bar.
    let (lines, _) = dimension("orthogonal", "(pts (xy 0 0) (xy 9 0)) (height 3)");
    let past = 1.27 * 27.5_f64.to_radians().sin();
    assert!(
        lines
            .iter()
            .any(|l| same_stroke(l, &[(0.0, 0.0), (0.0, 3.0 + past)]))
    );
    assert_eq!(lines.len(), 7);
}

/// Text of three characters, 1 mm wide and 2 mm high with a pen of 0.2 mm.
fn text(at: &str) -> String {
    format!(
        r#"(gr_text "3.5" (at {at}) (layer "Dwgs.User") (effects (font (size 2 1) (thickness 0.2))))"#
    )
}
/// Half the box of [`text`] along it: the advances of "3.5" (20, 10 and 20 of 21 units), 0.8
/// widths and three pens.
const HALF_LENGTH: f64 = (50.0 / 21.0 + 0.8 + 3.0 * 0.2) / 2.0;
/// Half its height, without the pens that each kind adds.
const HALF_HEIGHT: f64 = (2.0 + 0.2) * 1.17 / 2.0;

/// KT-BOARD-8.10 for bars: the pens across the text differ between the kinds.
#[test]
fn a_bar_is_open_where_the_text_stands() {
    let gap = |kind: &str, at: &str, points: &str, height: f64| {
        let (lines, _) = dimension(
            kind,
            &format!(
                "(pts {points}) (height {height}) {} (style (arrow_length 2))",
                text(at)
            ),
        );
        lines
    };
    let flat = "(xy 0 0) (xy 20 0)";
    let lines = gap("aligned", "9 5 0", flat, 5.0);
    for want in [
        [(0.0, 5.0), (9.0 - HALF_LENGTH, 5.0)],
        [(9.0 + HALF_LENGTH, 5.0), (20.0, 5.0)],
    ] {
        assert!(
            lines.iter().any(|l| same_stroke(l, &want)),
            "{want:?} in {lines:?}"
        );
    }
    // Text at a right angle to the bar: the height of the box is what is left out.
    for (kind, pens) in [("aligned", -1.0), ("orthogonal", 1.0)] {
        let half = HALF_HEIGHT + pens * 0.2;
        let lines = gap(kind, "9 5 90", flat, 5.0);
        assert!(
            lines
                .iter()
                .any(|l| same_stroke(l, &[(0.0, 5.0), (9.0 - half, 5.0)])),
            "{kind}: {lines:?}"
        );
        assert_eq!(lines.len(), 8, "{kind}: {lines:?}");
    }
    // Text beside the bar leaves it whole.
    let lines = gap("aligned", "9 3 0", flat, 5.0);
    assert!(
        lines
            .iter()
            .any(|l| same_stroke(l, &[(0.0, 5.0), (20.0, 5.0)]))
    );
    assert_eq!(lines.len(), 7);
}

/// KT-BOARD-8.7.
#[test]
fn leaders_run_to_the_box_or_the_circle_around_their_text() {
    let leader = |points: &str, more: &str, style: &str| {
        dimension(
            "leader",
            &format!(
                "(pts {points}) {more} (style (arrow_length 2) (extension_offset 0.5) {style})"
            ),
        )
    };
    let points = "(xy 0 0) (xy 8 0)";
    let shaft = [(0.5, 0.0), (8.0, 0.0)];
    let with_head = |more: &[[Xy; 2]]| {
        let mut all = more.to_vec();
        all.extend(head((0.0, 0.0), RIGHT));
        all
    };
    // No text, or an empty one.
    for empty in ["", r#"(gr_text "" (at 8 9) (layer "Dwgs.User"))"#] {
        let (lines, circles) = leader(points, empty, "(text_frame 1)");
        assert_strokes("no text", &lines, &with_head(&[shaft]));
        assert!(circles.is_empty(), "{circles:?}");
    }
    // The text stands below the second point; the line turns down and ends at its box.
    let half_height = HALF_HEIGHT + 2.0 * 0.2;
    let (top, bottom) = (9.0 - half_height, 9.0 + half_height);
    let (west, east) = (8.0 - HALF_LENGTH, 8.0 + HALF_LENGTH);
    let to_box = [(8.0, 0.0), (8.0, top)];
    let (lines, _) = leader(points, &text("8 9 0"), "(text_frame 0)");
    assert_strokes("no frame", &lines, &with_head(&[shaft, to_box]));
    let framed = with_head(&[
        shaft,
        to_box,
        [(west, top), (east, top)],
        [(east, top), (east, bottom)],
        [(east, bottom), (west, bottom)],
        [(west, bottom), (west, top)],
    ]);
    for frame in [1, 3] {
        let (lines, circles) = leader(points, &text("8 9 0"), &format!("(text_frame {frame})"));
        assert_strokes("rectangle", &lines, &framed);
        assert!(circles.is_empty(), "{circles:?}");
    }
    let (lines, circles) = leader(points, &text("8 9 0"), "(text_frame 2)");
    let to_circle = [(8.0, 0.0), (8.0, 9.0 - HALF_LENGTH)];
    assert_strokes("circle", &lines, &with_head(&[shaft, to_circle]));
    assert_eq!(circles.len(), 1);
    assert!(near(circles[0].0, (8.0, 9.0)) && (circles[0].1 - HALF_LENGTH).abs() < 1e-5);
    // The second point lies in the box: the line ends where it enters.
    let (lines, _) = leader(points, &text("8 0 0"), "");
    assert_strokes(
        "inside",
        &lines,
        &with_head(&[[(0.5, 0.0), (8.0 - HALF_LENGTH, 0.0)]]),
    );
}

/// KT-BOARD-8.8.
#[test]
fn a_centre_mark_is_a_cross_turned_to_its_second_point() {
    let (lines, circles) = dimension("center", "(pts (xy 4 4) (xy 7 5))");
    assert_strokes(
        "cross",
        &lines,
        &[[(1.0, 3.0), (7.0, 5.0)], [(3.0, 7.0), (5.0, 1.0)]],
    );
    assert!(circles.is_empty(), "{circles:?}");
}

/// KT-BOARD-8.9, 8.10.
#[test]
fn a_radial_dimension_marks_the_centre_and_leads_from_the_curve_to_the_text() {
    let cross = [[(-1.0, 1.0), (3.0, 1.0)], [(1.0, -1.0), (1.0, 3.0)]];
    let radial = |more: &str| dimension("radial", &format!("(pts (xy 1 1) (xy 6 1)) {more}")).0;
    let with_head = |more: &[[Xy; 2]]| {
        let mut all = cross.to_vec();
        all.extend_from_slice(more);
        all.extend(head((6.0, 1.0), RIGHT));
        all
    };
    let style = "(style (arrow_length 2))";
    assert_strokes(
        "default leader",
        &radial(style),
        &with_head(&[[(6.0, 1.0), (12.0, 1.0)]]),
    );
    assert_strokes(
        "text below the knee",
        &radial(&format!("(leader_length 4) {} {style}", text("10 8 0"))),
        &with_head(&[
            [(6.0, 1.0), (10.0, 1.0)],
            [(10.0, 1.0), (10.0, 8.0 - HALF_HEIGHT - 0.2)],
        ]),
    );
    // The text covers the knee: the second line has nothing left.
    assert_strokes(
        "text on the knee",
        &radial(&format!("(leader_length 4) {} {style}", text("10.5 1 0"))),
        &with_head(&[[(6.0, 1.0), (10.5 - HALF_LENGTH, 1.0)]]),
    );
}

/// Reads one directive label at (30, 20) in the file.
fn directive(rest: &str) -> Vec<SchGraphic> {
    let text = format!(
        r#"(kicad_sch (version 20250114) (generator "eeschema") (uuid "R") (paper "A4")
        (lib_symbols) (directive_label "" {rest}))"#
    );
    let design = kicad_tools::read_any("d.kicad_sch", &text).unwrap();
    let mut sheet = design.schematic.unwrap().sheets.remove(0);
    sheet.labels.remove(0).graphics
}

/// KT-SCH-2.4: figure, sizes and directions.
#[test]
fn a_directive_label_is_a_stem_and_a_flag() {
    // Up from (30, 20) by 5 mm: the flag's centre is at (30, 15).
    let diamond = directive("(length 5) (shape diamond) (at 30 20 0)");
    let tips = [
        (30.0, 15.508),
        (31.016, 15.0),
        (30.0, 14.492),
        (28.984, 15.0),
    ];
    let around = |c: [Xy; 4]| [0, 1, 2, 3].map(|i| [c[i], c[(i + 1) % 4]]);
    let mut want = around(tips).to_vec();
    want.push([(30.0, 20.0), (30.0, 15.508)]);
    assert_strokes(
        "diamond",
        &strokes(diamond.iter().map(|g| &g.shape)).0,
        &want,
    );
    assert!(diamond.iter().all(|g| g.fill == Fill::None));

    // Right, with the default length; the stem ends in the middle of the near side.
    let rectangle = directive("(shape rectangle) (at 30 20 270) (effects (justify right))");
    let (near_x, far_x) = (32.54 - 0.4064, 32.54 + 0.4064);
    let (lines, _) = strokes(rectangle.iter().map(|g| &g.shape));
    let covered = |a: Xy, b: Xy| {
        // The near side can be one stroke or two that meet at the stem.
        let mid = (f64::midpoint(a.0, b.0), f64::midpoint(a.1, b.1));
        let has = |l: [Xy; 2]| lines.iter().any(|g| same_stroke(g, &l));
        assert!(
            has([a, b]) || (has([a, mid]) && has([mid, b])),
            "{a:?} {b:?} in {lines:?}"
        );
    };
    covered((near_x, 20.8128), (near_x, 19.1872));
    covered((far_x, 20.8128), (far_x, 19.1872));
    covered((near_x, 20.8128), (far_x, 20.8128));
    covered((near_x, 19.1872), (far_x, 19.1872));
    covered((30.0, 20.0), (near_x, 20.0));

    for (shape, radius, fill) in [
        ("(shape dot)", 0.3556, Fill::Outline),
        ("(shape round)", 0.508, Fill::None),
        ("", 0.508, Fill::None),
    ] {
        for (place, to) in [
            ("(at 30 20 180) (effects (justify right))", DOWN),
            ("(at 30 20 90) (effects (justify left))", LEFT),
            ("(at 30 20 90)", LEFT),
        ] {
            let graphics = directive(&format!("(length 3) {shape} {place}"));
            let (lines, circles) = strokes(graphics.iter().map(|g| &g.shape));
            let stem = 3.0 - radius;
            let end = (30.0 + stem * to.0, 20.0 + stem * to.1);
            assert_strokes(shape, &lines, &[[(30.0, 20.0), end]]);
            assert_eq!(circles.len(), 1);
            assert!(near(circles[0].0, (30.0 + 3.0 * to.0, 20.0 + 3.0 * to.1)));
            assert!((circles[0].1 - radius).abs() < 1e-5);
            let round = graphics
                .iter()
                .find(|g| matches!(g.shape, Shape::Circle { .. }));
            assert_eq!(round.unwrap().fill, fill);
        }
    }
    let unknown = directive("(shape star) (at 30 20 0)");
    assert!(unknown.is_empty(), "{unknown:?}");
}

/// KT-MAP-4.5.
#[test]
fn overbars_of_old_files_become_braces() {
    for (old, new) in [
        ("plain", "plain"),
        ("~", "~"),
        ("~WR", "~{WR}"),
        ("~WR~/RD", "~{WR}/RD"),
        ("A~B~C~D", "A~{B}C~{D}"),
        // A space or a closing bracket ends the overbar and stays outside it.
        ("(~EN)x", "(~{EN})x"),
        ("~EN low~x", "~{EN} low~{x}"),
        ("~a}b", "~{a}}b"),
        // Doubled tildes are text, also under an overbar; the third of three switches.
        ("5~~7", "5~7"),
        ("~x~~y~z", "~{x~y}z"),
        ("~~~x", "~~{x}"),
        ("~~~~", "~~"),
        ("~ x", "~{} x"),
        ("x~", "x~{}"),
        // Text in the new notation is left alone, whatever else it has.
        ("~{OE} ~WR~", "~{OE} ~WR~"),
        ("~A~ ~~{B}", "~A~ ~~{B}"),
    ] {
        let text = format!(
            r#"(kicad_pcb (version 20210605) (gr_text "{old}" (at 0 0) (layer "F.SilkS")))"#
        );
        let board = kicad_tools::read_board("t.kicad_pcb", &text)
            .unwrap()
            .board
            .unwrap();
        assert_eq!(board.texts[0].text.text, new, "{old}");
    }
}

fn mask_color(name: &str) -> Option<Color> {
    let text = format!(
        r#"(kicad_pcb (version 20241229) (setup (stackup (layer "F.Mask" (color "{name}")))))"#
    );
    let design = kicad_tools::read_board("t.kicad_pcb", &text).unwrap();
    design.board.unwrap().mask_color
}

/// KT-BOARD-9.1: the names in the specification's table give the colors beside them.
#[test]
fn color_names_give_the_colors_of_the_specification() {
    let specification = include_str!("../specs/BOARD.md");
    let table = specification.split("## KT-BOARD-9").nth(1).unwrap();
    let mut names = 0;
    for row in table.lines().filter(|l| l.trim_start().starts_with('|')) {
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        let rgb: Vec<u8> = cells[2]
            .split(", ")
            .filter_map(|v| v.parse().ok())
            .collect();
        let [r, g, b] = rgb[..] else { continue };
        names += 1;
        let color = Some(Color::rgb(r, g, b));
        assert_eq!(mask_color(cells[1]), color, "{}", cells[1]);
        assert_eq!(mask_color(&cells[1].to_uppercase()), color, "{}", cells[1]);
    }
    assert_eq!(names, 15);
    assert_eq!(mask_color("Mauve"), None);
}
