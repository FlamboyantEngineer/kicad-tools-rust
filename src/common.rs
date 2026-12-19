//! Pieces shared by the board and schematic readers: units, layers, strokes, fills and text.

use ecad_model::geometry::{
    Color, Coord, Dash, Fill, HAlign, Point, Shape, Stroke, Text, TextStyle, VAlign, mm,
};
use ecad_model::layer::{Layer, Side};

use crate::sexpr::Node;
use std::collections::BTreeMap;

/// Reads `(at x y [angle])`-style coordinates at argument `first`, flipping Y into the model's
/// Y-up frame.
pub fn xy_at(node: &Node, first: usize) -> Point {
    let x = node.arg_f64(first).unwrap_or(0.0);
    let y = node.arg_f64(first + 1).unwrap_or(0.0);
    Point::new(board_mm(x), -board_mm(y))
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
    node.number(name).map(board_mm)
}

/// Millimetres to nanometres, clamped to ±2.147 m as KiCad clamps board units, so that later
/// sums and negations cannot overflow.
pub fn board_mm(value: f64) -> Coord {
    const LIMIT_MM: f64 = 2_147.483_637;
    mm(value.clamp(-LIMIT_MM, LIMIT_MM))
}

/// The ±2.147 m board limit of [`board_mm`], in nanometres.
const BOARD_LIMIT: Coord = 2_147_483_637;

/// A coordinate clamped to the board limit of [`board_mm`].
pub fn board_coord(value: Coord) -> Coord {
    value.clamp(-BOARD_LIMIT, BOARD_LIMIT)
}

/// Smallest and largest footprint scale factor accepted; a scaled board-limited length then
/// stays far inside the coordinate range.
pub const SCALE_RANGE: (f64, f64) = (1e-3, 1e3);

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
        ..Stroke::default()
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

/// Reads a board `(fill …)` token: `yes`, `solid` and the hatch fills are filled, `no` and
/// `none` are not. `None` when the node has no `fill`.
pub fn pcb_fill(node: &Node) -> Option<bool> {
    let f = node.child("fill")?;
    let value = f.arg_str(0).or_else(|| f.value("type"))?;
    Some(!matches!(value, "no" | "none"))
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
            // Clamped to the board limit and made non-negative: a huge or negative size would
            // otherwise overflow text extents later.
            style.height = board_mm(size.arg_f64(0).unwrap_or(1.27)).abs();
            style.width = board_mm(size.arg_f64(1).unwrap_or(1.27)).abs();
        }
        style.thickness = length(font, "thickness").unwrap_or(0).max(0);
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
#[derive(Debug, Clone, Default)]
pub struct LayerMap {
    /// Number of copper layers on the board.
    pub copper_count: u8,
    /// Names the file's layer table gives its copper layers (KiCad 5 allowed renaming them),
    /// checked before the canonical names.
    pub aliases: Vec<(String, Layer)>,
}

impl LayerMap {
    /// A map of the canonical names for a board with `copper_count` copper layers.
    pub fn new(copper_count: u8) -> Self {
        Self {
            copper_count,
            aliases: Vec::new(),
        }
    }

    /// Maps one layer name, such as `F.Cu`, `In2.Cu`, `B.SilkS` or a renamed copper layer.
    pub fn layer(&self, name: &str) -> Option<Layer> {
        use Side::{Bottom, Top};
        if let Some((_, layer)) = self.aliases.iter().find(|(n, _)| n == name) {
            return Some(*layer);
        }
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
                    if n == 0 || u16::from(n) + 1 >= u16::from(self.copper_count.max(2)) {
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

    /// Expands wildcard names used by pads: `*.Cu`, `*In.Cu`, `F&B.Cu`, `*.Mask`, `*.Paste`,
    /// `*.SilkS`, and the first format's `Inner{i}.Cu` (numbered from the bottom).
    pub fn expand(&self, name: &str) -> Vec<Layer> {
        if name == "*In.Cu" {
            return (1..self.copper_count.saturating_sub(1))
                .map(Layer::Copper)
                .collect();
        }
        if let Some(i) = name
            .strip_prefix("Inner")
            .and_then(|r| r.strip_suffix(".Cu"))
            .and_then(|i| i.parse::<u8>().ok())
            .filter(|i| (1..=14).contains(i))
        {
            // Inner{i} is In{15 - i}.Cu in today's numbering.
            return self
                .layer(&format!("In{}.Cu", 15 - i))
                .into_iter()
                .collect();
        }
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

/// A footprint placement used to move footprint-local items onto the board: scale (in the
/// footprint's own axes), then rotate, then translate, as KiCad's footprint transform does.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    /// Footprint origin on the board.
    pub origin: Point,
    /// Footprint rotation, degrees counter-clockwise.
    pub rotation: f64,
    /// Footprint scale along its own X and Y axes, both positive; `[1.0, 1.0]` when unscaled.
    pub scale: [f64; 2],
}

impl Default for Placement {
    fn default() -> Self {
        Self::new(Point::ZERO, 0.0)
    }
}

impl Placement {
    /// An unscaled placement.
    pub fn new(origin: Point, rotation: f64) -> Self {
        Self {
            origin,
            rotation,
            scale: [1.0, 1.0],
        }
    }

    /// Whether the placement scales.
    pub fn is_scaled(&self) -> bool {
        self.scale.iter().any(|s| (s - 1.0).abs() > 1e-12)
    }

    /// Moves a footprint-local point onto the board.
    pub fn apply(&self, p: Point) -> Point {
        let [sx, sy] = self.scale;
        let p = if self.is_scaled() {
            Point::from_f64(p.x as f64 * sx, p.y as f64 * sy)
        } else {
            p
        };
        let p = p.rotated(Point::ZERO, self.rotation) + self.origin;
        Point::new(board_coord(p.x), board_coord(p.y))
    }

    /// Moves a footprint-local shape onto the board. A non-uniform scale turns circles into
    /// ellipses and arcs into polylines within the outline tolerance.
    pub fn shape(&self, shape: &Shape) -> Shape {
        let turn = |p: Point| p.rotated(Point::ZERO, self.rotation) + self.origin;
        if self.is_scaled() {
            let [sx, sy] = self.scale;
            let tolerance = ecad_model::outline::DEFAULT_TOLERANCE as f64;
            shape
                .scaled(sx, sy, tolerance)
                .mapped(turn, self.rotation, false)
        } else {
            shape.mapped(turn, self.rotation, false)
        }
    }

    /// The factor for lengths that have no direction (stroke widths, text thickness, round
    /// pads and holes): the mean of the two scales.
    pub fn linear(&self) -> f64 {
        f64::midpoint(self.scale[0], self.scale[1])
    }

    /// The scale along the X and Y axes of a child turned `relative` degrees against the
    /// footprint (the diagonal of the scale seen in the child's frame).
    pub fn local_scale(&self, relative: f64) -> (f64, f64) {
        let [sx, sy] = self.scale;
        let (s, c) = relative.to_radians().sin_cos();
        (sx * c * c + sy * s * s, sx * s * s + sy * c * c)
    }
}

/// A length times a factor, rounded and clamped to the board limit.
pub fn scale_length(length: Coord, factor: f64) -> Coord {
    board_coord((length as f64 * factor).round() as Coord)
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

/// Longest text that text-variable expansion may produce; a longer result leaves the text as
/// written.
pub(crate) const MAX_EXPANDED_TEXT: usize = 1 << 20;

/// Expands `${NAME}` in `text`, innermost first, with `lookup`. Unknown names and `\${` stay as
/// written. `None` when nothing changed, or when the result would grow past
/// [`MAX_EXPANDED_TEXT`]: then the text stays as written and `too_large` is counted up.
pub(crate) fn expand_vars<'a>(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
    too_large: &mut usize,
) -> Option<String> {
    if !text.contains("${") {
        return None;
    }
    let mut current = std::borrow::Cow::Borrowed(text);
    for _ in 0..8 {
        let mut out = String::with_capacity(current.len().min(MAX_EXPANDED_TEXT));
        let mut append = |piece: &str| {
            if piece.len() > MAX_EXPANDED_TEXT - out.len() {
                *too_large += 1;
                return None;
            }
            out.push_str(piece);
            Some(())
        };
        let mut changed = false;
        let mut rest = current.as_ref();
        while let Some(i) = rest.find("${") {
            append(&rest[..i])?;
            let escaped = rest[..i].ends_with('\\');
            let after = &rest[i + 2..];
            // Stop at an inner variable. Repeated openers must not rescan the whole suffix.
            let value = after
                .match_indices(['$', '}'])
                .find(|(j, c)| *c == "}" || after[*j..].starts_with("${"))
                .filter(|(_, c)| !escaped && *c == "}")
                .and_then(|(j, _)| lookup(&after[..j]).map(|v| (j, v)));
            if let Some((j, v)) = value {
                append(v)?;
                changed = true;
                rest = &after[j + 1..];
            } else {
                append("${")?;
                rest = after;
            }
        }
        append(rest)?;
        if !changed || out == current {
            break;
        }
        current = std::borrow::Cow::Owned(out);
    }
    (current != text).then(|| current.into_owned())
}

/// Reads a `(title_block …)` into canonical keys: `title`, `revision` (KiCad writes `rev`),
/// `date`, `company` and `comment<N>`.
pub(crate) fn title_block(tb: &Node) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for f in tb.lists() {
        match f.head() {
            Some("comment") => {
                if let (Some(n), Some(v)) = (f.arg_str(0), f.arg_str(1)) {
                    out.insert(format!("comment{n}"), v.to_owned());
                }
            }
            Some(k) => {
                if let Some(v) = f.arg_str(0) {
                    let k = if k == "rev" { "revision" } else { k };
                    out.insert(k.to_owned(), v.to_owned());
                }
            }
            None => {}
        }
    }
    out
}

/// The title block variables: `${TITLE}`, `${REVISION}`, `${ISSUE_DATE}`, `${COMPANY}` and
/// `${COMMENT<N>}`. `None` for other names and for fields the title block leaves out.
pub(crate) fn title_block_var<'a>(tb: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    let key = match name {
        "TITLE" => "title",
        "REVISION" => "revision",
        "ISSUE_DATE" => "date",
        "COMPANY" => "company",
        _ => {
            let n = name.strip_prefix("COMMENT")?;
            n.parse::<u8>().ok()?;
            return tb.get(&format!("comment{n}")).map(String::as_str);
        }
    };
    tb.get(key).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sexpr::parse;

    #[test]
    fn layer_names() {
        let m = LayerMap::new(4);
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
    fn board_limit_matches_board_mm() {
        assert_eq!(board_mm(1e9), BOARD_LIMIT);
        assert_eq!(board_mm(-1e300), -BOARD_LIMIT);
        assert_eq!(board_coord(i64::MAX), BOARD_LIMIT);
    }

    #[test]
    fn font_sizes_are_clamped() {
        let n = parse("(t (effects (font (size 1e300 -2) (thickness -1))))").unwrap();
        let (style, _) = effects(&n);
        assert_eq!(style.height, BOARD_LIMIT);
        assert_eq!(style.width, mm(2.0));
        assert_eq!(style.thickness, 0);
    }

    #[test]
    fn placement_rotates_ccw() {
        let p = Placement::new(Point::from_mm(10.0, 0.0), 90.0);
        assert_eq!(p.apply(Point::from_mm(1.0, 0.0)), Point::from_mm(10.0, 1.0));
    }
}
