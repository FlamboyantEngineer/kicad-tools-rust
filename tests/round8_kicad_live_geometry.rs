//! Moving and turning footprints as messages, on exact values, and the message codec. Nothing here
//! has been compared with a running KiCad.
#![cfg(feature = "live")]
#![allow(clippy::float_cmp)] // Quarter turns are exact.

use serde_json::json;

use kicad_tools::live::proto::Message;
use kicad_tools::live::{geometry, nm, vector};

fn m(name: &str) -> Message {
    Message::new(name)
}

fn at(m: &Message, path: &str) -> [i64; 2] {
    geometry::point(m.message(path).unwrap())
}

fn mm(x: f64, y: f64) -> [i64; 2] {
    [nm(x), nm(y)]
}

fn footprint(angle: f64, item: &Message) -> Message {
    m("board.types.FootprintInstance")
        .with("position", vector(0.0, 0.0))
        .with("orientation.value_degrees", angle)
        .with_all("definition.items", [item.clone()])
}

fn part(footprint: &Message) -> Message {
    let item = footprint.messages("definition.items").next().unwrap();
    item.unpack().unwrap()
}

/// `item` in a footprint at the origin that turns from one angle to another.
fn turned(item: &Message, old: f64, new: f64) -> Message {
    let mut f = footprint(old, item);
    geometry::try_place(&mut f, [0, 0], Some(new)).unwrap();
    assert_eq!(
        f.number("orientation.value_degrees"),
        geometry::normalized(new)
    );
    // What the older function does is the same.
    let mut g = footprint(old, item);
    geometry::place(&mut g, [0, 0], Some(new));
    assert_eq!(f, g);
    part(&f)
}

/// Why `item` cannot turn with its footprint, which stays as it was.
fn refused(item: &Message, new: f64) -> String {
    let before = footprint(0.0, item);
    let mut f = before.clone();
    let e = geometry::try_place(&mut f, mm(5.0, 5.0), Some(new)).unwrap_err();
    assert_eq!(f, before);
    e.to_string()
}

fn rectangle(radius: f64) -> Message {
    m("board.types.BoardGraphicShape")
        .with("shape.rectangle.top_left", vector(0.0, 0.0))
        .with("shape.rectangle.bottom_right", vector(4.0, 2.0))
        .with("shape.rectangle.corner_radius.value_nm", nm(radius))
}

/// KT-LIVE-5.2
#[test]
fn a_quarter_turn_is_exact_from_any_angle() {
    for tenth in (1..3600).step_by(7) {
        let old = geometry::normalized(f64::from(tenth) / 10.0);
        for (turn, corner) in [
            (0.0, mm(4.0, 2.0)),
            (90.0, mm(2.0, -4.0)),
            (180.0, mm(-4.0, -2.0)),
            (270.0, mm(-2.0, 4.0)),
        ] {
            let new: f64 = format!("{:.1}", old + turn).parse().unwrap();
            let part = turned(&rectangle(0.5), old, new);
            let corner_is = at(&part, "shape.rectangle.bottom_right");
            assert_eq!(corner_is, corner, "{old} to {new}");
        }
    }
    // Less than a quarter is none.
    assert!(turned(&rectangle(0.0), 0.0, 89.999).has("shape.polygon"));
}

/// KT-LIVE-5.2
#[test]
fn a_round_corner_stays_one() {
    let shape = turned(&rectangle(0.5), 0.0, 30.0);
    let nodes: Vec<_> = shape
        .messages("shape.polygon.polygons.outline.nodes")
        .collect();
    let (sin, cos) = 30_f64.to_radians().sin_cos();
    let turn = |[x, y]: [f64; 2]| [x * cos + y * sin, y * cos - x * sin].map(nm);
    let r = 0.5 * (1.0 - std::f64::consts::FRAC_1_SQRT_2);
    let expected = [
        [[0.0, 0.5], [r, r], [0.5, 0.0]],
        [[3.5, 0.0], [4.0 - r, r], [4.0, 0.5]],
        [[4.0, 1.5], [4.0 - r, 2.0 - r], [3.5, 2.0]],
        [[0.5, 2.0], [r, 2.0 - r], [0.0, 1.5]],
    ];
    assert_eq!(nodes.len(), 4);
    for (node, expected) in nodes.iter().zip(expected) {
        for (name, point) in ["arc.start", "arc.mid", "arc.end"].iter().zip(expected) {
            let (is, wanted) = (at(node, name), turn(point));
            // The middle is rounded twice.
            let off = (is[0] - wanted[0]).abs().max((is[1] - wanted[1]).abs());
            assert!(off <= 1, "{name}: {is:?} {wanted:?}");
        }
    }
    // A radius larger than the shape is that of its short side, also after a quarter turn, when the
    // corner named top left is another one.
    let shape = turned(&turned(&rectangle(9.0), 0.0, 90.0), 90.0, 135.0);
    let first = "shape.polygon.polygons.outline.nodes";
    let node = shape.messages(first).next().unwrap();
    // The shape is 0..2 by -4..0 there: its arc goes from (0, -3) to (1, -4).
    let turn = |x: f64, y: f64| [(x + y) / 2_f64.sqrt(), (y - x) / 2_f64.sqrt()].map(nm);
    assert_eq!(at(node, "arc.start"), turn(0.0, -3.0));
    assert_eq!(at(node, "arc.end"), turn(1.0, -4.0));
    // Without a radius the corners are points.
    let shape = turned(&rectangle(0.0), 0.0, 45.0);
    assert!(shape.messages(first).all(|n| n.has("point")));
}

/// KT-LIVE-5.1
#[test]
fn a_dimension_along_an_axis_measures_the_same_length() {
    let dimension = |axis: &str| {
        m("board.types.Dimension")
            .with("orthogonal.start", vector(0.0, 0.0))
            .with("orthogonal.end", vector(10.0, 3.0))
            .with("orthogonal.height.value_nm", nm(-2.0))
            .with("orthogonal.alignment", axis)
    };
    let (x, y) = ("AA_X_AXIS", "AA_Y_AXIS");
    for (axis, angle, end, new_axis, height) in [
        (x, 0.0, mm(10.0, 3.0), x, -2.0),
        (x, 90.0, mm(3.0, -10.0), y, -2.0),
        (x, 180.0, mm(-10.0, -3.0), x, 2.0),
        (x, 270.0, mm(-3.0, 10.0), y, 2.0),
        (y, 90.0, mm(3.0, -10.0), x, 2.0),
        (y, 180.0, mm(-10.0, -3.0), y, 2.0),
        (y, 270.0, mm(-3.0, 10.0), x, -2.0),
    ] {
        let d = turned(&dimension(axis), 0.0, angle);
        assert_eq!(at(&d, "orthogonal.end"), end, "{axis} {angle}");
        assert_eq!(d.enumeration("orthogonal.alignment"), new_axis, "{angle}");
        let is = d.int("orthogonal.height.value_nm");
        assert_eq!(is, nm(height), "{axis} {angle}");
    }
    let why = refused(&dimension(x), 45.0);
    assert!(why.contains("dimension along an axis"), "{why}");
}

/// KT-LIVE-5.2
#[test]
fn a_text_box_turns_by_quarters_only() {
    let text_box = m("board.types.BoardTextBox")
        .with("textbox.top_left", vector(1.0, 0.0))
        .with("textbox.bottom_right", vector(3.0, 2.0));
    let b = turned(&text_box, 0.0, 90.0);
    assert_eq!(at(&b, "textbox.top_left"), mm(0.0, -1.0));
    assert_eq!(at(&b, "textbox.bottom_right"), mm(2.0, -3.0));
    assert!(refused(&text_box, 45.0).contains("text box"));
    let mut cell = m("board.types.TableCell");
    cell.set("text_box", text_box.clone());
    let table = m("board.types.Table").with_all("cells", [cell]);
    assert!(refused(&table, 45.0).contains("text box"));
    // Moved only, or by the function that does what it can, it keeps its size.
    let mut f = footprint(45.0, &text_box);
    geometry::try_place(&mut f, mm(1.0, 1.0), Some(45.0)).unwrap();
    assert_eq!(at(&part(&f), "textbox.top_left"), mm(2.0, 1.0));
    let mut f = footprint(0.0, &text_box);
    geometry::place(&mut f, [0, 0], Some(-90.0 + 45.0));
    let (a, b) = (
        at(&part(&f), "textbox.top_left"),
        at(&part(&f), "textbox.bottom_right"),
    );
    assert_eq!([b[0] - a[0], b[1] - a[1]], mm(2.0, 2.0));
    // The centre was at (2, 1).
    assert_eq!([a[0] + nm(1.0), a[1] + nm(1.0)], [707_107, 2_121_320]);
}

/// KT-LIVE-5.7
#[test]
fn an_unknown_part_keeps_the_footprint_where_it_is() {
    let later = m("google.protobuf.Any")
        .with("type_url", "type.googleapis.com/kiapi.board.types.Later")
        .with("value", vec![1_u8, 2]);
    let before = footprint(0.0, &later);
    let mut f = before.clone();
    let e = geometry::try_place(&mut f, mm(5.0, 5.0), None).unwrap_err();
    assert!(e.to_string().contains("kiapi.board.types.Later"), "{e}");
    assert_eq!(f, before);
}

#[test]
fn an_ellipse_and_a_grid_turn() {
    let ellipse = m("board.types.BoardGraphicShape")
        .with("shape.ellipse.center", vector(1.0, 0.0))
        .with("shape.ellipse.major_radius.value_nm", nm(3.0));
    let e = turned(&ellipse, 0.0, 90.0);
    assert_eq!(e.number("shape.ellipse.rotation.value_degrees"), 90.0);
    assert_eq!(at(&e, "shape.ellipse.center"), mm(0.0, -1.0));
    let grid = m("board.types.GridItem")
        .with("position", vector(1.0, 0.0))
        .with("cartesian.spacing", vector(2.0, 1.0));
    let g = turned(&grid, 0.0, 90.0);
    assert_eq!(g.number("orientation.value_degrees"), 90.0);
    assert_eq!(at(&g, "position"), mm(0.0, -1.0));
    assert_eq!(at(&g, "cartesian.spacing"), mm(2.0, 1.0));
}

#[test]
fn numbers_that_are_none_move_nothing() {
    for angle in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(geometry::normalized(angle), 0.0);
        assert!(refused(&rectangle(0.0), angle).contains("is no angle"));
        let mut f = footprint(30.0, &rectangle(0.0));
        geometry::place(&mut f, mm(1.0, 0.0), Some(angle));
        assert_eq!(f.number("orientation.value_degrees"), 30.0);
        let corner = at(&part(&f), "shape.rectangle.bottom_right");
        assert_eq!(corner, mm(5.0, 2.0));
    }
    // The end of the range instead of an overflow.
    let mut f = footprint(0.0, &rectangle(0.0));
    geometry::place(&mut f, [i64::MAX, i64::MIN], Some(180.0));
    assert_eq!(at(&f, "position"), [i64::MAX, i64::MIN]);
    let motion = geometry::Motion {
        center: [i64::MIN, 0],
        angle: 90.0,
        shift: [i64::MIN; 2],
    };
    assert_eq!(motion.apply([i64::MAX, i64::MIN]), [i64::MIN; 2]);
}

/// An `Any` in an `Any`, `levels` deep, made without this library's own recursion.
fn nested(levels: usize, wrap: impl Fn(Vec<u8>) -> Message) -> Message {
    let mut m = m("common.commands.Ping").pack();
    for _ in 0..levels {
        m = wrap(m.encode());
    }
    m
}

/// KT-LIMIT-1.3. On a small stack, so that a recursion without a limit would end the process.
#[test]
fn messages_nested_in_packed_ones_have_a_limit() {
    let work = || {
        let any = nested(4_000, |inner| {
            m("google.protobuf.Any")
                .with("type_url", "/google.protobuf.Any")
                .with("value", inner)
        });
        assert_eq!(any.unpack(), None);
        let json = any.to_json();
        assert_eq!(json["@type"], "/google.protobuf.Any");
        assert_eq!(
            Message::from_json("google.protobuf.Any", &json).unwrap(),
            any
        );
        // The same with a message that holds items between two of them.
        let items = nested(2_000, |inner| {
            let any = Message::decode("google.protobuf.Any", &inner).unwrap();
            m("common.commands.CreateItems")
                .with_all("items", [any])
                .pack()
        });
        let text = items.to_json().to_string();
        assert!(text.contains("\"value\""));
        assert_ne!(format!("{items:?}"), "");
        let mut f = footprint(0.0, &items);
        geometry::place(&mut f, [1, 1], None);
        assert!(geometry::try_place(&mut f, [1, 1], None).is_err());
    };
    let thread = std::thread::Builder::new().stack_size(2 << 20);
    thread.spawn(work).unwrap().join().unwrap();
}

/// KT-LIVE-3.1
#[test]
fn json_as_protocol_buffers_defines_it() {
    let cell = "board.types.GridCell";
    let json = json!({"i": -5, "j": 7});
    let m = Message::from_json(cell, &json).unwrap();
    assert_eq!(m.to_json(), json);
    assert_eq!(Message::decode(cell, &m.encode()).unwrap(), m);
    let ends = json!({"i": i32::MIN, "j": i32::MAX});
    let m = Message::from_json(cell, &ends).unwrap();
    assert_eq!(Message::decode(cell, &m.encode()).unwrap().to_json(), ends);
    assert!(Message::from_json(cell, &json!({"i": 3_000_000_000_i64})).is_err());

    let empty = Message::new("google.protobuf.Any");
    assert_eq!(empty.to_json(), json!({}));
    assert_eq!(
        Message::from_json("google.protobuf.Any", &json!({})).unwrap(),
        empty
    );
}
