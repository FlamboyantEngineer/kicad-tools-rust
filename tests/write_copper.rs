//! Copper of a footprint that belongs to a net, such as a printed coil, and the board edges in one.

use ecad_model::board::{Board, Component, Graphic, Pad, PadKind, PadShape, Track, Via};
use ecad_model::geometry::{Contour, Coord, Point, Polygon, Shape, Size, Stroke, mm, signed_area};
use ecad_model::layer::{Layer, LayerSpan};
use kicad_tools::library::update_footprint;
use kicad_tools::read_footprint;
use kicad_tools::write::{FootprintOptions, Written, footprint};

const INNER: Layer = Layer::Copper(1);

fn at(x: f64, y: f64) -> Point {
    Point::from_mm(x, y)
}

fn part() -> Board {
    Board {
        components: vec![Component {
            footprint: "COIL".into(),
            net_ties: vec![
                vec!["L+".into(), "L-".into()],
                vec!["3,4".into(), "5".into()],
            ],
            ..Component::default()
        }],
        ..Board::new(4)
    }
}

fn pad(number: &str, net: usize, position: Point) -> Pad {
    Pad {
        component: Some(0),
        number: number.into(),
        kind: PadKind::Smd,
        position,
        size: Size::new(mm(0.2), mm(0.2)),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        net: Some(net),
        ..Pad::default()
    }
}

fn track(layer: Layer, net: usize, start: Point, end: Point) -> Track {
    Track {
        net: Some(net),
        component: Some(0),
        ..Track::new(layer, mm(0.2), Shape::Line { start, end })
    }
}

fn write(board: &Board) -> Written {
    footprint(board, &FootprintOptions::default()).unwrap()
}

fn read(text: &str) -> Board {
    let read = read_footprint("coil.kicad_mod", text).unwrap();
    assert_eq!(read.diagnostics, []);
    read.footprints.into_iter().next().unwrap()
}

/// The area of the copper of a pad in mm², without what its parts share.
fn area(pad: &Pad) -> f64 {
    let PadShape::Custom { polygons } = &pad.shape else {
        panic!("a free-form pad: {pad:?}");
    };
    let area = |c: &Contour| signed_area(&c.flatten(100.0)).abs() / 1e12;
    polygons
        .iter()
        .map(|p| area(&p.outline) - p.holes.iter().map(area).sum::<f64>())
        .sum()
}

fn covers(pad: &Pad, p: Point) -> bool {
    let copper = pad.copper_on(Layer::TOP_COPPER).unwrap();
    let inside = |c: &Contour| {
        let ring = c.flatten(100.0);
        let edges = ring.iter().zip(ring.iter().cycle().skip(1));
        let crossed = edges.filter(|(a, b)| {
            let x = |a: Point, b: Point| {
                a.x as f64 + (p.y - a.y) as f64 / (b.y - a.y) as f64 * (b.x - a.x) as f64
            };
            (a.y > p.y) != (b.y > p.y) && x(**a, **b) > p.x as f64
        });
        crossed.count() % 2 == 1
    };
    let polygons = pad.placed_polygons(&copper, 0);
    polygons
        .iter()
        .any(|poly| inside(&poly.outline) && !poly.holes.iter().any(inside))
}

/// KT-WFOOT-3.3
#[test]
fn connected_tracks_with_a_net_become_one_pad_of_that_net() {
    let mut board = part();
    board.pads = vec![pad("L+", 7, at(0.0, 0.0)), pad("L-", 8, at(9.0, 0.0))];
    let arc = Shape::Arc {
        center: at(5.0, 1.0),
        radius: mm(1.0),
        start_angle: 270.0,
        sweep: 90.0,
    };
    board.tracks = vec![
        track(Layer::TOP_COPPER, 7, at(0.0, 0.0), at(5.0, 0.0)),
        // Apart from the first and joined to it by the arc alone.
        track(Layer::TOP_COPPER, 7, at(6.0, 1.0), at(6.0, 3.0)),
        Track {
            shape: arc,
            ..track(Layer::TOP_COPPER, 7, at(0.0, 0.0), at(0.0, 0.0))
        },
        track(Layer::TOP_COPPER, 7, at(0.0, 5.0), at(5.0, 5.0)),
        track(INNER, 7, at(0.0, 0.0), at(5.0, 0.0)),
    ];
    let written = write(&board);
    assert_eq!(written.diagnostics, []);
    let back = read(&written.text);
    let made = &back.pads[2..];
    let numbers: Vec<_> = made
        .iter()
        .map(|p| (p.number.as_str(), p.copper.unwrap().from))
        .collect();
    let top = Layer::TOP_COPPER;
    assert_eq!(numbers, [("L+", top), ("L+", top), ("L+", INNER)]);
    assert_eq!(back.graphics, []);
    for on in [at(2.5, 0.05), at(5.7071, 0.2929), at(6.05, 2.0)] {
        assert!(covers(&made[0], on), "{on:?}");
    }
    assert!(!covers(&made[0], at(2.5, 5.0)));
    assert!(covers(&made[1], at(2.5, 5.0)));
    // The arc is an arc in the file and not a chain of lines.
    assert_eq!(written.text.matches("gr_arc").count(), 1);
}

/// KT-WFOOT-3.3
#[test]
fn copper_whose_net_has_no_pad_stays_a_drawing_and_is_reported() {
    let mut board = part();
    board.tracks = vec![track(Layer::TOP_COPPER, 7, at(0.0, 0.0), at(5.0, 0.0))];
    let written = write(&board);
    let said: Vec<_> = written
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        said,
        ["The file does not hold the net of 1 tracks and drawings on copper."]
    );
    let back = read(&written.text);
    assert_eq!((back.pads.len(), back.graphics.len()), (0, 1));
    board.tracks[0].net = None;
    assert_eq!(write(&board).diagnostics, []);
}

/// KT-WFOOT-3.3, KT-WFOOT-4.8
#[test]
fn areas_curves_and_vias_of_a_net_are_on_its_pad() {
    let mut board = part();
    board.pads = vec![pad("L+", 0, at(20.0, 20.0))];
    let copper = |shape, width, filled| Graphic {
        net: Some(0),
        filled,
        ..Graphic::new(
            Layer::TOP_COPPER,
            shape,
            Stroke {
                width,
                ..Stroke::default()
            },
        )
    };
    let frame = Polygon {
        outline: Contour::rect(at(0.0, 0.0), at(4.0, 4.0)),
        holes: vec![Contour::rect(at(1.0, 1.0), at(3.0, 3.0))],
    };
    let curve = [at(4.0, 2.0), at(6.0, 2.0), at(8.0, 4.0), at(8.0, 6.0)];
    board.graphics = vec![
        copper(Shape::Polygon(frame), 0, true),
        copper(Shape::Bezier { points: curve }, mm(0.2), false),
    ];
    board.vias = vec![Via {
        net: Some(0),
        component: Some(0),
        ..Via::new(at(8.0, 6.0), mm(0.6), mm(0.3))
    }];
    let written = write(&board);
    assert_eq!(written.diagnostics, []);
    assert_eq!(written.text.matches("gr_curve").count(), 1);
    let back = read(&written.text);
    let numbers: Vec<_> = back.pads.iter().map(|p| p.number.as_str()).collect();
    assert_eq!(numbers, ["L+"; 3]);
    assert!(covers(&back.pads[1], at(0.5, 2.0)) && !covers(&back.pads[1], at(2.0, 2.0)));
    assert_eq!(back.pads[2].kind, PadKind::ThroughHole);
}

/// KT-WFOOT-4.3
#[test]
fn a_free_form_pad_can_have_holes_and_need_not_cover_its_origin() {
    let holes = vec![
        Contour::rect(at(-4.0, -1.0), at(-2.0, 1.0)),
        Contour::rect(at(-1.0, -1.0), at(1.0, 1.0)),
        Contour::circle(at(3.0, 0.0), mm(1.0)),
    ];
    let mut board = part();
    let mut plate = pad("1", 0, at(10.0, 5.0));
    plate.net = None;
    plate.rotation = 90.0;
    plate.shape = PadShape::Custom {
        polygons: vec![Polygon {
            outline: Contour::rect(at(-5.0, -2.0), at(5.0, 2.0)),
            holes,
        }],
    };
    board.pads = vec![plate.clone()];
    let written = write(&board);
    assert_eq!(written.diagnostics, []);
    let back = read(&written.text).pads.remove(0);
    for x in [-4.5, -3.0, -1.5, 0.0, 1.5, 3.0, 4.5] {
        for y in [-1.5, 0.0, 1.5] {
            let p = at(x, y).rotated(Point::ZERO, 90.0) + plate.position;
            assert_eq!(covers(&back, p), covers(&plate, p), "{x} {y}");
        }
    }
    // The anchor lies in the copper and adds its own area. The circle has steps of 10 degrees.
    let anchor = std::f64::consts::PI * (back.size.width as f64 / 2e6).powi(2);
    assert!(
        (area(&back) - anchor - area(&plate)).abs() < 0.02,
        "{} {}",
        area(&back),
        area(&plate)
    );
}

/// KT-WFOOT-3.4
#[test]
fn cut_outs_of_the_board_are_drawn_on_its_edge() {
    let mut board = part();
    let slot = Contour::rounded_rect(at(3.0, -1.0), at(9.0, 1.0), mm(0.5));
    board.cutouts = vec![Contour::circle(at(-3.0, 0.0), mm(2.0)), slot];
    let written = write(&board);
    assert_eq!(written.diagnostics, []);
    let back = read(&written.text);
    let near = |a: Coord, b: Coord| (a - b).abs() < 100;
    // Without a board around them the reader takes them for boards.
    let boxes: Vec<_> = back.outlines.iter().map(Contour::bbox).collect();
    assert_eq!(boxes.len(), 2, "{:?}", back.outlines);
    for cut in &board.cutouts {
        let cut = cut.bbox();
        let same = |b: &ecad_model::geometry::BBox| {
            near(b.min.x, cut.min.x) && near(b.max.x, cut.max.x) && near(b.max.y, cut.max.y)
        };
        assert!(boxes.iter().any(same), "{cut:?} in {boxes:?}");
    }
    // What was read has the drawings and what they enclose, and is not written twice.
    let edges = |text: &str| text.matches("Edge.Cuts").count();
    assert_eq!(edges(&write(&back).text), edges(&written.text));
}

/// KT-WFOOT-2.5, KT-FOOTPRINT-2.9
#[test]
fn net_ties_are_written_read_and_kept_by_a_change() {
    let text = write(&part()).text;
    assert!(
        text.contains(r#"(net_tie_pad_groups "L+,L-" "3\\,4,5")"#),
        "{text}"
    );
    let old = read(&text);
    assert_eq!(old.components[0].net_ties, part().components[0].net_ties);
    let mut new = old.clone();
    new.components[0]
        .properties
        .insert("Maker".into(), "ACME".into());
    let changed = update_footprint(&text, &new).unwrap();
    assert_eq!(
        read(&changed.text).components[0].net_ties,
        old.components[0].net_ties
    );
}
