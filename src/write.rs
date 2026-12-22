//! Writes KiCad files from the format-neutral model.
//!
//! [`footprint`] writes a `.kicad_mod` footprint from a board holding one component at the
//! origin, the shape [`crate::read_footprint`] reads: the component's pads, graphics and texts,
//! its fields and its 3D models. Coordinates are flipped back to KiCad's Y-down frame; angles
//! stay counter-clockwise as seen.
//!
//! [`symbol`] writes a library symbol as [`crate::read_symbol_library`] reads it;
//! [`crate::library`] puts it into a library.

mod embed;
pub(crate) mod patch;
mod symbol;

use std::fmt::Write as _;

pub use symbol::{SYMBOL_VERSION, symbol};

use ecad_model::board::{Board, Graphic, ModelSource, Pad, PadKind, PadShape, TextRole};
use ecad_model::geometry::{Coord, HAlign, PathSegment, Point, Shape, VAlign};
use ecad_model::layer::{Layer, Side};

/// The file format version written: KiCad 9.
pub const FOOTPRINT_VERSION: u32 = 20_241_229;

/// Why a footprint could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteError {
    /// The board holds no component.
    NoComponent,
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NoComponent => f.write_str("the board holds no component to write"),
        }
    }
}

impl std::error::Error for WriteError {}

/// A length in KiCad millimetres, shortest exact form.
fn mm(v: Coord) -> String {
    let s = format!("{:.6}", v as f64 / 1e6);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

fn num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

fn xy(p: Point) -> String {
    format!("{} {}", mm(p.x), mm(-p.y))
}

pub(crate) fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// KiCad's name of a footprint layer.
pub fn layer_name(l: Layer) -> String {
    let side = |s: Side, f: &str, b: &str| {
        if s == Side::Top {
            f.to_owned()
        } else {
            b.to_owned()
        }
    };
    match l {
        Layer::Copper(0) => "F.Cu".into(),
        Layer::Copper(u8::MAX) => "B.Cu".into(),
        Layer::Copper(n) => format!("In{n}.Cu"),
        Layer::Silkscreen(s) => side(s, "F.SilkS", "B.SilkS"),
        Layer::SolderMask(s) => side(s, "F.Mask", "B.Mask"),
        Layer::SolderPaste(s) => side(s, "F.Paste", "B.Paste"),
        Layer::Adhesive(s) => side(s, "F.Adhes", "B.Adhes"),
        Layer::Courtyard(s) => side(s, "F.CrtYd", "B.CrtYd"),
        Layer::Fabrication(s) => side(s, "F.Fab", "B.Fab"),
        Layer::BoardOutline => "Edge.Cuts".into(),
        Layer::Mechanical(n) | Layer::User(n) => format!("User.{}", n.clamp(1, 45)),
        Layer::KeepOut | Layer::Drill => "Dwgs.User".into(),
    }
}

/// Options of [`footprint`].
#[derive(Debug, Clone, Default)]
pub struct FootprintOptions {
    /// Keywords written to `(tags …)`; the component's `tags` property when empty.
    pub tags: Vec<String>,
    /// Paths written for the component's 3D models whose source is not a path (embedded or
    /// generated), in order; models without one are left out.
    pub model_paths: Vec<String>,
    /// Stores the data of embedded 3D models inside the footprint file, so it needs no model
    /// file beside it. Takes precedence over `model_paths` for those models.
    pub embed_models: bool,
}

/// Writes the first component of `board` as a `.kicad_mod` footprint.
///
/// # Errors
/// When the board has no component.
pub fn footprint(board: &Board, options: &FootprintOptions) -> Result<String, WriteError> {
    let comp = board.components.first().ok_or(WriteError::NoComponent)?;
    let mut o = String::new();
    let _ = writeln!(o, "(footprint {}", quote(&comp.footprint));
    let _ = writeln!(o, "\t(version {FOOTPRINT_VERSION})");
    o.push_str("\t(generator \"kicad-tools\")\n\t(generator_version \"0.1\")\n");
    let _ = writeln!(
        o,
        "\t(layer {})",
        quote(if comp.side == Side::Top {
            "F.Cu"
        } else {
            "B.Cu"
        })
    );
    if let Some(d) = comp.properties.get("description") {
        let _ = writeln!(o, "\t(descr {})", quote(d));
    }
    let tags = if options.tags.is_empty() {
        comp.properties.get("tags").cloned().unwrap_or_default()
    } else {
        options.tags.join(" ")
    };
    if !tags.is_empty() {
        let _ = writeln!(o, "\t(tags {})", quote(&tags));
    }
    // The component height is left out: its `height` token came with KiCad 10, and KiCad 9
    // refuses a file with a token it does not know.
    // Fields: Reference and Value from their texts, the rest hidden on the fab layer.
    let field_text = |role: TextRole| {
        board
            .texts
            .iter()
            .find(|t| t.role == role && t.component == Some(0))
    };
    for (key, role, value, default_layer) in [
        (
            "Reference",
            TextRole::Designator,
            comp.designator.as_str(),
            Layer::Silkscreen(Side::Top),
        ),
        (
            "Value",
            TextRole::Value,
            comp.value.as_str(),
            Layer::Fabrication(Side::Top),
        ),
    ] {
        let t = field_text(role);
        let (at, layer, effects) = match t {
            Some(t) => (
                t.text.position,
                t.layer,
                effects(&t.text.style, t.text.rotation),
            ),
            None => (
                Point::ZERO,
                default_layer,
                "(effects (font (size 1 1) (thickness 0.15)))".to_owned(),
            ),
        };
        let rot = t.map_or(0.0, |t| t.text.rotation);
        let _ = writeln!(
            o,
            "\t(property {} {} (at {} {}) (layer {}){} {})",
            quote(key),
            quote(value),
            xy(at),
            num(rot),
            quote(&layer_name(layer)),
            if t.is_some_and(|t| !t.text.visible) {
                " (hide yes)"
            } else {
                ""
            },
            effects
        );
    }
    // Other properties: one that the reader turned into a text (it had a place and a layer)
    // goes back with that text's place; the rest are written without one.
    let mut used = vec![false; board.texts.len()];
    for (key, value) in &comp.properties {
        if matches!(
            key.as_str(),
            "Reference" | "Value" | "description" | "datasheet" | "tags"
        ) {
            continue;
        }
        let text = board.texts.iter().enumerate().find(|(i, t)| {
            !used[*i]
                && t.role == TextRole::Plain
                && t.component == Some(0)
                && t.text.text == *value
        });
        match text {
            Some((i, t)) => {
                used[i] = true;
                let _ = writeln!(
                    o,
                    "\t(property {} {} (at {} {}) (layer {}){} {})",
                    quote(key),
                    quote(value),
                    xy(t.text.position),
                    num(t.text.rotation),
                    quote(&layer_name(t.layer)),
                    if t.text.visible { "" } else { " (hide yes)" },
                    effects(&t.text.style, t.text.rotation)
                );
            }
            None => {
                let _ = writeln!(o, "\t(property {} {})", quote(key), quote(value));
            }
        }
    }
    for key in ["Datasheet", "Description"] {
        let lower = key.to_ascii_lowercase();
        if let (None, Some(v)) = (comp.properties.get(key), comp.properties.get(&lower)) {
            let _ = writeln!(o, "\t(property {} {})", quote(key), quote(v));
        }
    }
    // Through-hole when a plated hole is a pin of its own; holes that share an SMD pad's
    // number (thermal vias) leave the footprint SMD.
    let smd_numbers: Vec<&str> = board
        .pads
        .iter()
        .filter(|p| p.kind == PadKind::Smd && p.copper.is_some())
        .map(|p| p.number.as_str())
        .collect();
    let smd = !smd_numbers.is_empty();
    let th = board
        .pads
        .iter()
        .any(|p| p.kind == PadKind::ThroughHole && !smd_numbers.contains(&p.number.as_str()));
    let mut attr = vec![if th {
        "through_hole"
    } else if smd {
        "smd"
    } else {
        ""
    }];
    if comp.board_only {
        attr.push("board_only");
    }
    if comp.exclude_from_bom {
        attr.push("exclude_from_bom");
    }
    attr.retain(|a| !a.is_empty());
    if !attr.is_empty() {
        let _ = writeln!(o, "\t(attr {})", attr.join(" "));
    }
    for g in board
        .graphics
        .iter()
        .filter(|g| g.component == Some(0) || g.component.is_none())
    {
        write_graphic(&mut o, g);
    }
    for (_, t) in board
        .texts
        .iter()
        .enumerate()
        .filter(|(i, t)| t.role == TextRole::Plain && !used[*i])
    {
        let _ = writeln!(
            o,
            "\t(fp_text user {} (at {} {}) (layer {}) {})",
            quote(&t.text.text),
            xy(t.text.position),
            num(t.text.rotation),
            quote(&layer_name(t.layer)),
            effects(&t.text.style, t.text.rotation)
        );
    }
    for p in &board.pads {
        write_pad(&mut o, p);
    }
    let mut paths = options.model_paths.iter();
    let mut embedded: Vec<(String, Vec<u8>)> = Vec::new();
    for m in &comp.models {
        let path = match &m.source {
            ModelSource::Path { path } => Some(path.clone()),
            ModelSource::Embedded { name, data } if options.embed_models => {
                if !embedded.iter().any(|(n, _)| n == name) {
                    embedded.push((name.clone(), data.to_vec()));
                }
                Some(format!("kicad-embed://{name}"))
            }
            _ => paths.next().cloned(),
        };
        let Some(path) = path else { continue };
        let _ = writeln!(
            o,
            "\t(model {}\n\t\t(offset (xyz {} {} {}))\n\t\t(scale (xyz {} {} {}))\n\t\t(rotate (xyz {} {} {}))\n\t)",
            quote(&path),
            num(m.offset.x as f64 / 1e6),
            num(m.offset.y as f64 / 1e6),
            num(m.offset.z as f64 / 1e6),
            num(m.scale[0]),
            num(m.scale[1]),
            num(m.scale[2]),
            num(-m.rotation[0]),
            num(-m.rotation[1]),
            num(-m.rotation[2])
        );
    }
    embed::write_models(&mut o, &embedded);
    o.push_str(")\n");
    Ok(o)
}

fn effects(s: &ecad_model::geometry::TextStyle, _rotation: f64) -> String {
    let h = if s.height > 0 { s.height } else { 1_000_000 };
    let w = if s.width > 0 { s.width } else { h };
    let t = if s.thickness > 0 {
        s.thickness
    } else {
        h * 15 / 100
    };
    let mut j = Vec::new();
    match s.h_align {
        HAlign::Left => j.push("left"),
        HAlign::Right => j.push("right"),
        HAlign::Center => {}
    }
    match s.v_align {
        VAlign::Top => j.push("top"),
        VAlign::Bottom => j.push("bottom"),
        VAlign::Middle => {}
    }
    if s.mirrored {
        j.push("mirror");
    }
    let justify = if j.is_empty() {
        String::new()
    } else {
        format!(" (justify {})", j.join(" "))
    };
    format!(
        "(effects (font (size {} {}) (thickness {}){}){justify})",
        mm(h),
        mm(w),
        mm(t),
        if s.bold { " (bold yes)" } else { "" }
    )
}

fn stroke(g: &Graphic) -> String {
    let w = if g.stroke.width < 0 {
        0
    } else {
        g.stroke.width
    };
    format!("(stroke (width {}) (type solid))", mm(w))
}

fn write_graphic(o: &mut String, g: &Graphic) {
    let layer = quote(&layer_name(g.layer));
    let fill = if g.filled { "yes" } else { "no" };
    match &g.shape {
        Shape::Line { start, end } => {
            let _ = writeln!(
                o,
                "\t(fp_line (start {}) (end {}) {} (layer {layer}))",
                xy(*start),
                xy(*end),
                stroke(g)
            );
        }
        Shape::Circle { center, radius } => {
            let _ = writeln!(
                o,
                "\t(fp_circle (center {}) (end {}) {} (fill {fill}) (layer {layer}))",
                xy(*center),
                xy(Point::new(center.x + radius, center.y)),
                stroke(g)
            );
        }
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            let at = |a: f64| {
                let (s, c) = a.to_radians().sin_cos();
                Point::from_f64(
                    center.x as f64 + *radius as f64 * c,
                    center.y as f64 + *radius as f64 * s,
                )
            };
            let _ = writeln!(
                o,
                "\t(fp_arc (start {}) (mid {}) (end {}) {} (layer {layer}))",
                xy(at(*start_angle)),
                xy(at(start_angle + sweep / 2.0)),
                xy(at(start_angle + sweep)),
                stroke(g)
            );
        }
        Shape::Rect { min, max, .. } => {
            let _ = writeln!(
                o,
                "\t(fp_rect (start {}) (end {}) {} (fill {fill}) (layer {layer}))",
                xy(*min),
                xy(*max),
                stroke(g)
            );
        }
        Shape::Polyline { points } => {
            for w in points.windows(2) {
                let _ = writeln!(
                    o,
                    "\t(fp_line (start {}) (end {}) {} (layer {layer}))",
                    xy(w[0]),
                    xy(w[1]),
                    stroke(g)
                );
            }
        }
        Shape::Polygon(poly) => {
            let pts = contour_points(&poly.outline);
            let list = pts
                .iter()
                .map(|p| format!("(xy {})", xy(*p)))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                o,
                "\t(fp_poly (pts {list}) {} (fill {fill}) (layer {layer}))",
                stroke(g)
            );
        }
        Shape::Ellipse { .. } | Shape::Bezier { .. } => {}
    }
}

/// The vertices of a contour, arcs flattened to 10-degree steps.
fn contour_points(c: &ecad_model::geometry::Contour) -> Vec<Point> {
    let mut out = vec![c.start];
    let mut last = c.start;
    for s in &c.segments {
        match s {
            PathSegment::Line { to } => out.push(*to),
            PathSegment::Arc { center, to, sweep } => {
                let r = ((last.x - center.x) as f64).hypot((last.y - center.y) as f64);
                let a0 = ((last.y - center.y) as f64).atan2((last.x - center.x) as f64);
                let n = (sweep.abs() / 10.0).ceil().max(1.0) as usize;
                for k in 1..n {
                    let a = a0 + sweep.to_radians() * k as f64 / n as f64;
                    out.push(Point::from_f64(
                        center.x as f64 + r * a.cos(),
                        center.y as f64 + r * a.sin(),
                    ));
                }
                out.push(*to);
            }
            #[allow(unreachable_patterns)]
            _ => out.push(s.end()),
        }
        last = *out.last().unwrap_or(&last);
    }
    if out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    out
}

fn write_pad(o: &mut String, p: &Pad) {
    let kind = match p.kind {
        PadKind::Smd => "smd",
        PadKind::ThroughHole => "thru_hole",
        PadKind::NonPlated => "np_thru_hole",
        PadKind::Connector => "connect",
    };
    let (w, h) = (p.size.width, p.size.height);
    let mut extra = String::new();
    let shape = match &p.shape {
        PadShape::Circle => "circle",
        PadShape::Rect => "rect",
        PadShape::Oval => "oval",
        PadShape::RoundRect { corner_radius } => {
            let ratio = (*corner_radius as f64 / w.min(h).max(1) as f64).clamp(0.0, 0.5);
            let _ = write!(extra, " (roundrect_rratio {})", num(ratio));
            "roundrect"
        }
        PadShape::Chamfered {
            chamfer,
            corners,
            corner_radius,
        } => {
            let m = w.min(h).max(1) as f64;
            let names = ["top_left", "top_right", "bottom_left", "bottom_right"];
            let which: Vec<&str> = names
                .iter()
                .zip(corners)
                .filter(|(_, c)| **c)
                .map(|(n, _)| *n)
                .collect();
            let _ = write!(
                extra,
                " (roundrect_rratio {}) (chamfer_ratio {}) (chamfer {})",
                num((*corner_radius as f64 / m).clamp(0.0, 0.5)),
                num((*chamfer as f64 / m).clamp(0.0, 0.5)),
                which.join(" ")
            );
            "roundrect"
        }
        PadShape::Octagon => {
            let _ = write!(
                extra,
                " (chamfer_ratio 0.292893) (chamfer top_left top_right bottom_left bottom_right)"
            );
            "roundrect"
        }
        PadShape::Trapezoid { delta } => {
            // The model's delta is KiCad's rect_delta with Y flipped.
            let _ = write!(
                extra,
                " (rect_delta {} {})",
                mm(-delta.height),
                mm(delta.width)
            );
            "trapezoid"
        }
        PadShape::Custom { polygons } => {
            let _ = write!(
                extra,
                " (options (clearance outline) (anchor rect)) (primitives"
            );
            for poly in polygons {
                let pts = contour_points(&poly.outline);
                let list = pts
                    .iter()
                    .map(|q| format!("(xy {})", xy(*q)))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = write!(extra, " (gr_poly (pts {list}) (width 0) (fill yes))");
            }
            extra.push(')');
            "custom"
        }
    };
    let (w, h) = if matches!(p.shape, PadShape::Custom { .. }) {
        (w.min(h).max(1), w.min(h).max(1))
    } else {
        (w, h)
    };
    let mut layers: Vec<String> = Vec::new();
    match (p.kind, p.copper) {
        (PadKind::ThroughHole | PadKind::NonPlated, _) => {
            layers.push("*.Cu".into());
            if p.mask[0] || p.mask[1] {
                layers.push("*.Mask".into());
            }
        }
        (_, Some(span)) => layers.push(layer_name(span.from)),
        (_, None) => {}
    }
    if !matches!(p.kind, PadKind::ThroughHole | PadKind::NonPlated) {
        let side = match p.copper.map(|s| s.from) {
            Some(Layer::BOTTOM_COPPER) => Side::Bottom,
            _ => Side::Top,
        };
        let i = usize::from(side == Side::Bottom);
        if p.mask[i] {
            layers.push(layer_name(Layer::SolderMask(side)));
        }
        if p.paste[i] {
            layers.push(layer_name(Layer::SolderPaste(side)));
        }
    }
    let layers = layers
        .iter()
        .map(|l| quote(l))
        .collect::<Vec<_>>()
        .join(" ");
    let rot = if p.rotation == 0.0 {
        String::new()
    } else {
        format!(" {}", num(p.rotation))
    };
    let mut drill = String::new();
    // KiCad's `at` is the hole; the copper sits at `offset` from it.
    let mut at = p.position;
    if let Some(d) = &p.drill {
        let off = d.offset.rotated(Point::ZERO, p.rotation);
        at = Point::new(p.position.x + off.x, p.position.y + off.y);
        let off_txt = if d.offset == Point::ZERO {
            String::new()
        } else {
            format!(" (offset {} {})", mm(-d.offset.x), mm(d.offset.y))
        };
        drill = match d.slot_length {
            Some(l) => format!(" (drill oval {} {}{off_txt})", mm(d.diameter), mm(l)),
            None => format!(" (drill {}{off_txt})", mm(d.diameter)),
        };
    }
    let mut margins = String::new();
    if let Some(m) = p.mask_margin.filter(|&m| m != 0) {
        let _ = write!(margins, " (solder_mask_margin {})", mm(m));
    }
    if let Some(m) = p.paste_margin.filter(|&m| m != 0) {
        let _ = write!(margins, " (solder_paste_margin {})", mm(m));
    }
    if let Some(r) = p.paste_margin_ratio.filter(|&r| r != 0.0) {
        let _ = write!(margins, " (solder_paste_margin_ratio {})", num(r));
    }
    if let Some(die) = &p.die {
        let _ = write!(margins, " (die_length {})", mm(die.length));
    }
    let _ = writeln!(
        o,
        "\t(pad {} {kind} {shape} (at {}{rot}) (size {} {}){drill} (layers {layers}){extra}{margins})",
        quote(&p.number),
        xy(at),
        mm(w),
        mm(h)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::board::Component;
    use ecad_model::geometry::Size;
    use ecad_model::layer::LayerSpan;

    #[test]
    fn embeds_models_the_reader_finds() {
        use ecad_model::board::{Model3d, ModelFormat};
        let data: std::sync::Arc<[u8]> = b"ISO-10303-21;\nEND-ISO-10303-21;\n".to_vec().into();
        let mut b = Board::default();
        b.components.push(Component {
            footprint: "TEST".into(),
            models: vec![Model3d {
                source: ModelSource::Embedded {
                    name: "TEST.step".into(),
                    data: data.clone(),
                },
                format: ModelFormat::Step,
                ..Model3d::from_path("")
            }],
            ..Component::default()
        });
        let options = FootprintOptions {
            embed_models: true,
            ..FootprintOptions::default()
        };
        let text = footprint(&b, &options).unwrap();
        assert!(text.contains("(model \"kicad-embed://TEST.step\""));
        let d = crate::read_footprint("t.kicad_mod", &text).unwrap();
        let ModelSource::Embedded { name, data: read } =
            &d.footprints[0].components[0].models[0].source
        else {
            panic!("{text}");
        };
        assert_eq!(name, "TEST.step");
        assert!(read.starts_with(&data));
    }

    #[test]
    fn writes_what_the_reader_reads_back() {
        let mut b = Board::default();
        b.components.push(Component {
            designator: "REF**".into(),
            value: "TEST".into(),
            footprint: "TEST".into(),
            height: Some(1_500_000),
            ..Component::default()
        });
        b.pads.push(Pad {
            component: Some(0),
            number: "1".into(),
            position: Point::from_mm(-1.5, 0.635),
            shape: PadShape::RoundRect {
                corner_radius: 150_000,
            },
            size: Size {
                width: 1_950_000,
                height: 600_000,
            },
            copper: Some(LayerSpan {
                from: Layer::TOP_COPPER,
                to: Layer::TOP_COPPER,
            }),
            mask: [true, false],
            paste: [true, false],
            ..Pad::default()
        });
        b.pads.push(Pad {
            component: Some(0),
            number: "2".into(),
            kind: PadKind::ThroughHole,
            position: Point::from_mm(1.0, -2.0),
            shape: PadShape::Circle,
            size: Size {
                width: 600_000,
                height: 600_000,
            },
            drill: Some(ecad_model::board::Drill {
                diameter: 300_000,
                plated: true,
                ..Default::default()
            }),
            mask: [true, true],
            ..Pad::default()
        });
        let text = footprint(&b, &FootprintOptions::default()).unwrap();
        assert!(!text.contains("(height"), "KiCad 9 refuses the token");
        let d = crate::read_footprint("t.kicad_mod", &text).unwrap();
        let fp = &d.footprints[0];
        assert_eq!(fp.components[0].footprint, "TEST");
        assert_eq!(fp.pads.len(), 2);
        assert_eq!(fp.pads[0].position, b.pads[0].position);
        assert_eq!(fp.pads[0].size, b.pads[0].size);
        assert_eq!(fp.pads[0].shape, b.pads[0].shape);
        assert_eq!(fp.pads[0].paste, [true, false]);
        assert_eq!(fp.pads[1].position, b.pads[1].position);
        assert_eq!(fp.pads[1].drill.map(|d| d.diameter), Some(300_000));
    }
}
