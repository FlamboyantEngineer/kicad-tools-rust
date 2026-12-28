//! Footprints read from files, written and read again stay the same.

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, Component, Drill, Graphic, Hole, Model3d, ModelSource, Pad, PadCopper, PadKind, PadShape,
};
use ecad_model::geometry::{Contour, Coord, Point, Polygon, Shape, Size, mm};
use ecad_model::layer::{Layer, LayerSpan, Side};
use kicad_tools::common::LayerMap;
use kicad_tools::read_footprint;
use kicad_tools::write::{FootprintOptions, WriteError, footprint, layer_name};

fn read(text: &str) -> Board {
    read_footprint("t.kicad_mod", text)
        .unwrap_or_else(|e| panic!("{e}: {text}"))
        .footprints
        .remove(0)
}

fn write(board: &Board) -> (String, Vec<Diagnostic>) {
    let w = footprint(board, &FootprintOptions::default()).unwrap();
    (w.text, w.diagnostics)
}

#[test]
fn footprint_properties_preserve_literal_escape_names() {
    let mut b = board();
    let part = &mut b.components[0];
    let literal = "µ{slash}{space}{brace} ${slash} ^{bar}";
    part.value = literal.to_owned();
    for field in ["ki_keywords", "Tolerance"] {
        part.properties.insert(field.to_owned(), literal.to_owned());
    }
    let back = read(&write(&b).0);
    let part = &back.components[0];
    assert_eq!(part.value, literal);
    assert_eq!(part.properties["ki_keywords"], literal);
    assert_eq!(part.properties["Tolerance"], literal);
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
        let e = footprint(b, &FootprintOptions::default()).unwrap_err();
        assert!(
            matches!(&e, WriteError::Pad { number, .. } if number == "7"),
            "{e}"
        );
        e.to_string()
    };
    let beside = polygon(&[(1.0, 1.0), (2.0, 1.0), (2.0, 2.0)]);
    let custom = |p: Polygon| smd(PadShape::Custom { polygons: vec![p] }, 2.0, 2.0);
    // Around a hole the origin cannot move onto the copper.
    let mut drilled = custom(beside);
    drilled.pads[0].kind = PadKind::ThroughHole;
    drilled.pads[0].copper = Some(LayerSpan::THROUGH);
    drilled.pads[0].drill = Some(Drill {
        diameter: mm(0.5),
        plated: true,
        ..Drill::default()
    });
    assert!(refused(&drilled).contains("origin"));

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
    for (rotation, back) in [(0.0, 0.0), (90.0, 90.0), (180.0, 0.0), (-90.0, 90.0)] {
        slot.pads[0].drill = Some(drill(rotation));
        assert_eq!(
            read(&write(&slot).0).pads[0].drill,
            Some(drill(back)),
            "{rotation}"
        );
    }
}

/// The box and the area of flattened copper or of a hole, which say where it is.
fn place(rings: &[Contour]) -> ([Point; 2], f64) {
    let mut bounds = rings[0].bbox();
    rings[1..].iter().for_each(|r| bounds.union(&r.bbox()));
    let area = rings.iter().map(|r| {
        let p = r.flatten(1_000.0);
        let next = p.iter().cycle().skip(1);
        let twice: f64 = (p.iter().zip(next))
            .map(|(a, b)| a.x as f64 * b.y as f64 - b.x as f64 * a.y as f64)
            .sum();
        twice.abs() / 2e12
    });
    ([bounds.min, bounds.max], area.fold(0.0, f64::max))
}

fn same_place(a: &[Contour], b: &[Contour], what: &str) {
    let (([lo, hi], area), ([lo2, hi2], area2)) = (place(a), place(b));
    for d in [lo.x - lo2.x, lo.y - lo2.y, hi.x - hi2.x, hi.y - hi2.y] {
        assert!(d.abs() < 10_000, "{what}: {d} nm apart");
    }
    // Arcs of free-form copper are chords of 10 degrees.
    assert!(
        (area / area2 - 1.0).abs() < 0.005,
        "{what}: {area} {area2} mm2"
    );
}

/// KT-WFOOT-4.3: KiCad's slots lie along a side of the pad, so the pad turns with the slot.
#[test]
fn a_slot_at_any_angle_keeps_its_place_and_its_copper() {
    let shapes = [
        PadShape::Circle,
        PadShape::Rect,
        PadShape::Oval,
        PadShape::RoundRect {
            corner_radius: mm(0.5),
        },
    ];
    for shape in shapes {
        for (rotation, slot_rotation) in [(0.0, 45.0), (20.0, 30.0), (90.0, -70.0)] {
            let what = format!("{shape:?} at {rotation} with a slot at {slot_rotation}");
            let width = if shape == PadShape::Circle { 4.0 } else { 5.0 };
            let mut before = smd(shape.clone(), width, 4.0);
            let pad = &mut before.pads[0];
            pad.kind = PadKind::ThroughHole;
            pad.copper = Some(LayerSpan::THROUGH);
            pad.rotation = rotation;
            pad.drill = Some(Drill {
                diameter: mm(1.0),
                slot_length: Some(mm(3.0)),
                slot_rotation,
                offset: Point::from_mm(0.2, -0.1),
                plated: true,
            });
            let (text, lost) = write(&before);
            assert!(lost.is_empty(), "{what}: {lost:?}");
            let after = read(&text);
            let rings = |b: &Board| {
                let pad = &b.pads[0];
                let copper = pad.copper_on(Layer::TOP_COPPER).expect("copper");
                let copper = pad.placed_polygons(&copper, 0);
                let copper: Vec<Contour> = copper.into_iter().map(|p| p.outline).collect();
                let drill = pad.drill.as_ref().expect("a slot");
                (copper, [drill.contour(pad.position, pad.rotation)])
            };
            let ((copper, slot), (copper2, slot2)) = (rings(&before), rings(&after));
            same_place(&copper, &copper2, &what);
            same_place(&slot, &slot2, &what);
            assert_eq!(write(&after).0, text, "{what}: written again");
        }
    }
}

/// KT-WFOOT-4.7
#[test]
fn free_holes_and_slots_become_unplated_pads() {
    let mut b = board();
    let hole = |x: f64, slot_length, slot_rotation| Hole {
        position: Point::from_mm(x, 1.0),
        drill: Drill {
            diameter: mm(1.0),
            slot_length,
            slot_rotation,
            ..Drill::default()
        },
        ..Hole::default()
    };
    b.holes = vec![hole(-3.0, None, 0.0), hole(3.0, Some(mm(2.5)), 30.0)];
    let (text, lost) = write(&b);
    assert!(lost.is_empty(), "{lost:?}");
    assert!(text.contains("np_thru_hole oval"), "{text}");
    let pads = read(&text).pads;
    assert_eq!(pads.len(), 2);
    for (pad, hole) in pads.iter().zip(&b.holes) {
        assert_eq!(pad.kind, PadKind::NonPlated);
        let drill = pad.drill.expect("a hole");
        assert_eq!(
            drill.contour(pad.position, pad.rotation),
            hole.drill.contour(hole.position, 0.0)
        );
        assert!(pad.copper_on(Layer::TOP_COPPER).is_none());
    }
    b.holes[0].drill.plated = true;
    assert!(write(&b).1[0].message.contains("1 holes without a pad"));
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
        id: None,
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
    b.holes.push(Hole::default());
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
    assert!(
        left_out
            .iter()
            .any(|l| l.message.contains("kicad-embed://a.step"))
    );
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
    let w = footprint(&b, &options).unwrap();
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
