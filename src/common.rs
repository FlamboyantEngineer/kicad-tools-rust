//! Pieces shared by the board and schematic readers: units, layers, strokes, fills and text.

use ecad_model::geometry::{
    Color, Coord, Dash, Fill, HAlign, Point, Shape, Stroke, Text, TextStyle, VAlign, mm,
};
use ecad_model::layer::{Layer, Side};

use crate::sexpr::Node;

/// Reads `(at x y [angle])`-style coordinates at argument `first`, flipping Y into the model's
/// Y-up frame.
pub fn xy_at(node: &Node, first: usize) -> Point {
    let x = node.arg_f64(first).unwrap_or(0.0);
    let y = node.arg_f64(first + 1).unwrap_or(0.0);
    Point::new(mm(x), -mm(y))
}

/// Reads the point in child `name`, such as `(start x y)`.
pub fn point(node: &Node, name: &str) -> Option<Point> {
    node.child(name).map(|n| xy_at(n, 0))
}

/// Reads `(at x y angle)` as a point and an angle in degrees.
pub fn at(node: &Node) -> (Point, f64) {
    match node.child("at") {
        Some(a) => (xy_at(a, 0), a.arg_f64(2).unwrap_or(0.0)),
        None => (Point::ZERO, 0.0),
    }
}

/// Reads a length in millimetres from child `name`.
pub fn length(node: &Node, name: &str) -> Option<Coord> {
    node.number(name).map(mm)
}

/// Reads every `(xy x y)` in a `(pts …)` child, also following `(arc (start)(mid)(end))` items,
/// which are flattened.
pub fn pts(node: &Node) -> Vec<Point> {
    let Some(pts) = node.child("pts") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in pts.lists() {
        if item.is("xy") {
            out.push(xy_at(item, 0));
        } else if item.is("arc") {
            let (Some(s), Some(m), Some(e)) =
                (point(item, "start"), point(item, "mid"), point(item, "end"))
            else {
                continue;
            };
            match Shape::arc_through(s, m, e) {
                Shape::Arc {
                    center,
                    radius,
                    start_angle,
                    sweep,
                } => {
                    out.extend(ecad_model::outline::arc_points(
                        center,
                        radius,
                        start_angle,
                        sweep,
                        2000.0,
                    ));
                }
                _ => out.extend([s, e]),
            }
        }
    }
    out
}

/// Reads a KiCad color `(color r g b a)` with alpha in `[0, 1]`. All zeros means "default".
pub fn color(node: &Node) -> Option<Color> {
    let c = node.child("color")?;
    let r = c.arg_f64(0)?;
    let g = c.arg_f64(1)?;
    let b = c.arg_f64(2)?;
    let a = c.arg_f64(3).unwrap_or(1.0);
    if r == 0.0 && g == 0.0 && b == 0.0 && a == 0.0 {
        return None;
    }
    Some(Color::rgba(
        r as u8,
        g as u8,
        b as u8,
        (a * 255.0).round() as u8,
    ))
}

/// Reads a `(stroke (width) (type) (color))` child, or a legacy `(width w)`.
pub fn stroke(node: &Node) -> Stroke {
    let Some(s) = node.child("stroke") else {
        return Stroke {
            width: length(node, "width").unwrap_or(0),
            ..Stroke::default()
        };
    };
    let dash = match s.value("type") {
        Some("dash") => Dash::Dash,
        Some("dot") => Dash::Dot,
        Some("dash_dot") => Dash::DashDot,
        Some("dash_dot_dot") => Dash::DashDotDot,
        _ => Dash::Solid,
    };
    Stroke {
        width: length(s, "width").unwrap_or(0),
        color: color(s),
        dash,
    }
}

/// Reads a schematic `(fill (type …) (color …))`.
pub fn sch_fill(node: &Node) -> Fill {
    let Some(f) = node.child("fill") else {
        return Fill::None;
    };
    match f.value("type") {
        Some("outline") => Fill::Outline,
        Some("background") => Fill::Background,
        Some("color") => color(f).map_or(Fill::Outline, Fill::Color),
        _ => Fill::None,
    }
}

/// Reads a board `(fill yes|solid|no|none)`.
pub fn pcb_filled(node: &Node) -> bool {
    matches!(node.value("fill"), Some("yes" | "solid"))
        || node
            .child("fill")
            .is_some_and(|f| f.value("type").is_some_and(|t| t != "none"))
}

/// Reads `(effects (font (face) (size h w) (thickness) (bold) (italic) (color)) (justify …)
/// (hide))` into a text style and visibility.
pub fn effects(node: &Node) -> (TextStyle, bool) {
    let mut style = TextStyle {
        height: mm(1.27),
        width: mm(1.27),
        h_align: HAlign::Center,
        v_align: VAlign::Middle,
        ..TextStyle::default()
    };
    let mut visible = !node.flag("hide");
    let Some(e) = node.child("effects") else {
        return (style, visible);
    };
    if let Some(font) = e.child("font") {
        if let Some(size) = font.child("size") {
            style.height = mm(size.arg_f64(0).unwrap_or(1.27));
            style.width = mm(size.arg_f64(1).unwrap_or(1.27));
        }
        style.thickness = length(font, "thickness").unwrap_or(0);
        style.bold = font.flag("bold");
        style.italic = font.flag("italic");
        style.font = font.value("face").map(str::to_owned);
        style.color = color(font);
    }
    if let Some(j) = e.child("justify") {
        if j.has_atom("left") {
            style.h_align = HAlign::Left;
        } else if j.has_atom("right") {
            style.h_align = HAlign::Right;
        }
        if j.has_atom("top") {
            style.v_align = VAlign::Top;
        } else if j.has_atom("bottom") {
            style.v_align = VAlign::Bottom;
        }
        style.mirrored = j.has_atom("mirror");
    }
    if e.flag("hide") {
        visible = false;
    }
    (style, visible)
}

/// Builds a [`Text`] from a node with `(at)` and `(effects)`.
pub fn text(node: &Node, content: &str) -> Text {
    let (position, rotation) = at(node);
    let (style, visible) = effects(node);
    Text {
        text: unescape_text(content),
        position,
        rotation,
        style,
        visible,
    }
}

/// KiCad escapes some characters in names as `{slash}`, `{dblquote}` and so on.
pub fn unescape_text(s: &str) -> String {
    if !s.contains('{') {
        return s.to_owned();
    }
    s.replace("{slash}", "/")
        .replace("{backslash}", "\\")
        .replace("{dblquote}", "\"")
        .replace("{quote}", "'")
        .replace("{lt}", "<")
        .replace("{gt}", ">")
        .replace("{colon}", ":")
        .replace("{space}", " ")
        .replace("{tab}", "\t")
        .replace("{return}", "\n")
        .replace("{brace}", "{")
}

/// Maps KiCad layer names onto model layers. The copper layer count decides which `In*.Cu`
/// names exist.
#[derive(Debug, Clone, Copy)]
pub struct LayerMap {
    /// Number of copper layers on the board.
    pub copper_count: u8,
}

impl LayerMap {
    /// Maps one canonical layer name, such as `F.Cu`, `In2.Cu` or `B.SilkS`.
    pub fn layer(&self, name: &str) -> Option<Layer> {
        use Side::{Bottom, Top};
        let l = match name {
            "F.Cu" => Layer::TOP_COPPER,
            "B.Cu" => Layer::BOTTOM_COPPER,
            "F.SilkS" | "F.Silkscreen" => Layer::Silkscreen(Top),
            "B.SilkS" | "B.Silkscreen" => Layer::Silkscreen(Bottom),
            "F.Mask" => Layer::SolderMask(Top),
            "B.Mask" => Layer::SolderMask(Bottom),
            "F.Paste" => Layer::SolderPaste(Top),
            "B.Paste" => Layer::SolderPaste(Bottom),
            "F.Adhes" | "F.Adhesive" => Layer::Adhesive(Top),
            "B.Adhes" | "B.Adhesive" => Layer::Adhesive(Bottom),
            "F.CrtYd" | "F.Courtyard" => Layer::Courtyard(Top),
            "B.CrtYd" | "B.Courtyard" => Layer::Courtyard(Bottom),
            "F.Fab" => Layer::Fabrication(Top),
            "B.Fab" => Layer::Fabrication(Bottom),
            "Edge.Cuts" => Layer::BoardOutline,
            "Margin" => Layer::Mechanical(0),
            "Dwgs.User" | "User.Drawings" => Layer::User(0),
            "Cmts.User" | "User.Comments" => Layer::User(1),
            "Eco1.User" | "User.Eco1" => Layer::User(2),
            "Eco2.User" | "User.Eco2" => Layer::User(3),
            _ => {
                if let Some(n) = name.strip_prefix("In").and_then(|r| r.strip_suffix(".Cu")) {
                    let n: u8 = n.parse().ok()?;
                    if n == 0 || n + 1 >= self.copper_count.max(2) {
                        return None;
                    }
                    Layer::Copper(n)
                } else {
                    Layer::Mechanical(name.strip_prefix("User.")?.parse::<u8>().ok()?)
                }
            }
        };
        Some(l)
    }

    /// Expands wildcard names used by pads: `*.Cu`, `F&B.Cu`, `*.Mask`, `*.Paste`, `*.SilkS`.
    pub fn expand(&self, name: &str) -> Vec<Layer> {
        if let Some(kind) = name
            .strip_prefix("*.")
            .or_else(|| name.strip_prefix("F&B."))
        {
            let all_copper = name.starts_with('*') && kind == "Cu";
            if all_copper {
                let mut v = vec![Layer::TOP_COPPER, Layer::BOTTOM_COPPER];
                v.extend((1..self.copper_count.saturating_sub(1)).map(Layer::Copper));
                return v;
            }
            return [format!("F.{kind}"), format!("B.{kind}")]
                .iter()
                .filter_map(|n| self.layer(n))
                .collect();
        }
        self.layer(name).into_iter().collect()
    }
}

/// A footprint placement used to move footprint-local items onto the board.
#[derive(Debug, Clone, Copy, Default)]
pub struct Placement {
    /// Footprint origin on the board.
    pub origin: Point,
    /// Footprint rotation, degrees counter-clockwise.
    pub rotation: f64,
}

impl Placement {
    /// Moves a footprint-local point onto the board.
    pub fn apply(&self, p: Point) -> Point {
        p.rotated(Point::ZERO, self.rotation) + self.origin
    }

    /// Moves a footprint-local shape onto the board.
    pub fn shape(&self, shape: &Shape) -> Shape {
        transform_shape(shape, |p| self.apply(p), self.rotation, false)
    }
}

/// Applies a point mapping to every point of a shape. `rotation` is added to arc and ellipse
/// angles; `mirrored` says whether the mapping flips handedness, which reverses arc sweeps.
pub fn transform_shape(
    shape: &Shape,
    f: impl Fn(Point) -> Point,
    rotation: f64,
    mirrored: bool,
) -> Shape {
    // A thin generic shell: the body is compiled once, not once per caller's closure.
    transform_shape_dyn(shape, &f, rotation, mirrored)
}

fn transform_shape_dyn(
    shape: &Shape,
    f: &dyn Fn(Point) -> Point,
    rotation: f64,
    mirrored: bool,
) -> Shape {
    match shape {
        Shape::Line { start, end } => Shape::Line {
            start: f(*start),
            end: f(*end),
        },
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            // Map the start point and derive the new start angle from it.
            let (s, c) = start_angle.to_radians().sin_cos();
            let start = Point::from_f64(
                center.x as f64 + *radius as f64 * c,
                center.y as f64 + *radius as f64 * s,
            );
            let new_center = f(*center);
            let new_start = f(start);
            Shape::Arc {
                center: new_center,
                radius: *radius,
                start_angle: new_start.angle_from(new_center),
                sweep: if mirrored { -sweep } else { *sweep },
            }
        }
        Shape::Circle { center, radius } => Shape::Circle {
            center: f(*center),
            radius: *radius,
        },
        Shape::Ellipse {
            center,
            radius_x,
            radius_y,
            rotation: r,
        } => Shape::Ellipse {
            center: f(*center),
            radius_x: *radius_x,
            radius_y: *radius_y,
            rotation: if mirrored { rotation - r } else { r + rotation },
        },
        Shape::Rect {
            min,
            max,
            corner_radius,
        } => {
            let a = f(*min);
            let b = f(*max);
            let c = f(Point::new(max.x, min.y));
            let d = f(Point::new(min.x, max.y));
            let axis_aligned = (rotation.rem_euclid(90.0)).abs() < 1e-9;
            if axis_aligned {
                Shape::Rect {
                    min: Point::new(a.x.min(b.x), a.y.min(b.y)),
                    max: Point::new(a.x.max(b.x), a.y.max(b.y)),
                    corner_radius: *corner_radius,
                }
            } else {
                Shape::Polygon(ecad_model::geometry::Polygon::simple(
                    ecad_model::geometry::Contour::from_points(&[a, c, b, d]),
                ))
            }
        }
        Shape::Polyline { points } => Shape::Polyline {
            points: points.iter().map(|p| f(*p)).collect(),
        },
        Shape::Polygon(poly) => {
            let map_contour = |c: &ecad_model::geometry::Contour| ecad_model::geometry::Contour {
                start: f(c.start),
                segments: c
                    .segments
                    .iter()
                    .map(|s| match *s {
                        ecad_model::geometry::PathSegment::Line { to } => {
                            ecad_model::geometry::PathSegment::Line { to: f(to) }
                        }
                        ecad_model::geometry::PathSegment::Arc { center, to, sweep } => {
                            ecad_model::geometry::PathSegment::Arc {
                                center: f(center),
                                to: f(to),
                                sweep: if mirrored { -sweep } else { sweep },
                            }
                        }
                    })
                    .collect(),
            };
            Shape::Polygon(ecad_model::geometry::Polygon {
                outline: map_contour(&poly.outline),
                holes: poly.holes.iter().map(map_contour).collect(),
            })
        }
        Shape::Bezier { points } => Shape::Bezier {
            points: points.map(f),
        },
    }
}

/// Reads the shape of a `gr_*`, `fp_*` or schematic drawing node, in its own frame.
pub fn shape(node: &Node) -> Option<Shape> {
    let head = node.head()?;
    let kind = head.split_once('_').map_or(head, |(_, k)| k);
    match kind {
        "line" | "segment" => Some(Shape::Line {
            start: point(node, "start")?,
            end: point(node, "end")?,
        }),
        "arc" => {
            let start = point(node, "start")?;
            let end = point(node, "end")?;
            if let Some(mid) = point(node, "mid") {
                return Some(Shape::arc_through(start, mid, end));
            }
            // KiCad 5: (start center) (end start-point) (angle sweep), Y-down sweep is clockwise.
            let center = start;
            let from = end;
            let sweep = -node.number("angle").unwrap_or(90.0);
            let radius = from.distance(center).round() as Coord;
            Some(Shape::Arc {
                center,
                radius,
                start_angle: from.angle_from(center),
                sweep,
            })
        }
        "circle" => {
            let center = point(node, "center")?;
            let radius = match point(node, "end") {
                Some(end) => end.distance(center).round() as Coord,
                None => length(node, "radius")?,
            };
            Some(Shape::Circle { center, radius })
        }
        "rect" | "rectangle" => {
            let a = point(node, "start")?;
            let b = point(node, "end")?;
            Some(Shape::Rect {
                min: Point::new(a.x.min(b.x), a.y.min(b.y)),
                max: Point::new(a.x.max(b.x), a.y.max(b.y)),
                corner_radius: length(node, "radius").unwrap_or(0),
            })
        }
        "poly" | "polygon" => {
            let p = pts(node);
            (p.len() >= 2).then(|| {
                Shape::Polygon(ecad_model::geometry::Polygon::simple(
                    ecad_model::geometry::Contour::from_points(&p),
                ))
            })
        }
        "polyline" => {
            let p = pts(node);
            if p.len() >= 3 && p.first() == p.last() {
                return Some(Shape::Polygon(ecad_model::geometry::Polygon::simple(
                    ecad_model::geometry::Contour::from_points(&p[..p.len() - 1]),
                )));
            }
            (p.len() >= 2).then_some(Shape::Polyline { points: p })
        }
        "curve" | "bezier" => {
            let p = pts(node);
            (p.len() == 4).then(|| Shape::Bezier {
                points: [p[0], p[1], p[2], p[3]],
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sexpr::parse;

    #[test]
    fn layer_names() {
        let m = LayerMap { copper_count: 4 };
        assert_eq!(m.layer("In1.Cu"), Some(Layer::Copper(1)));
        assert_eq!(m.layer("In3.Cu"), None);
        assert_eq!(m.expand("*.Cu").len(), 4);
        assert_eq!(
            m.expand("*.Mask"),
            vec![
                Layer::SolderMask(Side::Top),
                Layer::SolderMask(Side::Bottom)
            ]
        );
    }

    #[test]
    fn y_is_flipped() {
        let n = parse("(gr_line (start 1 2) (end 3 4))").unwrap();
        let Some(Shape::Line { start, .. }) = shape(&n) else {
            panic!()
        };
        assert_eq!(start, Point::from_mm(1.0, -2.0));
    }

    #[test]
    fn placement_rotates_ccw() {
        let p = Placement {
            origin: Point::from_mm(10.0, 0.0),
            rotation: 90.0,
        };
        assert_eq!(p.apply(Point::from_mm(1.0, 0.0)), Point::from_mm(10.0, 1.0));
    }
}
