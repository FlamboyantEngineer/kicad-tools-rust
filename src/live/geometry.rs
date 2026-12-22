//! Moving and turning board items as messages.
//!
//! KiCad's API gives what is in a footprint at its place on the board, so moving a footprint means
//! moving everything in it. Two things are kept in their parent's own coordinates: the shapes inside
//! a pad stack, and the outline of a zone inside a footprint.

use super::proto::{Message, Value};

/// Vectors that are sizes or offsets rather than places.
const SIZES: [&str; 11] = [
    "size",
    "offset",
    "trapezoid_delta",
    "hatching_offset",
    "knockout_margin",
    "transform_origin_offset",
    "extent",
    "spacing",
    "origin_offset",
    "diameter",
    "user_page_size",
];

/// A move: turn around a point, counterclockwise as KiCad shows it, then shift.
#[derive(Debug, Clone, Copy)]
pub struct Motion {
    /// The point to turn around, in nanometres.
    pub center: [i64; 2],
    /// Degrees.
    pub angle: f64,
    /// The shift, in nanometres.
    pub shift: [i64; 2],
}

impl Motion {
    /// Where a point goes.
    pub fn apply(&self, [x, y]: [i64; 2]) -> [i64; 2] {
        let (dx, dy) = (x - self.center[0], y - self.center[1]);
        let turned = match self.angle.rem_euclid(360.0) {
            // Exact, so that turning four times changes nothing.
            0.0 => [dx, dy],
            90.0 => [dy, -dx],
            180.0 => [-dx, -dy],
            270.0 => [-dy, dx],
            angle => {
                let (sin, cos) = angle.to_radians().sin_cos();
                let (dx, dy) = (dx as f64, dy as f64);
                [
                    (dy * sin + dx * cos).round() as i64,
                    (dy * cos - dx * sin).round() as i64,
                ]
            }
        };
        [
            turned[0] + self.center[0] + self.shift[0],
            turned[1] + self.center[1] + self.shift[1],
        ]
    }

    fn turn(&self, angle: &mut Message) {
        let field = "value_degrees";
        let turned = angle.number(field) + self.angle;
        angle.set(field, normalized(turned));
    }
}

/// An angle within -180 (excluded) to 180 degrees.
pub fn normalized(angle: f64) -> f64 {
    let a = angle.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

/// The place an item is at: its position, or where a track starts. `None` for an outline.
pub fn position(item: &Message) -> Option<[i64; 2]> {
    let field = ["position", "start", "origin"]
        .into_iter()
        .find(|f| item.has_field(f));
    let field = field.or(match item.kind() {
        "BoardText" | "SchematicText" => Some("text.position"),
        "BoardTextBox" | "SchematicTextBox" => Some("textbox.top_left"),
        "Field" => Some("text.text.position"),
        _ => None,
    })?;
    Some(point(item.message(field)?))
}

/// A `common.types.Vector2` in nanometres.
pub fn point(vector: &Message) -> [i64; 2] {
    [vector.int("x_nm"), vector.int("y_nm")]
}

/// Moves a board item with everything in it.
pub fn transform(item: &mut Message, motion: &Motion) {
    let footprint = item.kind() == "FootprintInstance";
    walk(item, motion, false);
    if footprint {
        let angle = normalized(item.number("orientation.value_degrees") + motion.angle);
        item.set("orientation.value_degrees", angle);
    }
}

/// Moves a footprint to `at` and, when given, turns it to `angle`.
pub fn place(footprint: &mut Message, at: [i64; 2], angle: Option<f64>) {
    let from = [
        footprint.int("position.x_nm"),
        footprint.int("position.y_nm"),
    ];
    let old = footprint.number("orientation.value_degrees");
    let motion = Motion {
        center: from,
        angle: angle.map_or(0.0, |a| normalized(a - old)),
        shift: [at[0] - from[0], at[1] - from[1]],
    };
    transform(footprint, &motion);
}

/// `inside` says that the message is in a footprint's definition.
fn walk(m: &mut Message, motion: &Motion, inside: bool) {
    match m.kind() {
        "Any" => {
            if let Some(mut item) = m.unpack() {
                walk(&mut item, motion, inside);
                *m = item.pack();
            }
            return;
        }
        // Everything but its angle is relative to the pad or via.
        "PadStack" => {
            if motion.angle != 0.0 {
                if !m.has("angle") {
                    m.set("angle.value_degrees", 0.0);
                }
                if let Some(angle) = m.message_mut("angle") {
                    motion.turn(angle);
                }
            }
            return;
        }
        "TextAttributes" | "Barcode" if motion.angle != 0.0 => {
            let field = if m.kind() == "Barcode" {
                "orientation"
            } else {
                "angle"
            };
            if !m.has(field) {
                m.set(&format!("{field}.value_degrees"), 0.0);
            }
            if let Some(angle) = m.message_mut(field) {
                motion.turn(angle);
            }
        }
        "GraphicShape" if motion.angle.rem_euclid(90.0) != 0.0 && m.has("rectangle") => {
            square_to_polygon(m);
        }
        "GraphicEllipseAttributes" | "GraphicEllipseArcAttributes" => {
            if let Some(angle) = m.message_mut("rotation") {
                motion.turn(angle);
            }
        }
        _ => {}
    }
    let definition = m.name() == "board.types.Footprint";
    let inside_zone = inside && m.kind() == "Zone";
    m.each_message(&mut |name, child| {
        if child.kind() == "Vector2" {
            // The anchor of a footprint's definition is in its own coordinates.
            if !(SIZES.contains(&name) || definition && name == "anchor") {
                let [x, y] = motion.apply(point(child));
                child.set("x_nm", x).set("y_nm", y);
            }
        } else if !inside_zone || name != "outline" {
            walk(child, motion, inside || definition);
        }
    });
}

/// A rectangle turned by other than quarter turns is not one any more.
fn square_to_polygon(shape: &mut Message) {
    let corner = |name: &str| shape.message(name).map(point).unwrap_or_default();
    let [left, top] = corner("rectangle.top_left");
    let [right, bottom] = corner("rectangle.bottom_right");
    let nodes = [[left, top], [right, top], [right, bottom], [left, bottom]].map(|[x, y]| {
        Message::new("common.types.PolyLineNode")
            .with("point.x_nm", x)
            .with("point.y_nm", y)
    });
    let outline = Message::new("common.types.PolyLine")
        .with_all("nodes", nodes)
        .with("closed", true);
    let polygon = Message::new("common.types.PolygonWithHoles").with("outline", outline);
    shape.set("polygon.polygons", Value::Message(polygon));
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Quarter turns are exact.
mod tests {
    use super::super::{nm, vector};
    use super::*;

    fn footprint() -> Message {
        let pad = Message::new("board.types.Pad")
            .with("number", "1")
            .with("position", vector(11.0, 20.0))
            .with("pad_stack.angle.value_degrees", 0.0);
        let mut stack_layer = Message::new("board.types.PadStackLayer");
        stack_layer.set("size", vector(1.0, 0.5));
        let mut pad = pad;
        pad.push("pad_stack.copper_layers", stack_layer);
        let shape = Message::new("board.types.BoardGraphicShape")
            .with("shape.rectangle.top_left", vector(9.0, 19.0))
            .with("shape.rectangle.bottom_right", vector(11.0, 21.0));
        let node = Message::new("common.types.PolyLineNode").with("point", vector(1.0, 0.0));
        let outline = Message::new("common.types.PolyLine").with_all("nodes", [node]);
        let zone = Message::new("board.types.Zone").with(
            "outline.polygons",
            Message::new("common.types.PolygonWithHoles").with("outline", outline),
        );
        Message::new("board.types.FootprintInstance")
            .with("position", vector(10.0, 20.0))
            .with("orientation.value_degrees", 0.0)
            .with("reference_field.text.text.position", vector(10.0, 18.0))
            .with(
                "reference_field.text.text.attributes.angle.value_degrees",
                0.0,
            )
            .with_all("definition.items", [pad, shape, zone])
    }

    fn at(m: &Message, path: &str) -> [i64; 2] {
        point(m.message(path).unwrap())
    }

    #[test]
    fn a_footprint_takes_its_parts_along() {
        let mut f = footprint();
        place(&mut f, [nm(50.0), nm(60.0)], Some(90.0));
        assert_eq!(at(&f, "position"), [nm(50.0), nm(60.0)]);
        assert_eq!(f.number("orientation.value_degrees"), 90.0);
        // Counterclockwise on a board whose y points down.
        assert_eq!(
            at(&f, "reference_field.text.text.position"),
            [nm(48.0), nm(60.0)]
        );
        assert_eq!(
            f.number("reference_field.text.text.attributes.angle.value_degrees"),
            90.0
        );
        let items: Vec<_> = f
            .messages("definition.items")
            .filter_map(Message::unpack)
            .collect();
        assert_eq!(at(&items[0], "position"), [nm(50.0), nm(59.0)]);
        assert_eq!(items[0].number("pad_stack.angle.value_degrees"), 90.0);
        assert_eq!(
            at(&items[0], "pad_stack.copper_layers.size"),
            [nm(1.0), nm(0.5)]
        );
        assert_eq!(
            at(&items[1], "shape.rectangle.top_left"),
            [nm(49.0), nm(61.0)]
        );
        // The outline is in the footprint's coordinates.
        let node = "outline.polygons.outline.nodes.point";
        assert_eq!(at(&items[2], node), [nm(1.0), 0]);
    }

    #[test]
    fn a_turned_rectangle_becomes_a_polygon() {
        let mut f = footprint();
        place(&mut f, [nm(10.0), nm(20.0)], Some(45.0));
        let shape = f
            .messages("definition.items")
            .nth(1)
            .unwrap()
            .unpack()
            .unwrap();
        assert!(!shape.has("shape.rectangle"));
        assert_eq!(shape.list("shape.polygon.polygons.outline.nodes").len(), 4);
    }

    #[test]
    fn four_quarter_turns_change_nothing() {
        let mut f = footprint();
        for angle in [90.0, 180.0, -90.0, 0.0] {
            place(&mut f, [nm(10.0), nm(20.0)], Some(angle));
        }
        assert_eq!(f.to_json(), footprint().to_json());
    }
}
