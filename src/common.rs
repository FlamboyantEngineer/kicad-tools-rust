//! Pieces shared by the board and schematic readers: units, layers, strokes, fills and text.
//!
//! The functions take a [`Node`] of the file and return a value of [`ecad_model`]: millimetres
//! become nanometres and Y points up. [`LayerMap`] turns layer names into [`Layer`]s, and
//! [`Placement`] moves the items of a footprint to their place on the board.

use ecad_model::Diagnostic;
use ecad_model::geometry::{
    Color, Coord, Dash, Fill, HAlign, LineEnding, LineEndingStyle, Point, Shape, Stroke, Text,
    TextStyle, VAlign, mm,
};
use ecad_model::layer::{Layer, Side};

use crate::sexpr::Node;
use std::collections::BTreeMap;

/// Reads `(at x y [angle])`-style coordinates at argument `first`, flipping Y into the model's
/// Y-up frame.
pub fn xy_at(node: &Node, first: usize) -> Point {
    let x = node.arg_f64(first).unwrap_or(0.0);
    let y = node.arg_f64(first.saturating_add(1)).unwrap_or(0.0);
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

/// [`pts`] with only the start, middle and end of each arc.
pub(crate) fn coarse_pts(node: &Node) -> Vec<Point> {
    let items = node.child("pts").into_iter().flat_map(Node::lists);
    items
        .flat_map(|item| {
            let arc = item.is("arc");
            let ends = ["start", "mid", "end"].map(|p| point(item, p).filter(|_| arc));
            let xy = item.is("xy").then(|| xy_at(item, 0));
            ends.into_iter().flatten().chain(xy)
        })
        .collect()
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

/// Reads one KiCad 11 line ending, `(start_shape arrow (length l) (width w) (stroke (width s)
/// …))` (also accepting `(type arrow)` for the style). `None` for `none`, an unknown style, or
/// no such child.
pub fn line_ending(node: &Node, name: &str) -> Option<LineEnding> {
    let e = node.child(name)?;
    let style = match e.arg_str(0).or_else(|| e.value("type"))? {
        "arrow" => LineEndingStyle::Arrow,
        "arrow_open" | "open_arrow" => LineEndingStyle::OpenArrow,
        "circle" => LineEndingStyle::Circle,
        "square" => LineEndingStyle::Square,
        _ => return None,
    };
    Some(LineEnding {
        style,
        length: length(e, "length").unwrap_or(0).max(0),
        width: length(e, "width").unwrap_or(0).max(0),
        stroke_width: e
            .child("stroke")
            .and_then(|s| length(s, "width"))
            .unwrap_or(0)
            .max(0),
    })
}

/// Sets the line endings (`start_shape`, `end_shape`) of an open shape on its stroke. With
/// `reversed`, the shape runs the other way in the model than in the file, so the endings
/// swap ends.
pub fn line_endings(node: &Node, stroke: &mut Stroke, reversed: bool) {
    let (mut start, mut end) = (
        line_ending(node, "start_shape"),
        line_ending(node, "end_shape"),
    );
    if reversed {
        std::mem::swap(&mut start, &mut end);
    }
    stroke.start_ending = start;
    stroke.end_ending = end;
}

/// Which lines of a `table` are drawn. A setting that is absent draws them.
pub(crate) struct TableLines {
    /// The border around the table.
    pub(crate) external: bool,
    /// The line below the first row.
    pub(crate) header: bool,
    /// The lines between rows.
    pub(crate) rows: bool,
    /// The lines between columns.
    pub(crate) cols: bool,
}

pub(crate) fn table_lines(table: &Node) -> TableLines {
    let drawn = |group: &str, key: &str| {
        table
            .child(group)
            .and_then(|g| g.child(key))
            .is_none_or(|c| !matches!(c.arg_str(0), Some("no" | "false")))
    };
    TableLines {
        external: drawn("border", "external"),
        header: drawn("border", "header"),
        rows: drawn("separators", "rows"),
        cols: drawn("separators", "cols"),
    }
}

/// The cells of a `table` that are drawn: all but those a neighbour's span covers.
pub(crate) fn table_cells<'a, 't>(table: &'a Node<'t>) -> impl Iterator<Item = &'a Node<'t>> {
    let cells = table.child("cells").into_iter();
    cells.flat_map(|c| c.children("table_cell")).filter(|cell| {
        !cell.child("span").is_some_and(|s| {
            s.arg_f64(0).is_some_and(|c| c < 1.0) || s.arg_f64(1).is_some_and(|r| r < 1.0)
        })
    })
}

/// The lowest and highest corner around `cells`, each a lowest and a highest corner itself.
pub(crate) fn extent(cells: &[(Point, Point)]) -> Option<(Point, Point)> {
    cells.iter().copied().reduce(|(low, high), (min, max)| {
        (
            Point::new(low.x.min(min.x), low.y.min(min.y)),
            Point::new(high.x.max(max.x), high.y.max(max.y)),
        )
    })
}

/// Whether a shape is open, so that line endings apply to it.
pub fn is_open(shape: &Shape) -> bool {
    matches!(
        shape,
        Shape::Line { .. } | Shape::Arc { .. } | Shape::Polyline { .. } | Shape::Bezier { .. }
    )
}

/// Points along a KiCad elliptical arc: the point at parameter `t` is
/// `centre + R(rotation)·(major·cos t, minor·sin t)` in the file's Y-down frame, from
/// `start` to `end` degrees (an end before the start wraps once; a difference of a whole turn or
/// more is one whole turn). `centre` is the model point of the centre and `y_sign` maps a file-frame offset onto
/// it: `-1.0` where the model frame is the file's flipped (boards, sheets), `1.0` in a parsed
/// library-symbol frame (which [`xy_at`] already flipped, and the symbol transform flips back).
pub fn ellipse_arc_points(
    centre: Point,
    (major, minor): (Coord, Coord),
    rotation: f64,
    (start, end): (f64, f64),
    y_sign: f64,
) -> Vec<Point> {
    // A whole turn or more is a whole turn, an end before the
    // start wraps once. No loop: a hostile angle such as 1e20 must not hang the reader.
    let d = end - start;
    let sweep = if !d.is_finite() || d.abs() >= 360.0 {
        360.0
    } else if d < 0.0 {
        d + 360.0
    } else {
        d
    };
    let start = start.rem_euclid(360.0);
    let (sin_r, cos_r) = rotation.to_radians().sin_cos();
    let (a, b) = (major as f64, minor as f64);
    // Chords within the outline tolerance of the larger radius (error ≈ r·dθ²/8), at least
    // one point per 5° and at most one per 0.1°.
    let tolerance = ecad_model::outline::DEFAULT_TOLERANCE as f64;
    let step = (8.0 * tolerance / a.max(b).max(1.0))
        .sqrt()
        .to_degrees()
        .clamp(0.1, 5.0);
    let steps = ((sweep / step).ceil() as usize).max(2);
    (0..=steps)
        .map(|i| {
            let t = (start + sweep * i as f64 / steps as f64).to_radians();
            let (st, ct) = t.sin_cos();
            let (x, y) = (a * ct, b * st);
            let (dx, dy) = (x * cos_r - y * sin_r, x * sin_r + y * cos_r);
            centre + Point::from_f64(dx, y_sign * dy)
        })
        .collect()
}

/// Rewrites the overbars of files before format 20210606 (`~CS~`) in the later notation
/// (`~{CS}`), by the rules of KT-MAP-4.5.
pub fn convert_overbars(old: &str) -> String {
    if old == "~" || old.contains("~{") {
        return old.to_owned();
    }
    // Doubled tildes are text and split first, from the left. Every tilde left in the parts
    // between them switches the overbar.
    let mut converted = String::with_capacity(old.len() + 4);
    let mut barred = false;
    for (doubled, part) in old.split("~~").enumerate() {
        if doubled > 0 {
            converted.push('~');
        }
        for (switches, run) in part.split('~').enumerate() {
            if switches > 0 {
                barred = !barred;
                converted.push_str(if barred { "~{" } else { "}" });
            }
            // An overbar that is on ends before the first space or closing bracket.
            match run.find([' ', ')', '}']).filter(|_| barred) {
                Some(end) => {
                    let (under, after) = run.split_at(end);
                    converted.extend([under, "}", after]);
                    barred = false;
                }
                None => converted.push_str(run),
            }
        }
    }
    if barred {
        converted.push('}');
    }
    converted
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

/// Reads a board `(fill …)` token: `yes` and `solid` are filled; `no`, `none` and the hatch
/// fills (`hatch`, `reverse_hatch`, `cross_hatch`, drawn as lines, see [`pcb_fill_token`]) are
/// not. `None` when the node has no `fill`.
pub fn pcb_fill(node: &Node) -> Option<bool> {
    let value = pcb_fill_token(node)?;
    Some(!matches!(
        value,
        "no" | "none" | "hatch" | "reverse_hatch" | "cross_hatch"
    ))
}

/// The board `(fill …)` token as written: `(fill yes)` or `(fill (type …))`.
pub fn pcb_fill_token<'a>(node: &'a Node) -> Option<&'a str> {
    let f = node.child("fill")?;
    f.arg_str(0).or_else(|| f.value("type"))
}

/// From this file version on (boards and schematics alike), the `thickness` of bold stroke-font
/// text is the base width, which KiCad draws [`BOLD_STROKE_MULTIPLIER`] times wider.
pub const BOLD_BASE_WIDTH_FROM: u64 = 20_260_826;

/// KiCad's pen multiplier for bold stroke-font text.
pub const BOLD_STROKE_MULTIPLIER: f64 = 1.6;

/// Reads `(effects (font (face) (size h w) (thickness) (line_spacing) (bold) (italic) (color))
/// (justify …) (hide))` into a text style and visibility, for a file of format `version`.
///
/// `thickness` becomes the pen KiCad draws: from
/// [`BOLD_BASE_WIDTH_FROM`] on, a bold stroke-font text stores its base width, drawn
/// [`BOLD_STROKE_MULTIPLIER`] times wider; older files store the drawn width. An explicit pen
/// is then clamped to a quarter of the smaller text size. 1 nm or less is "automatic": 0.
pub fn effects(node: &Node, version: u64) -> (TextStyle, bool) {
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
        if let Some(spacing) = font
            .number("line_spacing")
            .filter(|s| s.is_finite() && *s > 0.0)
        {
            style.line_spacing = spacing;
        }
        text_pen(&mut style, version);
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

/// Turns a written text `thickness` into the pen KiCad draws; see [`effects`]. A thickness of
/// 1 nm or less is "automatic", which the model writes as 0.
fn text_pen(style: &mut TextStyle, version: u64) {
    if style.thickness <= 1 {
        style.thickness = 0;
        return;
    }
    let stroke_font = style.font.as_deref().is_none_or(|f| f == "KiCad Font");
    if version >= BOLD_BASE_WIDTH_FROM && style.bold && stroke_font {
        style.thickness = (style.thickness as f64 * BOLD_STROKE_MULTIPLIER).round() as Coord;
    }
    let size = style.height.min(style.width);
    style.thickness = style
        .thickness
        .min((size as f64 * 0.25).round() as Coord)
        .max(0);
}

/// The `thickness` a file of format `version` stores for the pen of `style`; undoes
/// [`text_pen`].
pub(crate) fn stored_pen(style: &TextStyle, version: u32) -> Coord {
    let stroke_font = style.font.as_deref().is_none_or(|f| f == "KiCad Font");
    if u64::from(version) >= BOLD_BASE_WIDTH_FROM
        && style.bold
        && stroke_font
        && style.thickness > 1
    {
        (style.thickness as f64 / BOLD_STROKE_MULTIPLIER).round() as Coord
    } else {
        style.thickness
    }
}

/// Builds a [`Text`] from a node with `(at)` and `(effects)`, for a file of format `version`.
pub fn text(node: &Node, content: &str, version: u64) -> Text {
    let (position, rotation) = at(node);
    let (style, visible) = effects(node, version);
    Text {
        text: unescape_text(content),
        position,
        rotation,
        style,
        visible,
    }
}

/// The escapes of [`unescape_text`] and their characters.
const ESCAPES: [(&str, char); 11] = [
    ("{slash}", '/'),
    ("{backslash}", '\\'),
    ("{dblquote}", '"'),
    ("{quote}", '\''),
    ("{lt}", '<'),
    ("{gt}", '>'),
    ("{colon}", ':'),
    ("{space}", ' '),
    ("{tab}", '\t'),
    ("{return}", '\n'),
    ("{brace}", '{'),
];

/// KiCad escapes some characters in names as `{slash}`, `{dblquote}` and so on. After a `$` the
/// same letters are a text variable, `${slash}`, and stay as written.
pub fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let (before, at) = rest.split_at(i);
        out.push_str(before);
        if let Some((name, c)) = ESCAPES.iter().find(|(name, _)| at.starts_with(name)) {
            if before.ends_with('$') {
                out.push_str(name);
            } else {
                out.push(*c);
            }
            rest = &at[name.len()..];
        } else {
            out.push('{');
            rest = &at[1..];
        }
    }
    out.push_str(rest);
    out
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
                if let Some(n) = inner_number(name) {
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

/// KiCad's name of a layer, the inverse of [`LayerMap::layer`]. Layers KiCad does not have go to
/// `Dwgs.User` (keep-outs and drill drawings) or to one of the 45 `User.N` layers.
pub fn layer_name(l: Layer) -> String {
    let side = |s: Side, name: &str| {
        let prefix = if s == Side::Top { 'F' } else { 'B' };
        format!("{prefix}.{name}")
    };
    match l {
        Layer::TOP_COPPER => "F.Cu".into(),
        Layer::BOTTOM_COPPER => "B.Cu".into(),
        Layer::Copper(n) => format!("In{n}.Cu"),
        Layer::Silkscreen(s) => side(s, "SilkS"),
        Layer::SolderMask(s) => side(s, "Mask"),
        Layer::SolderPaste(s) => side(s, "Paste"),
        Layer::Adhesive(s) => side(s, "Adhes"),
        Layer::Courtyard(s) => side(s, "CrtYd"),
        Layer::Fabrication(s) => side(s, "Fab"),
        Layer::BoardOutline => "Edge.Cuts".into(),
        Layer::Mechanical(0) => "Margin".into(),
        Layer::User(0) | Layer::KeepOut | Layer::Drill => "Dwgs.User".into(),
        Layer::User(1) => "Cmts.User".into(),
        Layer::User(2) => "Eco1.User".into(),
        Layer::User(3) => "Eco2.User".into(),
        Layer::Mechanical(n) | Layer::User(n) => format!("User.{}", n.min(45)),
    }
}

/// Number of an inner copper layer from the top. Early `Inner{i}.Cu`
/// numbering ran from the bottom of a 16-layer stack.
pub(crate) fn inner_number(name: &str) -> Option<u8> {
    let token = name.strip_suffix(".Cu")?;
    if let Some(i) = token.strip_prefix("Inner") {
        let i = i.parse::<u8>().ok()?;
        return (1..=14).contains(&i).then(|| 15 - i);
    }
    token.strip_prefix("In")?.parse().ok()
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

/// Work that expanding the text variables of one document may take: the bytes written in all
/// rounds of all texts, and [`LOOKUP_WORK`] for each variable. Real documents stay far below it. The
/// limits on the texts that are kept do not bound it: a text can grow to a megabyte on the way to
/// an empty result.
pub(crate) const MAX_EXPANSION_WORK: usize = 512 << 20;
/// Work of looking up one variable, in bytes written.
const LOOKUP_WORK: usize = 64;

/// What the expansion of text variables may still take in one document. Use one for all its texts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Expansion {
    /// What is left of [`MAX_EXPANSION_WORK`].
    work: usize,
    /// Texts that stay as written because of a limit.
    pub(crate) too_large: usize,
}

impl Default for Expansion {
    fn default() -> Self {
        Self {
            work: MAX_EXPANSION_WORK,
            too_large: 0,
        }
    }
}

/// Expands `${NAME}` in `text`, innermost first, with `lookup`. Unknown names and `\${` stay as
/// written. `None` when nothing changed, or when the result would grow past
/// [`MAX_EXPANDED_TEXT`] or the `expansion` of the document is used up: then the text stays as
/// written and is counted.
pub(crate) fn expand_vars<'a>(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<&'a str>,
    expansion: &mut Expansion,
) -> Option<String> {
    if !text.contains("${") {
        return None;
    }
    let mut current = std::borrow::Cow::Borrowed(text);
    for _ in 0..8 {
        let mut out = String::with_capacity(current.len().min(MAX_EXPANDED_TEXT));
        let mut append = |piece: &str, work: usize| {
            let left = expansion.work.checked_sub(piece.len() + work);
            if left.is_none() || piece.len() > MAX_EXPANDED_TEXT - out.len() {
                expansion.too_large += 1;
                return None;
            }
            expansion.work = left.unwrap_or(0);
            out.push_str(piece);
            Some(())
        };
        let mut changed = false;
        let mut rest = current.as_ref();
        while let Some(i) = rest.find("${") {
            append(&rest[..i], LOOKUP_WORK)?;
            let escaped = rest[..i].ends_with('\\');
            let after = &rest[i + 2..];
            // Stop at an inner variable. Repeated openers must not rescan the whole suffix.
            let value = after
                .match_indices(['$', '}'])
                .find(|(j, c)| *c == "}" || after[*j..].starts_with("${"))
                .filter(|(_, c)| !escaped && *c == "}")
                .and_then(|(j, _)| lookup(&after[..j]).map(|v| (j, v)));
            if let Some((j, v)) = value {
                append(v, 0)?;
                changed = true;
                rest = &after[j + 1..];
            } else {
                append("${", 0)?;
                rest = after;
            }
        }
        append(rest, 0)?;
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

/// The names KiCad gives the fields of every title block.
pub(crate) fn is_title_block_var(name: &str) -> bool {
    matches!(name, "TITLE" | "REVISION" | "ISSUE_DATE" | "COMPANY")
        || name
            .strip_prefix("COMMENT")
            .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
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

/// Most kinds of items of one diagnostic code that a document lists by name.
const MAX_NOTE_KINDS: usize = 8;

/// Turns the counted notes of a document, by code and kind, into one diagnostic for each kind.
/// The kinds are words of the file, so past [`MAX_NOTE_KINDS`] of one code the rest share one
/// diagnostic. Items with the code `skipped` were left out.
pub(crate) fn push_notes(
    notes: BTreeMap<(&'static str, String), usize>,
    skipped: &str,
    out: &mut Vec<Diagnostic>,
) {
    let mut listed: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut rest: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    for ((code, what), count) in notes {
        let kinds = listed.entry(code).or_default();
        *kinds += 1;
        if *kinds > MAX_NOTE_KINDS {
            let (kinds, items) = rest.entry(code).or_default();
            *kinds += 1;
            *items += count;
            continue;
        }
        let message = if code == skipped {
            format!("skipped {count} unsupported `{what}` item(s)")
        } else {
            format!("{what}: {count} item(s)")
        };
        out.push(Diagnostic::info(code, message));
    }
    for (code, (kinds, items)) in rest {
        let message = format!("and {kinds} more kinds: {items} item(s)");
        out.push(Diagnostic::info(code, message));
    }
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
        let (style, _) = effects(&n, u64::MAX);
        assert_eq!(style.height, BOARD_LIMIT);
        assert_eq!(style.width, mm(2.0));
        assert_eq!(style.thickness, 0);
    }

    /// K5-4 / S5-2 / D5-4: from 20260826 a bold stroke text stores its base width, drawn
    /// 1.6 times wider; every explicit pen is clamped to a quarter of the smaller size.
    #[test]
    fn bold_pen_is_multiplied_from_20260826_and_clamped() {
        let n = parse("(t (effects (font (size 2 2) (thickness 0.3) bold)))").unwrap();
        assert_eq!(effects(&n, 20_260_825).0.thickness, mm(0.3));
        assert_eq!(effects(&n, 20_260_826).0.thickness, mm(0.48));
        let small = parse("(t (effects (font (size 1 1) (thickness 0.3) bold)))").unwrap();
        assert_eq!(effects(&small, 20_261_130).0.thickness, mm(0.25));
        let face =
            parse("(t (effects (font (face \"Arial\") (size 2 2) (thickness 0.3) bold)))").unwrap();
        assert_eq!(effects(&face, 20_261_130).0.thickness, mm(0.3));
    }

    /// D5-7: `(line_spacing x)` is kept.
    #[test]
    fn line_spacing_is_read() {
        let n = parse("(t (effects (font (size 2 2) (line_spacing 2.5))))").unwrap();
        assert!((effects(&n, u64::MAX).0.line_spacing - 2.5).abs() < 1e-12);
        let n = parse("(t (effects (font (size 2 2))))").unwrap();
        assert!((effects(&n, u64::MAX).0.line_spacing - 1.0).abs() < 1e-12);
    }

    /// K5-5: overbars of old files.
    #[test]
    fn legacy_overbars_convert_like_kicad() {
        assert_eq!(convert_overbars("~CS~ x"), "~{CS} x");
        assert_eq!(convert_overbars("/~RESET~"), "/~{RESET}");
        assert_eq!(convert_overbars("~RESET"), "~{RESET}");
        assert_eq!(convert_overbars("~A B"), "~{A} B");
        assert_eq!(convert_overbars("a~~b"), "a~b");
        assert_eq!(convert_overbars("~"), "~");
        assert_eq!(convert_overbars("~{done}"), "~{done}");
    }

    /// K5-7: a huge start angle neither hangs nor loses the arc.
    #[test]
    fn ellipse_arcs_with_huge_angles_finish() {
        let pts = ellipse_arc_points(Point::ZERO, (mm(1.0), mm(1.0)), 0.0, (1e20, 0.0), -1.0);
        assert!(pts.len() > 2 && pts.len() < 10_000, "{}", pts.len());
        let quarter = ellipse_arc_points(Point::ZERO, (mm(2.0), mm(1.0)), 0.0, (0.0, 90.0), -1.0);
        assert_eq!(quarter.first(), Some(&Point::from_mm(2.0, 0.0)));
        assert_eq!(quarter.last(), Some(&Point::from_mm(0.0, -1.0)));
    }

    #[test]
    fn line_endings_are_read() {
        let n = parse(
            "(gr_line (start_shape arrow (length 1) (width 0.5) (stroke (width 0.1))) \
             (end_shape none))",
        )
        .unwrap();
        let mut s = Stroke::default();
        line_endings(&n, &mut s, false);
        let e = s.start_ending.unwrap();
        assert_eq!(e.style, LineEndingStyle::Arrow);
        assert_eq!(
            (e.length, e.width, e.stroke_width),
            (mm(1.0), mm(0.5), mm(0.1))
        );
        assert_eq!(s.end_ending, None);
        line_endings(&n, &mut s, true);
        assert!(s.start_ending.is_none() && s.end_ending.is_some());
    }

    /// DS8-14: "automatic" is 0 in the model, however the file writes it.
    #[test]
    fn an_automatic_pen_is_zero() {
        for thickness in ["0", "0.000001", "-1"] {
            let text = format!("(t (effects (font (size 1 1) (thickness {thickness}) bold)))");
            let n = parse(&text).unwrap();
            assert_eq!(effects(&n, 20_261_130).0.thickness, 0, "{thickness}");
        }
    }

    /// KC8-3: texts that end up empty or are refused cost as much as those that are kept.
    #[test]
    fn expanding_texts_has_a_budget_for_the_document() {
        /// Less than [`MAX_EXPANSION_WORK`], to be quick.
        const WORK: usize = 32 << 20;
        for last in ["", "0123456789abcdefg"] {
            // Four levels of 16: the first name stands for 65,536 of the last value.
            let values: Vec<String> = (1..=4)
                .map(|i| format!("${{V{i}}}").repeat(16))
                .chain([last.to_owned()])
                .collect();
            let lookups = std::cell::Cell::new(0usize);
            let lookup = |name: &str| {
                lookups.set(lookups.get() + 1);
                values
                    .get(name.strip_prefix('V')?.parse::<usize>().ok()?)
                    .map(String::as_str)
            };
            let mut expansion = Expansion {
                work: WORK,
                ..Expansion::default()
            };
            let kept = (0..100)
                .filter_map(|_| expand_vars("${V0}", &lookup, &mut expansion))
                .count();
            assert!(expansion.too_large > 80, "{last}: {expansion:?}");
            assert_eq!(kept + expansion.too_large, 100, "{last}");
            let most = WORK / LOOKUP_WORK + 100;
            assert!(lookups.get() <= most, "{last}: {}", lookups.get());
            // A text without variables is no loss.
            let before = expansion.too_large;
            assert_eq!(expand_vars("plain", &lookup, &mut expansion), None);
            assert_eq!(expansion.too_large, before);
        }
    }

    #[test]
    fn placement_rotates_ccw() {
        let p = Placement::new(Point::from_mm(10.0, 0.0), 90.0);
        assert_eq!(p.apply(Point::from_mm(1.0, 0.0)), Point::from_mm(10.0, 1.0));
    }
}
