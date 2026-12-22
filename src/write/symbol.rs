//! Writes library symbols.

use std::fmt::Write as _;

use ecad_model::geometry::{Coord, Dash, Fill, HAlign, Point, Shape, VAlign};
use ecad_model::schematic::{Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol, SimModel};

use super::{contour_points, mm, num, quote};

/// The symbol library version written: KiCad 9.
pub const SYMBOL_VERSION: u32 = 20_241_209;
/// From this version (KiCad 8) flags are written as `(hide yes)`.
pub(super) const YES_NO_FLAGS: u32 = 20_231_120;

/// Writes `symbol` with all its units as one `(symbol …)` entry of a `.kicad_sym` library, in
/// the spelling of library format `version` (see [`SYMBOL_VERSION`]).
///
/// The symbol is as [`crate::read_symbol_library`] reads it: at the origin, unrotated, its name
/// in `lib_id` (a `library:` prefix is dropped). Fields keep their place; properties without a
/// field are written hidden.
///
/// A simulation model becomes the `Sim.*` fields. The caller saves its text as the file they
/// name, relative to the project. It is not embedded in the symbol: KiCad 9 to 11 find a file
/// inside a symbol in the model dialog, but not when they simulate.
pub fn symbol(symbol: &SchSymbol, version: u32) -> String {
    let name = symbol
        .lib_id
        .rsplit_once(':')
        .map_or(symbol.lib_id.as_str(), |(_, n)| n);
    let modern = version >= YES_NO_FLAGS;
    let mut o = String::new();
    let _ = writeln!(o, "\t(symbol {}", quote(name));
    if symbol.power {
        o.push_str("\t\t(power)\n");
    }
    let mut pins = symbol
        .pins
        .iter()
        .chain(symbol.other_units.iter().flat_map(|u| &u.pins));
    let first = pins.clone().next();
    if pins.clone().next().is_some() && pins.clone().all(|p| !p.show_number) {
        o.push_str(if modern {
            "\t\t(pin_numbers (hide yes))\n"
        } else {
            "\t\t(pin_numbers hide)\n"
        });
    }
    if let Some(p) = first {
        let _ = write!(o, "\t\t(pin_names (offset {})", mm(p.name_offset));
        if pins.all(|p| !p.show_name) {
            o.push_str(if modern { " (hide yes)" } else { " hide" });
        }
        o.push_str(")\n");
    }
    let yes_no = |b: bool| if b { "yes" } else { "no" };
    if modern {
        o.push_str("\t\t(exclude_from_sim no)\n");
    }
    let _ = writeln!(
        o,
        "\t\t(in_bom {})\n\t\t(on_board {})",
        yes_no(!symbol.exclude_from_bom),
        yes_no(!symbol.exclude_from_board)
    );
    let fields = symbol
        .simulation
        .as_ref()
        .map_or_else(Vec::new, simulation_fields);
    properties(&mut o, symbol, &fields, modern);
    let mut units = vec![(symbol.unit.max(1), &symbol.graphics, &symbol.pins)];
    units.extend(
        symbol
            .other_units
            .iter()
            .map(|u| (u.unit, &u.graphics, &u.pins)),
    );
    units.sort_by_key(|u| u.0);
    for (unit, graphics, pins) in units {
        let _ = writeln!(o, "\t\t(symbol {}", quote(&format!("{name}_{unit}_1")));
        for g in graphics {
            graphic(&mut o, g);
        }
        for p in pins {
            pin(&mut o, p, modern);
        }
        o.push_str("\t\t)\n");
    }
    o.push_str("\t)\n");
    o
}

/// The fields KiCad's simulator reads a model from.
fn simulation_fields(m: &SimModel) -> Vec<(&'static str, String)> {
    let word = |v: &str| {
        if v.is_empty() || v.contains([' ', '"', '=']) {
            format!("\"{}\"", v.replace('"', "\\\""))
        } else {
            v.to_owned()
        }
    };
    let mut fields = vec![("Sim.Device", m.kind.clone())];
    if !m.name.is_empty() {
        fields.push(("Sim.Library", m.file.clone()));
        fields.push(("Sim.Name", m.name.clone()));
    }
    let list = |items: Vec<String>| items.join(" ");
    let pins = m.nodes.iter().filter_map(|n| {
        let pin = n.pin.as_ref()?;
        Some(format!("{}={}", word(pin), word(&n.name)))
    });
    fields.push(("Sim.Pins", list(pins.collect())));
    let params = m.params.iter().map(|(k, v)| format!("{k}={}", word(v)));
    fields.push(("Sim.Params", list(params.collect())));
    fields.retain(|(_, v)| !v.is_empty());
    fields
}

/// The fields every symbol has, in KiCad's order, then the rest by name.
fn properties(
    o: &mut String,
    symbol: &SchSymbol,
    simulation: &[(&'static str, String)],
    modern: bool,
) {
    let value = |key: &str| -> String {
        if let Some((_, v)) = simulation.iter().find(|(k, _)| *k == key) {
            return v.clone();
        }
        let own = symbol.properties.get(key).cloned();
        match key {
            "Reference" => symbol.designator.clone(),
            "Value" => symbol.value.clone(),
            "Footprint" => symbol.footprint.clone().unwrap_or_default(),
            "Datasheet" | "Description" => own
                .or_else(|| symbol.properties.get(&key.to_ascii_lowercase()).cloned())
                .unwrap_or_default(),
            _ => own.unwrap_or_default(),
        }
    };
    let standard = [
        "Reference",
        "Value",
        "Footprint",
        "Datasheet",
        "Description",
    ];
    let rest = symbol
        .properties
        .keys()
        .map(String::as_str)
        .filter(|k| !standard.contains(k) && !matches!(*k, "description" | "datasheet"))
        // A model given here replaces the fields of an earlier one.
        .filter(|k| simulation.is_empty() || !k.starts_with("Sim."))
        .chain(simulation.iter().map(|(k, _)| *k));
    for key in standard.into_iter().chain(rest) {
        let field = symbol.fields.iter().find(|f| f.name == key);
        let (at, rotation, visible) = field.map_or((Point::ZERO, 0.0, false), |f| {
            (f.text.position, f.text.rotation, f.text.visible)
        });
        let size = field.map_or(1_270_000, |f| match f.text.style.height {
            h if h > 0 => h,
            _ => 1_270_000,
        });
        let mut justify = Vec::new();
        if let Some(f) = field {
            match f.text.style.h_align {
                HAlign::Left => justify.push("left"),
                HAlign::Right => justify.push("right"),
                HAlign::Center => {}
            }
            match f.text.style.v_align {
                VAlign::Top => justify.push("top"),
                VAlign::Bottom => justify.push("bottom"),
                VAlign::Middle => {}
            }
        }
        let justify = if justify.is_empty() {
            String::new()
        } else {
            format!(" (justify {})", justify.join(" "))
        };
        let hide = match (visible, modern) {
            (true, _) => "",
            (false, true) => " (hide yes)",
            (false, false) => " hide",
        };
        let _ = writeln!(
            o,
            "\t\t(property {} {}\n\t\t\t(at {} {} {})\n\t\t\t(effects (font (size {s} {s})){justify}{hide})\n\t\t)",
            quote(key),
            quote(&value(key)),
            mm(at.x),
            mm(at.y),
            num(rotation),
            s = mm(size),
        );
    }
}

fn at(p: Point) -> String {
    format!("{} {}", mm(p.x), mm(p.y))
}

pub(super) fn graphic(o: &mut String, g: &SchGraphic) {
    let dash = match g.stroke.dash {
        Dash::Solid => "solid",
        Dash::Dash => "dash",
        Dash::Dot => "dot",
        Dash::DashDot => "dash_dot",
        Dash::DashDotDot => "dash_dot_dot",
    };
    let fill = match g.fill {
        Fill::None => "none",
        Fill::Outline => "outline",
        Fill::Background => "background",
        Fill::Color(_) => "color",
    };
    let color = match g.fill {
        Fill::Color(c) => format!(
            " (color {} {} {} {})",
            c.r,
            c.g,
            c.b,
            num(f64::from(c.a) / 255.0)
        ),
        _ => String::new(),
    };
    let tail = format!(
        "(stroke (width {}) (type {dash})) (fill (type {fill}){color})",
        mm(g.stroke.width)
    );
    let points = |points: &[Point]| {
        points
            .iter()
            .map(|p| format!("(xy {})", at(*p)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let line = match &g.shape {
        Shape::Rect { min, max, .. } => {
            format!("(rectangle (start {}) (end {}) {tail})", at(*min), at(*max))
        }
        Shape::Circle { center, radius } => format!(
            "(circle (center {}) (radius {}) {tail})",
            at(*center),
            mm(*radius)
        ),
        Shape::Line { start, end } => {
            format!("(polyline (pts {}) {tail})", points(&[*start, *end]))
        }
        Shape::Polyline { points: p } => format!("(polyline (pts {}) {tail})", points(p)),
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            let on = |a: f64| {
                let (s, c) = a.to_radians().sin_cos();
                at(Point::from_f64(
                    center.x as f64 + *radius as f64 * c,
                    center.y as f64 + *radius as f64 * s,
                ))
            };
            format!(
                "(arc (start {}) (mid {}) (end {}) {tail})",
                on(*start_angle),
                on(start_angle + sweep / 2.0),
                on(start_angle + sweep)
            )
        }
        Shape::Polygon(poly) => {
            let mut p = contour_points(&poly.outline);
            p.extend(p.first().copied());
            format!("(polyline (pts {}) {tail})", points(&p))
        }
        Shape::Bezier { points: p } => {
            format!("(bezier (pts {}) {tail})", points(p))
        }
        Shape::Ellipse {
            center,
            radius_x,
            radius_y,
            rotation,
        } => {
            let p: Vec<Point> = (0..=36)
                .map(|i| {
                    let (s, c) = f64::from(i * 10).to_radians().sin_cos();
                    let p = Point::from_f64(*radius_x as f64 * c, *radius_y as f64 * s);
                    p.rotated(Point::ZERO, *rotation) + *center
                })
                .collect();
            format!("(polyline (pts {}) {tail})", points(&p))
        }
    };
    let _ = writeln!(o, "\t\t\t{line}");
}

pub(super) fn pin(o: &mut String, p: &Pin, modern: bool) {
    let electrical = match p.electrical {
        PinElectrical::Input => "input",
        PinElectrical::Output => "output",
        PinElectrical::Bidirectional => "bidirectional",
        PinElectrical::TriState => "tri_state",
        PinElectrical::Passive => "passive",
        PinElectrical::Unspecified => "unspecified",
        PinElectrical::PowerIn => "power_in",
        PinElectrical::PowerOut => "power_out",
        PinElectrical::OpenCollector => "open_collector",
        PinElectrical::OpenEmitter => "open_emitter",
        PinElectrical::NoConnect => "no_connect",
        PinElectrical::Free => "free",
    };
    let shape = match p.decoration {
        PinDecoration::Line => "line",
        PinDecoration::Inverted => "inverted",
        PinDecoration::Clock => "clock",
        PinDecoration::InvertedClock => "inverted_clock",
        PinDecoration::InputLow => "input_low",
        PinDecoration::OutputLow => "output_low",
        PinDecoration::FallingEdgeClock => "edge_clock_high",
        PinDecoration::ClockLow => "clock_low",
        PinDecoration::NonLogic => "non_logic",
    };
    let size = |s: Coord| mm(if s > 0 { s } else { 1_270_000 });
    let hide = match (p.hidden, modern) {
        (false, _) => "",
        (true, true) => " (hide yes)",
        (true, false) => " hide",
    };
    let name = if p.name.is_empty() { "~" } else { &p.name };
    let _ = writeln!(
        o,
        "\t\t\t(pin {electrical} {shape} (at {} {}) (length {}){hide}\n\t\t\t\t(name {} (effects (font (size {n} {n}))))\n\t\t\t\t(number {} (effects (font (size {m} {m}))))\n\t\t\t)",
        at(p.position),
        num(p.direction.rem_euclid(360.0)),
        mm(p.length),
        quote(name),
        quote(&p.number),
        n = size(p.name_size),
        m = size(p.number_size),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::geometry::{Stroke, Text, TextStyle};
    use ecad_model::schematic::{Field, FieldRole, UnitBody};

    fn sample() -> SchSymbol {
        let pin = |number: &str, name: &str, y: Coord| Pin {
            number: number.into(),
            name: name.into(),
            position: Point::new(-10_160_000, y),
            length: 2_540_000,
            electrical: PinElectrical::OpenCollector,
            decoration: PinDecoration::Inverted,
            show_name: true,
            show_number: true,
            name_offset: 508_000,
            name_size: 1_270_000,
            number_size: 1_270_000,
            ..Pin::default()
        };
        let body = SchGraphic {
            shape: Shape::Rect {
                min: Point::from_mm(-7.62, -5.08),
                max: Point::from_mm(7.62, 5.08),
                corner_radius: 0,
            },
            stroke: Stroke {
                width: 254_000,
                ..Stroke::default()
            },
            fill: Fill::Background,
        };
        SchSymbol {
            designator: "U".into(),
            value: "PART \"A\"".into(),
            lib_id: "PART-A".into(),
            footprint: Some("Lib:QFN".into()),
            unit: 1,
            graphics: vec![body.clone()],
            pins: vec![pin("1", "~{FLT}", 2_540_000)],
            other_units: vec![UnitBody {
                unit: 2,
                graphics: vec![body],
                pins: vec![pin("2", "EN/UVLO", 0)],
            }],
            fields: vec![Field {
                name: "Reference".into(),
                text: Text {
                    text: "U".into(),
                    position: Point::from_mm(-7.62, 6.35),
                    visible: true,
                    style: TextStyle {
                        height: 1_270_000,
                        h_align: HAlign::Left,
                        ..TextStyle::default()
                    },
                    rotation: 0.0,
                },
                role: FieldRole::from_name("Reference"),
                show_name: false,
            }],
            properties: [
                (
                    "Datasheet".to_owned(),
                    "https://example.com/a.pdf".to_owned(),
                ),
                ("MPN".to_owned(), "PART-A".to_owned()),
            ]
            .into(),
            ..SchSymbol::default()
        }
    }

    #[test]
    fn writes_what_the_reader_reads_back() {
        let wrote = sample();
        for version in [20_211_014, SYMBOL_VERSION] {
            let text = format!(
                "(kicad_symbol_lib (version {version}) (generator t)\n{})",
                symbol(&wrote, version)
            );
            let d = crate::read_symbol_library("t.kicad_sym", &text).unwrap();
            assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
            let read = &d.symbols[0];
            assert_eq!(read.lib_id, wrote.lib_id);
            assert_eq!(read.value, wrote.value);
            assert_eq!(read.footprint, wrote.footprint);
            assert_eq!(read.pins.len(), 1);
            let (a, b) = (&read.pins[0], &wrote.pins[0]);
            assert_eq!(
                (
                    &a.number,
                    &a.name,
                    a.position,
                    a.length,
                    a.electrical,
                    a.decoration
                ),
                (
                    &b.number,
                    &b.name,
                    b.position,
                    b.length,
                    b.electrical,
                    b.decoration
                )
            );
            assert_eq!(read.graphics[0].shape, wrote.graphics[0].shape);
            assert_eq!(read.other_units[0].pins[0].name, "EN/UVLO");
            assert_eq!(read.properties["MPN"], "PART-A");
            let hidden = |n: &str| read.fields.iter().any(|f| f.name == n && !f.text.visible);
            assert!(hidden("MPN") && hidden("Footprint") && !hidden("Reference"));
        }
    }
}
