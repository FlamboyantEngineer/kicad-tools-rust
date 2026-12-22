//! Moving and turning board items as messages.
//!
//! KiCad's API gives what is in a footprint at its place on the board, so moving a footprint means
//! moving everything in it. Two things are kept in their parent's own coordinates: the shapes inside
//! a pad stack, and the outline of a zone inside a footprint.

use super::ApiError;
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

/// How near to a multiple of 90 degrees a turn is one: the difference of two angles is not exact.
/// Over two metres this is less than a nanometre.
const QUARTER_SLACK: f64 = 1e-9;
/// Most footprints and other messages inside each other that are moved along. KiCad's have two.
const MAX_NESTED: usize = 16;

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
    /// The turn as an angle within -180 (excluded) to 180 degrees, quarter turns exactly.
    fn turned(&self) -> f64 {
        let quarter = (self.angle / 90.0).round() * 90.0;
        if (self.angle - quarter).abs() <= QUARTER_SLACK {
            normalized(quarter)
        } else {
            normalized(self.angle)
        }
    }

    /// Whether it turns by anything else than quarter turns.
    fn is_skew(&self) -> bool {
        self.turned() % 90.0 != 0.0
    }

    /// Where a point goes. A place beyond the range of the numbers is at their end.
    pub fn apply(&self, [x, y]: [i64; 2]) -> [i64; 2] {
        let (dx, dy) = (
            x.saturating_sub(self.center[0]),
            y.saturating_sub(self.center[1]),
        );
        let turned = match self.turned() {
            // Exact, so that turning four times changes nothing.
            0.0 => [dx, dy],
            90.0 => [dy, dx.saturating_neg()],
            180.0 => [dx.saturating_neg(), dy.saturating_neg()],
            -90.0 => [dy.saturating_neg(), dx],
            angle => {
                let (sin, cos) = angle.to_radians().sin_cos();
                let (dx, dy) = (dx as f64, dy as f64);
                [
                    (dy * sin + dx * cos).round() as i64,
                    (dy * cos - dx * sin).round() as i64,
                ]
            }
        };
        [0, 1].map(|i| {
            turned[i]
                .saturating_add(self.center[i])
                .saturating_add(self.shift[i])
        })
    }

    /// Turns the angle in `field` of `m`. Unset it is 0.
    fn turn(&self, m: &mut Message, field: &str) {
        let turn = self.turned();
        if turn != 0.0 {
            let path = format!("{field}.value_degrees");
            let turned = m.number(&path) + turn;
            m.set(&path, normalized(turned));
        }
    }
}

/// An angle within -180 (excluded) to 180 degrees. One that is no number is 0.
pub fn normalized(angle: f64) -> f64 {
    if !angle.is_finite() {
        return 0.0;
    }
    let a = angle.rem_euclid(360.0);
    // Adding 0 makes -0 an ordinary one.
    if a > 180.0 { a - 360.0 } else { a + 0.0 }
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

/// Moves a board item with everything in it, as far as it can go along: [`try_transform`] says what
/// cannot. An angle that is no number does not turn it.
pub fn transform(item: &mut Message, motion: &Motion) {
    walk(item, motion, false, 0, &mut Vec::new());
    if item.kind() == "FootprintInstance" {
        motion.turn(item, "orientation");
    }
}

/// [`transform`] for an item that has to stay whole.
///
/// # Errors
/// When a part of the item would stay behind or change its shape: one of a type this version does not
/// know, or, turned by anything else than quarter turns, a text box, a table or a dimension along an
/// axis. The API has no form for those three. The item is as before then.
pub fn try_transform(item: &mut Message, motion: &Motion) -> Result<(), ApiError> {
    if !motion.angle.is_finite() {
        return Err(ApiError::Invalid(format!("{} is no angle", motion.angle)));
    }
    let mut moved = item.clone();
    let mut left = Vec::new();
    walk(&mut moved, motion, false, 0, &mut left);
    if !left.is_empty() {
        left.sort();
        left.dedup();
        let left = left.join(", ");
        return Err(ApiError::Invalid(format!("it cannot move with its {left}")));
    }
    if moved.kind() == "FootprintInstance" {
        motion.turn(&mut moved, "orientation");
    }
    *item = moved;
    Ok(())
}

/// The motion that brings a footprint to `at` and, when given, to `angle`.
fn motion_to(footprint: &Message, at: [i64; 2], angle: Option<f64>) -> Motion {
    let from = [
        footprint.int("position.x_nm"),
        footprint.int("position.y_nm"),
    ];
    let old = footprint.number("orientation.value_degrees");
    Motion {
        center: from,
        angle: angle.map_or(0.0, |a| normalized(a) - normalized(old)),
        shift: [0, 1].map(|i| at[i].saturating_sub(from[i])),
    }
}

/// Moves a footprint to `at` and, when given, turns it to `angle`. As [`transform`], it leaves behind
/// what cannot go along; an angle that is no number does not turn it.
pub fn place(footprint: &mut Message, at: [i64; 2], angle: Option<f64>) {
    let angle = angle.filter(|a| a.is_finite());
    let motion = motion_to(footprint, at, angle);
    transform(footprint, &motion);
    if let Some(angle) = angle {
        footprint.set("orientation.value_degrees", normalized(angle));
    }
}

/// [`place`] for a footprint that has to stay whole.
///
/// # Errors
/// As [`try_transform`], and for an angle that is no number.
pub fn try_place(
    footprint: &mut Message,
    at: [i64; 2],
    angle: Option<f64>,
) -> Result<(), ApiError> {
    if let Some(angle) = angle.filter(|a| !a.is_finite()) {
        return Err(ApiError::Invalid(format!("{angle} is no angle")));
    }
    let motion = motion_to(footprint, at, angle);
    try_transform(footprint, &motion)?;
    if let Some(angle) = angle {
        footprint.set("orientation.value_degrees", normalized(angle));
    }
    Ok(())
}

/// `inside` says that the message is in a footprint's definition. What cannot go along is added to
/// `left`.
fn walk(m: &mut Message, motion: &Motion, inside: bool, nested: usize, left: &mut Vec<String>) {
    match m.kind() {
        "Any" => {
            if let Some(mut item) = m.unpack().filter(|_| nested < MAX_NESTED) {
                walk(&mut item, motion, inside, nested + 1, left);
                *m = item.pack();
            } else {
                let name = m.text("type_url").rsplit('/').next().unwrap_or_default();
                left.push(format!("item of the unknown type {name:?}"));
            }
            return;
        }
        // Everything but its angle is relative to the pad or via.
        "PadStack" => {
            motion.turn(m, "angle");
            return;
        }
        "TextAttributes" => motion.turn(m, "angle"),
        "Barcode" | "GridItem" => motion.turn(m, "orientation"),
        "GraphicEllipseAttributes" | "GraphicEllipseArcAttributes" => motion.turn(m, "rotation"),
        "GraphicShape" if motion.is_skew() && m.has("rectangle") => rectangle_to_polygon(m),
        "OrthogonalDimensionAttributes" => {
            if motion.is_skew() {
                left.push("dimension along an axis".into());
            } else {
                turn_axis(m, motion);
            }
        }
        "TextBox" if motion.is_skew() => {
            left.push("text box".into());
            // Two turned corners would be those of another upright box. Its size and place are kept.
            let corner = |name: &str| m.message(name).map(point).unwrap_or_default();
            let (a, b) = (corner("top_left"), corner("bottom_right"));
            let half = [0, 1].map(|i| b[i].saturating_sub(a[i]) / 2);
            let center = [0, 1].map(|i| a[i].saturating_add(half[i]));
            let to = motion.apply(center);
            for (name, old) in [("top_left", a), ("bottom_right", b)] {
                for (i, axis) in ["x_nm", "y_nm"].into_iter().enumerate() {
                    let new = old[i].saturating_sub(center[i]).saturating_add(to[i]);
                    m.set(&format!("{name}.{axis}"), new);
                }
            }
            if let Some(attributes) = m.message_mut("attributes") {
                walk(attributes, motion, inside, nested, left);
            }
            return;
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
            walk(child, motion, inside || definition, nested, left);
        }
    });
}

/// Turns the axis a dimension measures along by quarter turns. Its height is where the dimension line
/// is from the start, across that axis.
fn turn_axis(dimension: &mut Message, motion: &Motion) {
    let along_x = match dimension.enumeration("alignment").as_str() {
        "AA_X_AXIS" => true,
        "AA_Y_AXIS" => false,
        _ => return,
    };
    let height = dimension.int("height.value_nm");
    let line = if along_x { [0, height] } else { [height, 0] };
    let turn = Motion {
        center: [0, 0],
        angle: motion.angle,
        shift: [0, 0],
    };
    let line = turn.apply(line);
    // Half a turn leaves the axis, a quarter does not.
    let along_x = along_x != (turn.apply([1, 0])[0] == 0);
    let axis = if along_x { "AA_X_AXIS" } else { "AA_Y_AXIS" };
    dimension.set("alignment", axis);
    if dimension.has("height") {
        dimension.set("height.value_nm", line[usize::from(along_x)]);
    }
}

/// A rectangle turned by other than quarter turns is not one any more. Its round corners become arcs.
fn rectangle_to_polygon(shape: &mut Message) {
    let corner = |name: &str| shape.message(name).map(point).unwrap_or_default();
    let (a, b) = (
        corner("rectangle.top_left"),
        corner("rectangle.bottom_right"),
    );
    // After an earlier quarter turn the names of the corners do not say where they are.
    let [left, top] = [0, 1].map(|i| a[i].min(b[i]));
    let [right, bottom] = [0, 1].map(|i| a[i].max(b[i]));
    let half = (right.saturating_sub(left)).min(bottom.saturating_sub(top)) / 2;
    let radius = shape
        .int("rectangle.corner_radius.value_nm")
        .clamp(0, half.max(0));
    let vector = |x: i64, y: i64| {
        Message::new("common.types.Vector2")
            .with("x_nm", x)
            .with("y_nm", y)
    };
    let node = || Message::new("common.types.PolyLineNode");
    // From the left end of the top side around. A corner with the way from it into the rectangle.
    let corners = [
        [left, top, 1, 1],
        [right, top, -1, 1],
        [right, bottom, -1, -1],
        [left, bottom, 1, -1],
    ];
    let nodes = corners.iter().enumerate().map(|(i, &[x, y, dx, dy])| {
        if radius == 0 {
            return node().with("point", vector(x, y));
        }
        let middle = (radius as f64 * (1.0 - std::f64::consts::FRAC_1_SQRT_2)).round() as i64;
        let on_side = vector(x, y + dy * radius);
        let on_top = vector(x + dx * radius, y);
        let (start, end) = if i % 2 == 0 {
            (on_side, on_top)
        } else {
            (on_top, on_side)
        };
        node()
            .with("arc.start", start)
            .with("arc.mid", vector(x + dx * middle, y + dy * middle))
            .with("arc.end", end)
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
