//! Footprints read from files, written and read again stay the same.

use ecad_model::board::{
    Board, Component, Drill, Graphic, Model3d, ModelSource, Pad, PadCopper, PadKind, PadShape,
};
use ecad_model::geometry::{Contour, Coord, Point, Polygon, Shape, Size, mm};
use ecad_model::layer::{Layer, LayerSpan, Side};
use kicad_tools::common::LayerMap;
use kicad_tools::read_footprint;
use kicad_tools::write::{FootprintOptions, WriteError, footprint_with_report, layer_name};

fn read(text: &str) -> Board {
    read_footprint("t.kicad_mod", text)
        .unwrap_or_else(|e| panic!("{e}: {text}"))
        .footprints
        .remove(0)
}

fn write(board: &Board) -> (String, Vec<String>) {
    let w = footprint_with_report(board, &FootprintOptions::default()).unwrap();
    (w.text, w.left_out)
}

#[test]
fn footprints_stay_the_same() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/footprints");
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let mut before = read(&std::fs::read_to_string(&path).unwrap());
        let (text, left_out) = write(&before);
        assert!(left_out.is_empty(), "{left_out:?}");
        let mut after = read(&text);
        assert_eq!(before.pads.len(), after.pads.len());
        for (a, b) in before.pads.iter().zip(&after.pads) {
            assert_eq!(a, b, "{}", path.display());
        }
        assert_eq!(before.graphics, after.graphics, "{}", path.display());
        // Fields are written before other texts.
        for board in [&mut before, &mut after] {
            board
                .texts
                .sort_by_key(|t| (t.text.text.clone(), t.text.position.y));
        }
        assert_eq!(before.texts, after.texts, "{}", path.display());
        assert_eq!(before.components, after.components, "{}", path.display());
        count += 1;
    }
    assert_eq!(count, 2);
}

fn board() -> Board {
    let mut b = Board {
        copper_layer_count: 2,
        ..Board::default()
    };
    b.components.push(Component {
        designator: "REF**".into(),
        value: "TEST".into(),
        footprint: "TEST".into(),
        ..Component::default()
    });
    b
}

fn smd(shape: PadShape, width: f64, height: f64) -> Board {
    let mut b = board();
    b.pads.push(Pad {
        component: Some(0),
        number: "7".into(),
        shape,
        size: Size::new(mm(width), mm(height)),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        ..Pad::default()
    });
    b
}

fn polygon(points: &[(f64, f64)]) -> Polygon {
    let points: Vec<Point> = points.iter().map(|&(x, y)| Point::from_mm(x, y)).collect();
    Polygon::simple(Contour::from_points(&points))
}

/// Whether the copper of pad 0 covers a point of its own frame.
fn covers(b: &Board, x: f64, y: f64) -> bool {
    let p = &b.pads[0];
    let land = PadCopper {
        shape: p.shape.clone(),
        size: p.size,
        offset: Point::ZERO,
    };
    land.polygons().iter().any(|poly| {
        let pts = poly.outline.flatten(100.0);
        let (px, py) = (x * 1e6, y * 1e6);
        let mut inside = false;
        for (i, a) in pts.iter().enumerate() {
            let b = pts[(i + 1) % pts.len()];
            let (ax, ay, bx, by) = (a.x as f64, a.y as f64, b.x as f64, b.y as f64);
            if (ay > py) != (by > py) && px < (bx - ax) * (py - ay) / (by - ay) + ax {
                inside = !inside;
            }
        }
        inside
    })
}

#[test]
fn an_l_shaped_pad_gets_no_copper_in_its_corner() {
    // The copper is 1.2 mm wide on the left and 0.8 mm high at the bottom of a 2 mm square.
    let l = polygon(&[
        (-1.0, -1.0),
        (1.0, -1.0),
        (1.0, -0.2),
        (0.2, -0.2),
        (0.2, 1.0),
        (-1.0, 1.0),
    ]);
    let shape = PadShape::Custom {
        polygons: vec![l.clone()],
    };
    let once = read(&write(&smd(shape, 2.0, 2.0)).0);
    for (x, y, copper) in [
        (0.9, 0.9, false),
        (0.3, 0.0, false),
        (0.9, -0.9, true),
        (-0.9, 0.9, true),
        (0.0, 0.0, true),
    ] {
        assert_eq!(covers(&once, x, y), copper, "{x} {y}");
    }
    let PadShape::Custom { polygons } = &once.pads[0].shape else {
        panic!("{:?}", once.pads[0].shape);
    };
    assert_eq!(polygons[1..], [l]);
    // The anchor is not added again.
    assert_eq!(read(&write(&once).0).pads, once.pads);
}

#[test]
fn an_octagon_keeps_its_cut() {
    let b = read(&write(&smd(PadShape::Octagon, 2.0, 3.0)).0);
    assert_eq!(
        b.pads[0].shape,
        PadShape::Chamfered {
            chamfer: mm(0.5),
            corners: [true; 4],
            corner_radius: 0
        }
    );
}

#[test]
fn pads_kicad_cannot_express_are_refused() {
    let refused = |b: &Board| {
        let e = footprint_with_report(b, &FootprintOptions::default()).unwrap_err();
        assert!(
            matches!(&e, WriteError::Pad { number, .. } if number == "7"),
            "{e}"
        );
        e.to_string()
    };
    let beside = polygon(&[(1.0, 1.0), (2.0, 1.0), (2.0, 2.0)]);
    let custom = |p: Polygon| smd(PadShape::Custom { polygons: vec![p] }, 2.0, 2.0);
    assert!(refused(&custom(beside.clone())).contains("origin"));
    let mut holed = polygon(&[(-3.0, -3.0), (3.0, -3.0), (3.0, 3.0), (-3.0, 3.0)]);
    holed.holes.push(beside.outline);
    assert!(refused(&custom(holed)).contains("hole"));

    let mut slot = smd(PadShape::Circle, 4.0, 4.0);
    slot.pads[0].kind = PadKind::ThroughHole;
    slot.pads[0].copper = Some(LayerSpan::THROUGH);
    let drill = |slot_rotation| Drill {
        diameter: mm(1.0),
        slot_length: Some(mm(3.0)),
        slot_rotation,
        plated: true,
        ..Drill::default()
    };
    slot.pads[0].drill = Some(drill(45.0));
    assert!(refused(&slot).contains("slot"));
    for (rotation, back) in [(0.0, 0.0), (90.0, 90.0), (180.0, 0.0), (-90.0, 90.0)] {
        slot.pads[0].drill = Some(drill(rotation));
        assert_eq!(
            read(&write(&slot).0).pads[0].drill,
            Some(drill(back)),
            "{rotation}"
        );
    }
}

#[test]
fn layer_names_are_the_inverse_of_reading_them() {
    let layers = LayerMap::new(4);
    let sided = ["Cu", "SilkS", "Mask", "Paste", "Adhes", "CrtYd", "Fab"];
    let mut names: Vec<String> = ["F", "B"]
        .iter()
        .flat_map(|s| sided.map(|k| format!("{s}.{k}")))
        .collect();
    names.extend(
        [
            "In1.Cu",
            "In2.Cu",
            "Edge.Cuts",
            "Margin",
            "Dwgs.User",
            "Cmts.User",
            "Eco1.User",
            "Eco2.User",
        ]
        .map(str::to_owned),
    );
    names.extend((1..=45).map(|n| format!("User.{n}")));
    for name in names {
        assert_eq!(layer_name(layers.layer(&name).unwrap()), name);
    }
}

#[test]
fn fields_without_a_text_are_hidden_texts() {
    let mut b = board();
    b.components[0].side = Side::Bottom;
    for (key, value) in [
        ("description", "A part"),
        ("MPN", "X1"),
        ("ki_fp_filters", "T*"),
    ] {
        b.components[0]
            .properties
            .insert(key.to_owned(), value.to_owned());
    }
    let (text, _) = write(&b);
    for line in text.lines().filter(|l| l.contains("(property")) {
        assert!(line.contains("(layer") || line.contains("ki_"), "{line}");
    }
    let back = read(&text);
    let hidden: Vec<_> = back.texts.iter().filter(|t| !t.text.visible).collect();
    assert_eq!(hidden.len(), 2);
    assert!(
        hidden
            .iter()
            .all(|t| t.layer == Layer::Fabrication(Side::Bottom))
    );
    assert_eq!(back.components[0].properties["description"], "A part");
}

#[test]
fn a_filled_in_description_field_goes_before_the_library_text() {
    let read = |field: &str| {
        let text = format!(r#"(footprint "A" (descr "library") (tags "a b"){field})"#);
        read(&text).components.remove(0).properties
    };
    assert_eq!(read("")["description"], "library");
    assert_eq!(read("")["tags"], "a b");
    assert_eq!(
        read(r#"(property "Description" "")"#)["description"],
        "library"
    );
    assert_eq!(
        read(r#"(property "Description" "own")"#)["description"],
        "own"
    );
}

fn graphic(layer: Layer, shape: Shape) -> Graphic {
    Graphic {
        layer,
        shape,
        stroke: ecad_model::geometry::Stroke::default(),
        filled: true,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
    }
}

#[test]
fn shapes_kicad_9_lacks_become_polygons() {
    let mut b = board();
    b.graphics.push(graphic(
        Layer::Silkscreen(Side::Top),
        Shape::Ellipse {
            center: Point::from_mm(1.0, 2.0),
            radius_x: mm(3.0),
            radius_y: mm(1.0),
            rotation: 90.0,
        },
    ));
    b.graphics.push(graphic(
        Layer::Silkscreen(Side::Top),
        Shape::Rect {
            min: Point::from_mm(-2.0, -1.0),
            max: Point::from_mm(2.0, 1.0),
            corner_radius: mm(0.5),
        },
    ));
    let (text, left_out) = write(&b);
    assert!(left_out.is_empty(), "{left_out:?}");
    let back = read(&text);
    let near = |a: Coord, b: f64| (a - mm(b)).abs() < 5_000;
    for (g, [x0, y0, x1, y1], area) in [
        (&back.graphics[0], [0.0, -1.0, 2.0, 5.0], 9.42),
        (&back.graphics[1], [-2.0, -1.0, 2.0, 1.0], 7.79),
    ] {
        let Shape::Polygon(p) = &g.shape else {
            panic!("{:?}", g.shape);
        };
        let bb = p.outline.bbox();
        assert!(near(bb.min.x, x0) && near(bb.min.y, y0), "{bb:?}");
        assert!(near(bb.max.x, x1) && near(bb.max.y, y1), "{bb:?}");
        assert!((p.outline.signed_area().abs() / 1e12 - area).abs() < 0.02);
    }
}

#[test]
fn what_is_left_out_is_reported() {
    let mut b = board();
    b.components[0].height = Some(mm(1.0));
    b.holes.push(ecad_model::board::Hole::default());
    b.graphics.push(Graphic {
        clear: true,
        ..graphic(
            Layer::TOP_COPPER,
            Shape::Circle {
                center: Point::ZERO,
                radius: mm(1.0),
            },
        )
    });
    b.components[0]
        .models
        .push(Model3d::from_path("kicad-embed://a.step"));
    let (text, left_out) = write(&b);
    assert!(
        !text.contains("(model") && !text.contains("fp_circle"),
        "{text}"
    );
    assert_eq!(left_out.len(), 4, "{left_out:?}");
    assert!(left_out.iter().any(|l| l.contains("kicad-embed://a.step")));
}

#[test]
fn embedded_models_of_one_name_keep_their_own_data() {
    let mut b = board();
    let step = |fill: u8| ModelSource::Embedded {
        name: "a.step".into(),
        data: vec![fill; 32].into(),
    };
    for fill in [1, 2, 1] {
        b.components[0].models.push(Model3d {
            source: step(fill),
            ..Model3d::from_path("a.step")
        });
    }
    let options = FootprintOptions {
        embed_models: true,
        ..FootprintOptions::default()
    };
    let w = footprint_with_report(&b, &options).unwrap();
    assert_eq!(w.text.matches("(type model)").count(), 2);
    let back = read(&w.text);
    let read: Vec<_> = back.components[0]
        .models
        .iter()
        .map(|m| match &m.source {
            ModelSource::Embedded { name, data } => (name.as_str(), data[0]),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(read, [("a.step", 1), ("a_2.step", 2), ("a.step", 1)]);
}
