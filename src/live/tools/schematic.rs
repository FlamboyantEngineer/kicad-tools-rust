//! Tools that read and edit the open schematic.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value as Json, json};

use super::super::geometry::point;
use super::super::ops::items::{field_text, lock, types};
use super::super::ops::names;
use super::super::proto::Message;
use super::super::schematic::orientation;
use super::super::{ApiError, LibraryType, Schematic, Sheet, item_id, nm, vector};
use super::files::{inside, plain, real};
use super::items::{project_path, row, rows};
use super::{
    Args, Effect, Entry, Toolbox, at, expect_revision, fits, invalid, library_id, load_libraries,
    page, sheet, step, tried, update,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "list_schematic_nets",
        description: "The nets of the open schematic with their pins, such as R1.2, over all sheets.",
        effect: Effect::Reads,
        properties: r#"
            "query": {"type": "string", "description": "Part of a name, or a pattern with * and ?."},
            "min_pins": {"type": "integer", "description": "1 with max_pins 1 finds pins that are alone on a net."},
            "max_pins": {"type": "integer"},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: nets,
    },
    Entry {
        name: "get_symbol_pins",
        description: "The pins of placed symbols: number, name, type, net, the place wires connect to, and the direction that leads away from the symbol.",
        effect: Effect::Reads,
        properties: r#"
            "references": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids."}"#,
        required: &["references"],
        run: pins,
    },
    Entry {
        name: "place_symbols",
        description: "Place symbols from libraries on the schematic and connect their pins, all in one undo step. connect maps pin numbers to nets: each pin gets a label facing away from the symbol, or the power symbol named like the net. no_connect marks pins left open on purpose. The reply gives the place of every pin. Keep everything on the 1.27 mm grid.",
        effect: Effect::Edits,
        properties: r#"
            "symbols": {"type": "array", "items": {"type": "object", "properties": {
                "library_id": {"type": "string", "description": "Such as Device:R."},
                "reference": {"type": "string", "description": "Default the next free one, such as R12."},
                "unit": {"type": "integer", "description": "Of a symbol with several units. Default 1."},
                "sheet": {"type": "string", "description": "A sheet's name or path. Default the root."},
                "x": {"type": "number"}, "y": {"type": "number"},
                "angle": {"enum": [0, 90, 180, 270]}, "mirror": {"enum": ["x", "y"], "description": "x flips top and bottom, y left and right."},
                "value": {"type": "string"}, "footprint": {"type": "string"},
                "fields": {"type": "object", "description": "More fields by name, as texts."},
                "dnp": {"type": "boolean"},
                "connect": {"type": "object", "description": "Pin number to net, such as {\"1\": \"GND\"}."},
                "no_connect": {"type": "array", "items": {"type": "string"}}},
                "required": ["library_id", "x", "y"]}},
            "label_kind": {"enum": ["global", "local", "hierarchical"], "description": "For nets without a power symbol. Default local."},
            "power_library": {"type": "string", "description": "Where power symbols are. Default power."},
            "stub": {"type": "number", "description": "Length of a wire between pin and label, in mm. Default 0."}"#,
        required: &["symbols"],
        run: place_symbols,
    },
    Entry {
        name: "connect_pins",
        description: "Connect pins of placed symbols, in one undo step. connections put a net's label or power symbol on a pin, or mark it as not connected. wires join two ends, each a pin or a point, with one bend at most. Junctions are added where wires meet.",
        effect: Effect::Edits,
        properties: r#"
            "connections": {"type": "array", "items": {"type": "object", "properties": {
                "reference": {"type": "string"}, "pin": {"type": "string"},
                "net": {"type": "string"}, "no_connect": {"type": "boolean"},
                "kind": {"enum": ["global", "local", "hierarchical", "power"]}}, "required": ["reference", "pin"]}},
            "wires": {"type": "array", "items": {"type": "object", "properties": {
                "from": {"type": "object", "properties": {"reference": {"type": "string"}, "pin": {"type": "string"}, "x": {"type": "number"}, "y": {"type": "number"}}},
                "to": {"type": "object", "properties": {"reference": {"type": "string"}, "pin": {"type": "string"}, "x": {"type": "number"}, "y": {"type": "number"}}}},
                "required": ["from", "to"]}},
            "sheet": {"type": "string", "description": "For wires between points. Default the root."},
            "label_kind": {"enum": ["global", "local", "hierarchical"], "description": "Default local."},
            "power_library": {"type": "string", "description": "Default power."},
            "stub": {"type": "number"}"#,
        required: &[],
        run: connect_pins,
    },
    Entry {
        name: "edit_symbols",
        description: "Change placed symbols: reference, value, footprint, other fields, flags, place, or the library symbol. Values and fields go to every unit of a part. Wires stay where they are when a symbol moves.",
        effect: Effect::Edits,
        properties: r#"
            "changes": {"type": "array", "items": {"type": "object", "properties": {
                "references": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids."},
                "reference": {"type": "string", "description": "One reference or id."},
                "new_reference": {"type": "string"},
                "value": {"type": "string"}, "footprint": {"type": "string"}, "datasheet": {"type": "string"},
                "fields": {"type": "object", "description": "Field name to its text, or to null to delete it. Such as {\"MPN\": \"RC0603\"}."},
                "dnp": {"type": "boolean"}, "exclude_from_bom": {"type": "boolean"},
                "exclude_from_board": {"type": "boolean"}, "exclude_from_simulation": {"type": "boolean"},
                "locked": {"type": "boolean"},
                "x": {"type": "number"}, "y": {"type": "number"}, "dx": {"type": "number"}, "dy": {"type": "number"},
                "angle": {"enum": [0, 90, 180, 270]}, "mirror": {"enum": ["x", "y", "none"]},
                "library_id": {"type": "string", "description": "Use this library symbol in place of the one it has. Fields stay. The reply says which pins moved."}}}}"#,
        required: &["changes"],
        run: edit_symbols,
    },
    Entry {
        name: "add_sheets",
        description: "Add hierarchical sheets, each with a new empty file, in one undo step. pins connect a hierarchical label of the new sheet to the parent.",
        effect: Effect::Edits,
        properties: r#"
            "sheets": {"type": "array", "items": {"type": "object", "properties": {
                "name": {"type": "string"}, "file": {"type": "string", "description": "A new .kicad_sch file, from the project's folder."},
                "parent": {"type": "string", "description": "Default the root."},
                "x": {"type": "number"}, "y": {"type": "number"},
                "width": {"type": "number"}, "height": {"type": "number"},
                "pins": {"type": "array", "items": {"type": "object", "properties": {
                    "name": {"type": "string"}, "shape": {"enum": ["input", "output", "bidirectional", "tristate", "passive"]},
                    "side": {"enum": ["left", "right"]}}, "required": ["name"]}}},
                "required": ["name", "file", "x", "y"]}}"#,
        required: &["sheets"],
        run: add_sheets,
    },
    Entry {
        name: "copy_sheet",
        description: "Copy a sheet and all it holds into a new sheet with its own file, such as for another channel. References are numbered on by reference_offset, and labels in rename_nets get other names. Two undo steps: the sheet, then what is on it. A sheet that has sheets inside is refused.",
        effect: Effect::Edits,
        properties: r#"
            "source": {"type": "string", "description": "A sheet's name or path."},
            "name": {"type": "string"}, "file": {"type": "string"},
            "x": {"type": "number"}, "y": {"type": "number"},
            "reference_offset": {"type": "integer", "description": "Such as 100: R5 becomes R105. Default the next hundred that is free."},
            "rename_nets": {"type": "object", "description": "Label text to its new text."}"#,
        required: &["source", "name", "file", "x", "y"],
        run: copy_sheet,
    },
    Entry {
        name: "update_schematic_from_pcb",
        description: "Change the open schematic to match the board, as Update Schematic from PCB does. Say what to take over; without any of the switches it is references, values, footprints and attributes. Both documents have to be open in the same KiCad.",
        effect: Effect::Writes,
        properties: r#"
            "dry_run": {"type": "boolean", "description": "Report what would change. Default false."},
            "references": {"type": "boolean"}, "values": {"type": "boolean"}, "footprints": {"type": "boolean"},
            "attributes": {"type": "boolean"}, "fields": {"type": "boolean"}, "net_names": {"type": "boolean"}"#,
        required: &[],
        run: update_from_board,
    },
];

/// The largest place or length, in mm: KiCad keeps nanometres in 32 bits.
const MAX_LENGTH: f64 = 2_147.483_637;

/// A place or length in mm that KiCad can hold.
pub(super) fn length(args: &Args, key: &str) -> Result<Option<f64>, ApiError> {
    let value = args.number(key)?;
    if value.is_some_and(|v| !(-MAX_LENGTH..=MAX_LENGTH).contains(&v)) {
        return Err(invalid(format!(
            "{key} is beyond KiCad's range of ±{MAX_LENGTH} mm"
        )));
    }
    Ok(value)
}

/// A whole number within a range.
pub(super) fn integer(
    args: &Args,
    key: &str,
    range: RangeInclusive<u32>,
) -> Result<Option<u32>, ApiError> {
    let whole = |v: f64| {
        let known = f64::from(*range.start())..=f64::from(*range.end());
        if v.fract() == 0.0 && known.contains(&v) {
            return Ok(v as u32);
        }
        Err(invalid(format!(
            "{key} is not a whole number from {} to {}",
            range.start(),
            range.end()
        )))
    };
    args.number(key)?.map(whole).transpose()
}

/// The place `x` and `y` give, both of which are needed.
pub(super) fn place_of(args: &Args, what: &str) -> Result<[f64; 2], ApiError> {
    match (length(args, "x")?, length(args, "y")?) {
        (Some(x), Some(y)) => Ok([x, y]),
        _ => Err(invalid(format!("{what} has no x and y"))),
    }
}

/// An angle that is a quarter turn, from 0 to 270.
fn quarter_turn(args: &Args) -> Result<Option<u16>, ApiError> {
    let Some(angle) = args.number("angle")? else {
        return Ok(None);
    };
    let turned = angle.rem_euclid(360.0);
    if turned % 90.0 != 0.0 {
        return Err(invalid("angle is 0, 90, 180 or 270"));
    }
    Ok(Some(turned as u16 % 360))
}

/// One of the texts an argument can have.
fn choice<'a>(args: &Args<'a>, key: &str, of: &[&str]) -> Result<Option<&'a str>, ApiError> {
    let text = args.text(key)?;
    if text.is_some_and(|t| !of.contains(&t)) {
        return Err(invalid(format!("{key} is {}", of.join(" or "))));
    }
    Ok(text)
}

/// Checks a reference before a symbol gets it.
fn check_reference(name: &str) -> Result<(), ApiError> {
    let wrong = |c: char| c.is_whitespace() || c.is_control() || c == '"';
    if name.is_empty() || name.contains(wrong) {
        return Err(invalid(format!("{name:?} is not a reference")));
    }
    Ok(())
}

/// Checks that `fields` leaves the reference to its own argument.
fn check_fields(fields: &Args, argument: &str) -> Result<(), ApiError> {
    if fields.0.contains_key("Reference") {
        return Err(invalid(format!(
            "fields has Reference: give it as {argument}"
        )));
    }
    if fields.0.keys().any(|k| k.trim().is_empty()) {
        return Err(invalid("fields has a field without a name"));
    }
    Ok(())
}

/// The end of a pin.
#[derive(Debug, Clone)]
pub(super) struct Pin {
    pub(super) id: String,
    pub(super) number: String,
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) at: [i64; 2],
    /// Away from the symbol: 0 right, 1 up, 2 left, 3 down.
    pub(super) away: usize,
}

/// Turns by quarters, counterclockwise with Y down, and then mirrors.
fn placed([x, y]: [i64; 2], symbol: &Message) -> [i64; 2] {
    let (mut x, mut y) = (x, y);
    for _ in 0..quarters(symbol) {
        (x, y) = (y, -x);
    }
    if symbol.flag("transform.mirror_x") {
        y = -y;
    }
    if symbol.flag("transform.mirror_y") {
        x = -x;
    }
    [x, y]
}

fn quarters(symbol: &Message) -> usize {
    match symbol.enumeration("transform.orientation").as_str() {
        "SSO_90" => 1,
        "SSO_180" => 2,
        "SSO_270" => 3,
        _ => 0,
    }
}

const WAYS: [&str; 4] = ["right", "up", "left", "down"];
const STEPS: [[i64; 2]; 4] = [[1, 0], [0, -1], [-1, 0], [0, 1]];

/// The pins of a placed symbol's unit.
pub(super) fn pins_of(symbol: &Message) -> Vec<Pin> {
    let unit = symbol.int("unit.unit").max(1);
    let body = symbol.int("body_style.style").max(1);
    let [x, y] = symbol.message("position").map(point).unwrap_or_default();
    let children = symbol.messages("definition.items");
    let mine = children.filter(|c| {
        [0, unit].contains(&c.int("unit.unit")) && [0, body].contains(&c.int("body_style.style"))
    });
    let items = mine.filter_map(|c| c.message("item")?.unpack());
    let mut pins: Vec<_> = items
        .filter(|i| i.kind() == "SchematicPin")
        .map(|pin| {
            // KiCad gives the direction from the end to the body.
            let body = match pin.enumeration("orientation").as_str() {
                "SPO_UP" => STEPS[1],
                "SPO_LEFT" => STEPS[2],
                "SPO_DOWN" => STEPS[3],
                _ => STEPS[0],
            };
            let [dx, dy] = placed(body, symbol);
            let away = STEPS.iter().position(|s| *s == [-dx, -dy]).unwrap_or(0);
            let end = pin.message("position").map(point).unwrap_or_default();
            let [px, py] = placed(end, symbol);
            let kind = pin.enumeration("electrical_type");
            Pin {
                id: item_id(&pin).to_owned(),
                number: pin.text("number").to_owned(),
                name: pin.text("name").to_owned(),
                kind: kind.trim_start_matches("EPT_").to_lowercase(),
                at: [x + px, y + py],
                away,
            }
        })
        .collect();
    pins.sort_by(|a, b| order(&a.number).cmp(&order(&b.number)));
    pins
}

/// Puts pin 10 after pin 9, and BGA balls in rows.
fn order(number: &str) -> (&str, u32) {
    split_reference(number).unwrap_or((number, 0))
}

/// The box of a placed symbol's drawing without its pins, as `[left, top, right, bottom]`.
pub(super) fn body(symbol: &Message) -> Option<[i64; 4]> {
    let unit = symbol.int("unit.unit").max(1);
    let style = symbol.int("body_style.style").max(1);
    let mut points = Vec::new();
    for child in symbol.messages("definition.items") {
        let mine = [0, unit].contains(&child.int("unit.unit"))
            && [0, style].contains(&child.int("body_style.style"));
        let item = child.message("item").and_then(Message::unpack);
        if let Some(mut item) = item.filter(|i| mine && i.kind() == "SchematicGraphicShape") {
            collect(&mut item, &mut points);
        }
    }
    let [x, y] = symbol.message("position").map(point).unwrap_or_default();
    let points = points.into_iter().map(|p| placed(p, symbol));
    points.fold(None, |found: Option<[i64; 4]>, [px, py]| {
        let (px, py) = (x + px, y + py);
        let [l, t, r, b] = found.unwrap_or([px, py, px, py]);
        Some([l.min(px), t.min(py), r.max(px), b.max(py)])
    })
}

/// The points of a shape; a circle gives the corners around it.
fn collect(shape: &mut Message, points: &mut Vec<[i64; 2]>) {
    if shape.kind() == "GraphicCircleAttributes" {
        let end = |f: &str| shape.message(f).map(point).unwrap_or_default();
        let ([x, y], [px, py]) = (end("center"), end("radius_point"));
        let r = ((px - x) as f64).hypot((py - y) as f64) as i64;
        points.extend([[x - r, y - r], [x + r, y + r]]);
        return;
    }
    shape.each_message(&mut |_, child| {
        if child.kind() == "Vector2" {
            points.push(point(child));
        } else {
            collect(child, points);
        }
    });
}

/// The single numbers of a pin that stands for several, `[1-3,7]`.
fn numbers(number: &str) -> Vec<String> {
    let Some(inside) = number.strip_prefix('[').and_then(|n| n.strip_suffix(']')) else {
        return vec![number.to_owned()];
    };
    let mut out = Vec::new();
    for part in inside.split(',').map(str::trim) {
        let ends = part.split_once('-');
        let ends = ends.and_then(|(a, b)| Some((a.trim(), b.trim().parse::<u32>().ok()?)));
        let split = ends.and_then(|(a, last)| {
            let (prefix, first) = split_reference(a)?;
            Some((prefix, first, last))
        });
        match split {
            Some((prefix, first, last)) if first <= last && last - first < 10_000 => {
                out.extend((first..=last).map(|n| format!("{prefix}{n}")));
            }
            _ => out.push(part.to_owned()),
        }
    }
    out
}

pub(super) fn reference(symbol: &Message) -> &str {
    field_text(symbol, "reference_field")
}

/// Every placed symbol with its sheet.
pub(super) struct Placed {
    pub(super) schematic: Schematic,
    pub(super) sheets: Vec<Sheet>,
    pub(super) symbols: Vec<(usize, Message)>,
}

impl Placed {
    pub(super) fn read(schematic: Schematic) -> Result<Self, ApiError> {
        let sheets = schematic.sheets()?;
        let mut symbols = Vec::new();
        for (at, sheet) in sheets.iter().enumerate() {
            let on = schematic.on(sheet).items(&["KOT_SCH_SYMBOL"])?;
            symbols.extend(on.into_iter().map(|s| (at, s)));
        }
        Ok(Self {
            schematic,
            sheets,
            symbols,
        })
    }

    pub(super) fn sheet(&self, name: Option<&str>) -> Result<usize, ApiError> {
        let Some(name) = name else { return Ok(0) };
        let found = sheet(&self.schematic, name)?;
        let at = self.sheets.iter().position(|s| s.path == found.path);
        at.ok_or_else(|| invalid(format!("there is no sheet {name}")))
    }

    /// The symbols that references, patterns and ids name: every unit. None is an error. A reference that
    /// is there, such as the `R?` of a part without a number, is no pattern.
    pub(super) fn named(&self, names: &[&str]) -> Result<Vec<usize>, ApiError> {
        let mut out = Vec::new();
        for name in names {
            let all = self.symbols.iter().map(|(_, s)| (reference(s), item_id(s)));
            let found = names::named(all, name);
            if found.is_empty() {
                return Err(invalid(format!("there is no symbol {name}")));
            }
            for at in found {
                if !out.contains(&at) {
                    out.push(at);
                }
            }
        }
        Ok(out)
    }

    /// The units of the one part a reference, a pattern or an id names. Several parts are an error: those
    /// with other references, and those that have the same one without a number.
    pub(super) fn part(&self, name: &str) -> Result<Vec<usize>, ApiError> {
        let found = self.named(&[name])?;
        let symbols = || found.iter().map(|at| &self.symbols[*at].1);
        // A sheet that is used twice shows one symbol in two places, under two references.
        let ids: BTreeSet<_> = symbols().map(item_id).collect();
        let references: BTreeSet<_> = symbols().map(reference).collect();
        let numbered = references.iter().all(|r| split_reference(r).is_some());
        if ids.len() > 1 && (references.len() > 1 || !numbered) {
            let ids: Vec<_> = ids.into_iter().collect();
            return Err(names::several("symbols", name, &ids));
        }
        Ok(found)
    }

    /// The pin of a part, whichever unit it is on, and the index of its sheet.
    fn pin(&self, name: &str, number: &str) -> Result<(usize, Pin), ApiError> {
        let symbols = self.part(name)?;
        let found = symbols.iter().find_map(|at| {
            let (sheet, symbol) = &self.symbols[*at];
            find_pin(&pins_of(symbol), number).map(|p| (*sheet, p))
        });
        found.ok_or_else(|| invalid(format!("{name} has no pin {number} on a placed unit")))
    }

    /// The highest number used after each prefix of a reference.
    pub(super) fn highest(&self) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        for (_, symbol) in &self.symbols {
            if let Some((prefix, number)) = split_reference(reference(symbol)) {
                let highest = out.entry(prefix.to_owned()).or_insert(0);
                *highest = number.max(*highest);
            }
        }
        out
    }
}

fn find_pin(pins: &[Pin], number: &str) -> Option<Pin> {
    let is = |p: &&Pin| p.number == number || numbers(&p.number).iter().any(|n| n == number);
    pins.iter().find(is).cloned()
}

/// `R12` as `R` and 12.
pub(super) fn split_reference(reference: &str) -> Option<(&str, u32)> {
    let digits = reference
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .len();
    let number = reference[digits..].parse().ok()?;
    Some((&reference[..digits], number))
}

fn pin_row(pin: &Pin, net: Option<&str>) -> Json {
    let mut out = json!({ "number": pin.number, "type": pin.kind, "at": at(pin.at),
        "away": WAYS[pin.away] });
    if !pin.name.is_empty() && pin.name != "~" {
        out["name"] = json!(pin.name);
    }
    if let Some(net) = net {
        out["net"] = json!(net);
    }
    out
}

/// The net of every pin by sheet path and the pin's id.
fn pin_nets(schematic: &Schematic) -> Result<BTreeMap<(String, String), String>, ApiError> {
    let mut out = BTreeMap::new();
    for net in schematic.nets(&["KOT_SCH_PIN"])? {
        for (sheet, ids) in net.items {
            for id in ids {
                out.insert((sheet.clone(), id), net.name.clone());
            }
        }
    }
    Ok(out)
}

/// The open schematic for a tool that edits it, when it is still at the revision the caller expects.
pub(super) fn to_edit(kicad: &Toolbox, args: &Args) -> Result<Schematic, ApiError> {
    let schematic = kicad.schematic()?;
    expect_revision(&schematic, args)?;
    Ok(schematic)
}

fn nets(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(kicad.schematic()?)?;
    let mut names = BTreeMap::new();
    for (sheet, symbol) in &placed.symbols {
        // Power symbols are how a net is drawn, not what is on it.
        if reference(symbol).starts_with('#') {
            continue;
        }
        for pin in pins_of(symbol) {
            let path = placed.sheets[*sheet].path.clone();
            let name = format!("{}.{}", reference(symbol), pin.number);
            // Without a number, `R?.1` may be the pins of several parts.
            let part = if split_reference(reference(symbol)).is_some() {
                String::new()
            } else {
                format!("{path}/{}", item_id(symbol))
            };
            names.insert((path, pin.id), (name, part));
        }
    }
    let query = args.text("query")?;
    let (min, max) = (args.number("min_pins")?, args.number("max_pins")?);
    let mut rows = Vec::new();
    for net in placed.schematic.nets(&["KOT_SCH_PIN"])? {
        let mut pins = BTreeSet::new();
        for (sheet, ids) in &net.items {
            pins.extend(
                ids.iter()
                    .filter_map(|i| names.get(&(sheet.clone(), i.clone()))),
            );
        }
        let count = pins.len() as f64;
        let pins: BTreeSet<_> = pins.into_iter().map(|(name, _)| name).collect();
        if query.is_none_or(|q| fits(q, &net.name))
            && min.is_none_or(|m| count >= m)
            && max.is_none_or(|m| count <= m)
        {
            rows.push(json!({ "name": net.name, "pins": pins }));
        }
    }
    page(args, "nets", rows, 100)
}

fn pins(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(kicad.schematic()?)?;
    let nets = pin_nets(&placed.schematic)?;
    let rows = placed
        .named(&args.texts("references")?)?
        .into_iter()
        .map(|at| {
            let (sheet, symbol) = &placed.symbols[at];
            let path = &placed.sheets[*sheet].path;
            let mut out = row(symbol);
            out["sheet"] = json!(placed.sheets[*sheet].names);
            out["pins"] = pins_of(symbol)
                .iter()
                .map(|p| {
                    let net = nets.get(&(path.clone(), p.id.clone()));
                    pin_row(p, net.map(String::as_str))
                })
                .collect();
            out
        });
    Ok(json!({ "symbols": rows.collect::<Vec<_>>() }))
}

/// A symbol as KiCad places it, to change before it is made: placing it for real and changing it
/// afterwards would take two undo steps.
fn template(
    schematic: &Schematic,
    id: &str,
    place: [f64; 2],
    angle: u16,
    unit: u32,
) -> Result<Message, ApiError> {
    let (library, name) = library_id(id)?;
    load_libraries(schematic.client(), LibraryType::Symbol);
    let mut symbol = tried(schematic, || {
        schematic.place(library, name, place, angle, unit, None)
    })?;
    symbol.clear("id");
    Ok(symbol)
}

/// Mirrors a symbol and where its fields are.
fn mirror(symbol: &mut Message, axis: &str) -> Result<(), ApiError> {
    let field = match axis {
        "x" => "transform.mirror_x",
        "y" => "transform.mirror_y",
        _ => return Err(invalid("mirror is x or y")),
    };
    symbol.set(field, !symbol.flag(field));
    let [cx, cy] = symbol.message("position").map(point).unwrap_or_default();
    move_fields(symbol, |[x, y]| {
        if axis == "x" {
            [x, 2 * cy - y]
        } else {
            [2 * cx - x, y]
        }
    });
    Ok(())
}

const FIELDS: [&str; 5] = [
    "reference_field",
    "value_field",
    "footprint_field",
    "datasheet_field",
    "description_field",
];

fn move_fields(symbol: &mut Message, to: impl Fn([i64; 2]) -> [i64; 2]) {
    let change = |field: &mut Message| {
        let now = field
            .message("text.position")
            .map(point)
            .unwrap_or_default();
        let [x, y] = to(now);
        field
            .set("text.position.x_nm", x)
            .set("text.position.y_nm", y);
    };
    for name in FIELDS {
        if let Some(field) = symbol.message_mut(name) {
            change(field);
        }
    }
    for field in symbol.messages_mut("user_fields") {
        change(field);
    }
}

/// Sets a field by its name in KiCad; without a text the field goes.
fn set_field(symbol: &mut Message, name: &str, text: Option<&str>) -> Result<(), ApiError> {
    let own = match name {
        "Reference" => Some("reference_field"),
        "Value" => Some("value_field"),
        "Footprint" => Some("footprint_field"),
        "Datasheet" => Some("datasheet_field"),
        "Description" => Some("description_field"),
        _ => None,
    };
    if let Some(field) = own {
        let text = text.ok_or_else(|| invalid(format!("the field {name} cannot be deleted")))?;
        symbol.set(&format!("{field}.text.text"), text);
        return Ok(());
    }
    let Some(text) = text else {
        let others: Vec<_> = symbol
            .messages("user_fields")
            .filter(|f| f.text("name") != name)
            .cloned()
            .collect();
        symbol.clear("user_fields");
        for field in others {
            symbol.push("user_fields", field);
        }
        return Ok(());
    };
    let known = symbol
        .messages_mut("user_fields")
        .find(|f| f.text("name") == name);
    if let Some(field) = known {
        field.set("text.text", text);
        return Ok(());
    }
    // A new field is like the footprint's: hidden, on the symbol.
    let mut field = symbol
        .message("footprint_field")
        .cloned()
        .unwrap_or_else(|| Message::new("schematic.types.SchematicField"));
    let place = symbol.message("position").cloned();
    field
        .set("name", name)
        .set("text.text", text)
        .set("visible", false);
    if let Some(place) = place {
        field.set("text.position", place);
    }
    symbol.push("user_fields", field);
    Ok(())
}

/// Puts nets on pins: labels, power symbols and no-connect marks.
pub(super) struct Connector<'a> {
    placed: &'a Placed,
    label_kind: &'a str,
    power_library: &'a str,
    stub: i64,
    /// The power symbol of each net, `None` for a net that has none.
    power: BTreeMap<String, Option<Message>>,
    highest: BTreeMap<String, u32>,
    in_library: Option<BTreeSet<String>>,
}

impl<'a> Connector<'a> {
    pub(super) fn new(placed: &'a Placed, args: &Args<'a>) -> Result<Self, ApiError> {
        let kinds = ["local", "global", "hierarchical"];
        let label_kind = choice(args, "label_kind", &kinds)?.unwrap_or("local");
        let power_library = args.text("power_library")?.unwrap_or("power");
        Ok(Self {
            placed,
            label_kind,
            power_library,
            stub: nm(length(args, "stub")?.unwrap_or(0.0)).max(0),
            power: BTreeMap::new(),
            highest: placed.highest(),
            in_library: None,
        })
    }

    /// The next free reference for a prefix such as `R`.
    fn next(&mut self, prefix: &str) -> String {
        let highest = self.highest.entry(prefix.to_owned()).or_insert(0);
        *highest = highest.saturating_add(1);
        if prefix.starts_with('#') {
            format!("{prefix}{highest:02}")
        } else {
            format!("{prefix}{highest}")
        }
    }

    /// The power symbol of a net: one like those already placed, else the library's.
    fn power_symbol(&mut self, net: &str) -> Result<Option<Message>, ApiError> {
        if let Some(known) = self.power.get(net) {
            return Ok(known.clone());
        }
        let used = self.placed.symbols.iter().map(|s| &s.1).find(|s| {
            field_text(s, "value_field") == net
                && s.enumeration("definition.type") == "SST_GLOBAL_POWER"
                && pins_of(s).len() == 1
        });
        let symbol = if let Some(used) = used {
            let mut symbol = used.clone();
            symbol.clear("id").clear("path");
            Some(symbol)
        } else {
            if self.in_library.is_none() {
                let client = self.placed.schematic.client();
                let library = [self.power_library];
                load_libraries(client, LibraryType::Symbol);
                // A library that is not there has no symbols: labels are used.
                let items = client.library_items(LibraryType::Symbol, &library);
                let items = items.unwrap_or_default().into_iter();
                self.in_library = Some(items.map(|(_, name)| name).collect());
            }
            let there = self.in_library.as_ref().is_some_and(|l| l.contains(net));
            let root = self.placed.schematic.on(&self.placed.sheets[0]);
            let id = format!("{}:{net}", self.power_library);
            if there {
                Some(template(&root, &id, [0.0, 0.0], 0, 1)?)
            } else {
                None
            }
        };
        self.power.insert(net.to_owned(), symbol.clone());
        Ok(symbol)
    }

    /// The items that put `net` on a pin.
    pub(super) fn connect(
        &mut self,
        pin: &Pin,
        net: &str,
        kind: Option<&str>,
    ) -> Result<Vec<Message>, ApiError> {
        let [dx, dy] = STEPS[pin.away];
        let end = [pin.at[0] + dx * self.stub, pin.at[1] + dy * self.stub];
        let mut out = Vec::new();
        if self.stub > 0 {
            out.push(wire(pin.at, end));
        }
        let power = match kind {
            None | Some("power") => self.power_symbol(net)?,
            _ => None,
        };
        if let Some(mut symbol) = power {
            let old = symbol.message("position").map(point).unwrap_or_default();
            symbol
                .set("position.x_nm", end[0])
                .set("position.y_nm", end[1]);
            let turned = turned_to(&symbol, pin.away);
            symbol.set("transform.orientation", orientation(turned)?);
            symbol
                .clear("transform.mirror_x")
                .clear("transform.mirror_y");
            move_fields(&mut symbol, |[x, y]| {
                [x - old[0] + end[0], y - old[1] + end[1]]
            });
            let prefix = split_reference(reference(&symbol))
                .map_or("#PWR", |(p, _)| p)
                .to_owned();
            let next = self.next(if prefix.is_empty() { "#PWR" } else { &prefix });
            symbol.set("reference_field.text.text", next);
            out.push(symbol);
            return Ok(out);
        }
        if kind == Some("power") {
            return Err(invalid(format!(
                "the library {} has no power symbol {net}",
                self.power_library
            )));
        }
        let kind = kind.unwrap_or(self.label_kind);
        out.push(label(kind, net, end, pin.away, shape_of(&pin.kind)));
        Ok(out)
    }
}

/// The angle at which the body of a one-pin symbol lies in direction `away`.
fn turned_to(symbol: &Message, away: usize) -> u16 {
    let mut trial = symbol.clone();
    trial
        .clear("transform.mirror_x")
        .clear("transform.mirror_y");
    let fits = |angle: &u16| {
        let mut trial = trial.clone();
        trial.set(
            "transform.orientation",
            orientation(*angle).unwrap_or("SSO_0"),
        );
        // The pin leads away from the body, so the body is on the other side.
        pins_of(&trial)
            .first()
            .is_some_and(|p| (p.away + 2) % 4 == away)
    };
    [0, 90, 180, 270].into_iter().find(fits).unwrap_or(0)
}

const SHAPES: [&str; 5] = ["input", "output", "bidirectional", "tristate", "passive"];

pub(super) fn shape_of(pin: &str) -> &'static str {
    match pin {
        "input" => "SLSH_INPUT",
        "output" => "SLSH_OUTPUT",
        "bidirectional" => "SLSH_BIDI",
        "tristate" => "SLSH_TRISTATE",
        _ => "SLSH_PASSIVE",
    }
}

fn wire(from: [i64; 2], to: [i64; 2]) -> Message {
    Message::new("schematic.types.SchematicLine")
        .with("start.x_nm", from[0])
        .with("start.y_nm", from[1])
        .with("end.x_nm", to[0])
        .with("end.y_nm", to[1])
        .with("type", "SLT_WIRE")
}

pub(super) fn label(kind: &str, net: &str, place: [i64; 2], away: usize, shape: &str) -> Message {
    let name = match kind {
        "global" => "schematic.types.GlobalLabel",
        "hierarchical" => "schematic.types.HierarchicalLabel",
        _ => "schematic.types.LocalLabel",
    };
    let spin = ["SLSS_RIGHT", "SLSS_UP", "SLSS_LEFT", "SLSS_BOTTOM"][away];
    let mut label = Message::new(name)
        .with("position.x_nm", place[0])
        .with("position.y_nm", place[1])
        .with("text.position.x_nm", place[0])
        .with("text.position.y_nm", place[1])
        .with("text.text", net)
        .with("text.attributes.size", vector(1.27, 1.27))
        .with("text.attributes.visible", true)
        .with("spin_style", spin);
    if label.has_field("shape") {
        label.set("shape", shape);
    }
    label
}

fn no_connect(place: [i64; 2]) -> Message {
    Message::new("schematic.types.NoConnectMarker")
        .with("position.x_nm", place[0])
        .with("position.y_nm", place[1])
}

/// The highest unit of a symbol that is looked for; KiCad's own symbols have far fewer.
const MAX_UNIT: u32 = 10_000;

fn place_symbols(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(to_edit(kicad, args)?)?;
    if placed.sheets.is_empty() {
        return Err(invalid("the schematic has no sheet"));
    }
    let mut connector = Connector::new(&placed, args)?;
    let mut taken: BTreeSet<(String, i64)> = placed
        .symbols
        .iter()
        .map(|(_, s)| (reference(s).to_owned(), s.int("unit.unit").max(1)))
        .collect();
    let mut by_sheet: BTreeMap<usize, Vec<Message>> = BTreeMap::new();
    let mut report = Vec::new();
    let symbols = args.objects("symbols")?;
    // The free numbers start after those the call itself gives.
    for one in &symbols {
        if let Some((prefix, number)) = one.text("reference")?.and_then(split_reference) {
            let highest = connector.highest.entry(prefix.to_owned()).or_insert(0);
            *highest = number.max(*highest);
        }
    }
    for one in symbols {
        let id = one.needs_text("library_id")?;
        let [x, y] = place_of(&one, id)?;
        let at_sheet = placed.sheet(one.text("sheet")?)?;
        let on = placed.schematic.on(&placed.sheets[at_sheet]);
        let angle = quarter_turn(&one)?.unwrap_or(0);
        let unit = integer(&one, "unit", 1..=MAX_UNIT)?.unwrap_or(1);
        let mut symbol = template(&on, id, [x, y], angle, unit)?;
        if i64::from(unit) > symbol.int("definition.unit_count").max(1) {
            return Err(invalid(format!("{id} has no unit {unit}")));
        }
        if let Some(axis) = one.text("mirror")? {
            mirror(&mut symbol, axis)?;
        }
        let name = if let Some(name) = one.text("reference")? {
            check_reference(name)?;
            name.to_owned()
        } else {
            let prefix = field_text(&symbol, "reference_field");
            let prefix = prefix.trim_end_matches(|c: char| c == '?' || c.is_ascii_digit());
            connector.next(if prefix.is_empty() { "U" } else { prefix })
        };
        if !taken.insert((name.clone(), unit.into())) {
            return Err(invalid(format!("{name} is placed already")));
        }
        set_field(&mut symbol, "Reference", Some(&name))?;
        for (key, field) in [("value", "Value"), ("footprint", "Footprint")] {
            if let Some(text) = one.text(key)? {
                set_field(&mut symbol, field, Some(text))?;
            }
        }
        if let Some(fields) = one.object("fields")? {
            check_fields(&fields, "reference")?;
            for field in fields.0.keys() {
                set_field(&mut symbol, field, Some(fields.needs_text(field)?))?;
            }
        }
        if let Some(dnp) = one.flag("dnp")? {
            symbol.set("attributes.do_not_populate", dnp);
        }
        let pins = pins_of(&symbol);
        let find = |number: &str| {
            let pin = find_pin(&pins, number);
            pin.ok_or_else(|| {
                let all: Vec<_> = pins.iter().map(|p| p.number.as_str()).collect();
                invalid(format!(
                    "{id} has no pin {number}; its pins are {}",
                    all.join(" ")
                ))
            })
        };
        let mut items = Vec::new();
        let mut wanted = Wanted::default();
        if let Some(nets) = one.object("connect")? {
            for number in nets.0.keys() {
                let pin = find(number)?;
                let net = nets.needs_text(number)?;
                // Stacked pins share one end.
                let what = format!("pin {number} of {id}");
                if wanted.first(&what, at_sheet, &pin, None, Some((net, None)))? {
                    items.extend(connector.connect(&pin, net, None)?);
                }
            }
        }
        for number in one.texts("no_connect")? {
            let pin = find(number)?;
            let what = format!("pin {number} of {id}");
            if wanted.first(&what, at_sheet, &pin, None, None)? {
                items.push(no_connect(pin.at));
            }
        }
        let rows: Vec<_> = pins.iter().map(|p| pin_row(p, None)).collect();
        report.push(
            json!({ "reference": name, "sheet": placed.sheets[at_sheet].names, "pins": rows }),
        );
        let all = by_sheet.entry(at_sheet).or_default();
        all.push(symbol);
        all.extend(items);
    }
    if by_sheet.is_empty() {
        return Err(invalid("there are no symbols to place"));
    }
    step(&placed.schematic, args, "Place symbols", || {
        let mut made = 0;
        for (sheet, items) in &by_sheet {
            let on = placed.schematic.on(&placed.sheets[*sheet]);
            made += on.create(items)?.len();
        }
        Ok(json!({ "placed": report, "created_items": made }))
    })
}

/// What one call puts on places and nets, so that it does not join two nets itself. A net has the kind
/// of its label with it; `None` marks a pin that is not connected.
#[derive(Default)]
struct Wanted<'a> {
    places: BTreeMap<(usize, [i64; 2]), Want<'a>>,
    nets: BTreeMap<String, Want<'a>>,
}

type Want<'a> = Option<(&'a str, Option<&'a str>)>;

impl<'a> Wanted<'a> {
    /// Whether this is new. The same again is not; something else is an error. `net` is the net the
    /// pin is on already, without a name of its own.
    fn first(
        &mut self,
        what: &str,
        sheet: usize,
        pin: &Pin,
        net: Option<&str>,
        want: Want<'a>,
    ) -> Result<bool, ApiError> {
        let place = (sheet, pin.at);
        let known = self.places.get(&place);
        let known = known.or_else(|| self.nets.get(net?)).copied();
        if known.is_some_and(|known| known != want) {
            let show = |want: Want| match want {
                Some((net, Some(kind))) => format!("the {kind} net {net}"),
                Some((net, None)) => format!("the net {net}"),
                None => "no net".to_owned(),
            };
            return Err(invalid(format!(
                "{what} cannot get {}: this call gives {} to what it is connected to",
                show(want),
                show(known.flatten())
            )));
        }
        self.places.insert(place, want);
        if let Some(net) = net {
            self.nets.insert(net.to_owned(), want);
        }
        Ok(known.is_none())
    }
}

/// Whether a pin on the net `now` is on the one a label on `sheet` would draw. A label that holds for
/// the whole schematic draws `net` itself. Another has the names of its sheet in front, or those of a
/// sheet further up when the net comes in through sheet pins.
fn is_on(now: &str, net: &str, sheet: &Sheet, everywhere: bool) -> bool {
    now == net
        || !everywhere
            && now
                .strip_suffix(net)
                .is_some_and(|above| above.ends_with('/') && sheet.names.starts_with(above))
}

fn connect_pins(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(to_edit(kicad, args)?)?;
    let nets = pin_nets(&placed.schematic)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for net in nets.values() {
        *counts.entry(net).or_default() += 1;
    }
    let mut connector = Connector::new(&placed, args)?;
    let mut by_sheet: BTreeMap<usize, Vec<Message>> = BTreeMap::new();
    let mut kept = Vec::new();
    let (connections, wires) = (args.objects("connections")?, args.objects("wires")?);
    if connections.is_empty() && wires.is_empty() {
        return Err(invalid("there are no connections and no wires to add"));
    }
    let mut wanted = Wanted::default();
    // Where the call itself asks for a connection.
    let mut meant: BTreeSet<(usize, [i64; 2])> = BTreeSet::new();
    for one in connections {
        let (name, number) = (one.needs_text("reference")?, one.needs_text("pin")?);
        let (sheet, pin) = placed.pin(name, number)?;
        let on = nets.get(&(placed.sheets[sheet].path.clone(), pin.id.clone()));
        let on = on.map(String::as_str).filter(|n| !n.is_empty());
        let now = on.filter(|n| {
            !n.starts_with("unconnected-") && (counts[n] > 1 || !n.starts_with("Net-("))
        });
        let what = format!("{name}.{number}");
        let items = if one.flag("no_connect")? == Some(true) {
            if let Some(now) = now {
                return Err(invalid(format!("{what} is connected to {now}")));
            }
            if !wanted.first(&what, sheet, &pin, on, None)? {
                continue;
            }
            vec![no_connect(pin.at)]
        } else {
            let net = one.needs_text("net")?;
            let kinds = ["global", "local", "hierarchical", "power"];
            let kind = choice(&one, "kind", &kinds)?;
            if net.trim().is_empty() {
                return Err(invalid(format!("the net for {what} has no name")));
            }
            if let Some(now) = now.filter(|n| !n.starts_with("Net-(")) {
                let near = is_on(now, net, &placed.sheets[sheet], false);
                let everywhere = near
                    && match kind {
                        Some(kind) => ["global", "power"].contains(&kind),
                        None => {
                            connector.label_kind == "global"
                                || connector.power_symbol(net)?.is_some()
                        }
                    };
                if !near || !is_on(now, net, &placed.sheets[sheet], everywhere) {
                    return Err(invalid(format!(
                        "{what} is on {now}: delete what connects it first"
                    )));
                }
                kept.push(what);
                continue;
            }
            if !wanted.first(&what, sheet, &pin, on, Some((net, kind)))? {
                // The same place or wire: one label is enough.
                kept.push(what);
                continue;
            }
            connector.connect(&pin, net, kind)?
        };
        meant.insert((sheet, pin.at));
        by_sheet.entry(sheet).or_default().extend(items);
    }
    let points_on = placed.sheet(args.text("sheet")?)?;
    for one in wires {
        let end = |key: &str| {
            let end = one
                .object(key)?
                .ok_or_else(|| invalid("a wire has no from or to"))?;
            if let Some(name) = end.text("reference")? {
                let (sheet, pin) = placed.pin(name, end.needs_text("pin")?)?;
                return Ok((Some(sheet), pin.at, Some(pin.away)));
            }
            match (length(&end, "x")?, length(&end, "y")?) {
                (Some(x), Some(y)) => Ok((None, [nm(x), nm(y)], None)),
                _ => Err(invalid("the end of a wire is a pin or a point")),
            }
        };
        let ((sheet_a, a, away_a), (sheet_b, b, away_b)) = (end("from")?, end("to")?);
        if let (Some(a), Some(b)) = (sheet_a, sheet_b)
            && a != b
        {
            return Err(invalid(
                "a wire cannot go from one sheet to another: use a label",
            ));
        }
        let sheet = sheet_a.or(sheet_b).unwrap_or(points_on);
        if a == b {
            return Err(invalid(format!("a wire goes from {} to itself", at(a))));
        }
        let of = |end| wanted.places.get(&(sheet, end));
        if let (Some(one), Some(other)) = (of(a), of(b))
            && one != other
        {
            return Err(invalid(format!(
                "a wire from {} to {} joins what this call puts on different nets",
                at(a),
                at(b)
            )));
        }
        meant.extend([(sheet, a), (sheet, b)]);
        let items = by_sheet.entry(sheet).or_default();
        if a[0] == b[0] || a[1] == b[1] {
            items.push(wire(a, b));
            continue;
        }
        // Leave the first pin, or reach the last one, along its direction.
        let level = match (away_a, away_b) {
            (Some(away), _) => away % 2 == 0,
            (None, Some(away)) => away % 2 == 1,
            (None, None) => true,
        };
        let bend = if level { [b[0], a[1]] } else { [a[0], b[1]] };
        items.extend([wire(a, bend), wire(bend, b)]);
    }
    if by_sheet.values().all(Vec::is_empty) {
        return Ok(json!({ "applied": false, "already_connected": kept }));
    }
    let over = pins_under(&placed, &by_sheet, &meant);
    for (sheet, items) in &mut by_sheet {
        let dots = junctions(&placed, *sheet, items)?;
        items.extend(dots);
    }
    step(&placed.schematic, args, "Connect pins", || {
        let mut made = Vec::new();
        for (sheet, items) in &by_sheet {
            let on = placed.schematic.on(&placed.sheets[*sheet]);
            made.extend(on.create(items)?);
        }
        let mut out = json!({ "created": rows(&made), "already_connected": kept });
        if !over.is_empty() {
            out["wires_over_pins"] = json!(over);
        }
        Ok(out)
    })
}

/// A wire's ends.
fn wire_ends(item: &Message) -> Option<([i64; 2], [i64; 2])> {
    let end = |f: &str| item.message(f).map(point).unwrap_or_default();
    (item.kind() == "SchematicLine" && item.enumeration("type") == "SLT_WIRE")
        .then(|| (end("start"), end("end")))
}

/// The pins that new wires run over although nothing asked to connect them.
fn pins_under(
    placed: &Placed,
    new: &BTreeMap<usize, Vec<Message>>,
    meant: &BTreeSet<(usize, [i64; 2])>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (sheet, symbol) in &placed.symbols {
        let wires = new.get(sheet).into_iter().flatten().filter_map(wire_ends);
        let wires: Vec<_> = wires.collect();
        if wires.is_empty() {
            continue;
        }
        for pin in pins_of(symbol) {
            if !meant.contains(&(*sheet, pin.at)) && wires.iter().any(|w| touches(*w, pin.at)) {
                out.insert(format!("{}.{}", reference(symbol), pin.number));
            }
        }
    }
    out
}

/// The junctions new wires need: where three ends meet, or an end lies on a wire.
fn junctions(placed: &Placed, sheet: usize, new: &[Message]) -> Result<Vec<Message>, ApiError> {
    let on = placed.schematic.on(&placed.sheets[sheet]);
    let mut wires: Vec<_> = on
        .items(&["KOT_SCH_LINE"])?
        .iter()
        .filter_map(wire_ends)
        .collect();
    let added: Vec<_> = new.iter().filter_map(wire_ends).collect();
    if added.is_empty() {
        return Ok(Vec::new());
    }
    wires.extend(&added);
    let there: BTreeSet<_> = on
        .items(&["KOT_SCH_JUNCTION"])?
        .iter()
        .filter_map(|j| j.message("position").map(point))
        .collect();
    let symbols = placed.symbols.iter().filter(|(s, _)| *s == sheet);
    let pins: Vec<_> = symbols
        .flat_map(|(_, s)| pins_of(s))
        .map(|p| p.at)
        .collect();
    // Any wire's end counts: a new wire may pass over the end of an old one.
    let ends: BTreeSet<_> = wires.iter().flat_map(|(a, b)| [*a, *b]).collect();
    let near_new = |p: &[i64; 2]| added.iter().any(|w| touches(*w, *p));
    let out = ends
        .into_iter()
        .filter(near_new)
        .filter(|p| !there.contains(p));
    let out = out.filter(|p| {
        let ending = wires.iter().filter(|(a, b)| a == p || b == p).count();
        let passing = wires
            .iter()
            .filter(|w| touches(**w, *p) && w.0 != *p && w.1 != *p)
            .count();
        ending + 2 * passing + pins.iter().filter(|e| *e == p).count() >= 3
    });
    Ok(out
        .map(|[x, y]| {
            Message::new("schematic.types.Junction")
                .with("position.x_nm", x)
                .with("position.y_nm", y)
        })
        .collect())
}

/// Whether a point is on a line, its ends included.
pub(super) fn touches((a, b): ([i64; 2], [i64; 2]), p: [i64; 2]) -> bool {
    let cross = i128::from(b[0] - a[0]) * i128::from(p[1] - a[1])
        - i128::from(b[1] - a[1]) * i128::from(p[0] - a[0]);
    let between = |i: usize| (a[i].min(b[i])..=a[i].max(b[i])).contains(&p[i]);
    cross == 0 && between(0) && between(1)
}

/// Checks the references that symbols are to have: a new one is not that of another part.
fn check_renamed(placed: &Placed, changed: &BTreeMap<usize, Message>) -> Result<(), ApiError> {
    let unit = |s: &Message| s.int("unit.unit").max(1);
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (at, (_, old)) in placed.symbols.iter().enumerate() {
        let name = reference(changed.get(&at).unwrap_or(old));
        by_name.entry(name).or_default().push(at);
    }
    for (at, symbol) in changed {
        let (new, old) = (reference(symbol), reference(&placed.symbols[*at].1));
        if new == old {
            continue;
        }
        let others = by_name.get(new).into_iter().flatten();
        for other in others.filter(|o| *o != at) {
            let its = &placed.symbols[*other].1;
            // Units of one part have one reference; without a number each may be a part.
            let same = reference(its) == old
                && (split_reference(old).is_some() || unit(its) != unit(symbol));
            if !same {
                return Err(invalid(format!("{new} would be used twice")));
            }
        }
    }
    Ok(())
}

fn edit_symbols(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(to_edit(kicad, args)?)?;
    let id_of = |at: usize| item_id(&placed.symbols[at].1);
    let mut changed: BTreeMap<usize, Message> = BTreeMap::new();
    // What goes to KiCad. A sheet that is used twice has one drawing, which is changed once.
    let mut sent: BTreeSet<usize> = BTreeSet::new();
    let mut also: BTreeSet<&str> = BTreeSet::new();
    let mut moved_pins = Vec::new();
    for change in args.objects("changes")? {
        let mut names = change.texts("references")?;
        if let Some(name) = change.text("reference")? {
            placed.part(name)?;
            names.push(name);
        }
        let found = placed.named(&names)?;
        if found.is_empty() {
            return Err(invalid("a change names no symbol"));
        }
        let parts: BTreeSet<_> = found
            .iter()
            .map(|i| reference(&placed.symbols[*i].1))
            .collect();
        if let Some(new) = change.text("new_reference")? {
            check_reference(new)?;
            let several = found.iter().map(|i| id_of(*i)).collect::<BTreeSet<_>>();
            let numbered = parts.iter().all(|p| split_reference(p).is_some());
            if parts.len() > 1 || several.len() > 1 && !numbered {
                return Err(invalid("new_reference is for one part at a time"));
            }
        }
        if let Some(fields) = change.object("fields")? {
            check_fields(&fields, "new_reference")?;
        }
        let given = |keys: &[&str]| keys.iter().any(|k| change.get(k).is_some());
        let ids: BTreeSet<_> = found.iter().map(|i| id_of(*i)).collect();
        if given(&["x", "y", "angle", "mirror"]) && ids.len() > 1 {
            return Err(invalid(
                "x, y, angle and mirror are for one symbol: give its id",
            ));
        }
        if given(&["x", "y", "dx", "dy", "angle", "mirror"]) {
            let mut there = BTreeSet::new();
            for at_symbol in 0..placed.symbols.len() {
                if !ids.contains(id_of(at_symbol)) {
                    continue;
                }
                let old = &placed.symbols[at_symbol].1;
                let symbol = changed.entry(at_symbol).or_insert_with(|| old.clone());
                move_symbol(symbol, &change)?;
                if !there.insert(id_of(at_symbol)) {
                    also.insert(&placed.sheets[placed.symbols[at_symbol].0].names);
                }
            }
            let mut first = BTreeSet::new();
            sent.extend(found.iter().filter(|i| first.insert(id_of(**i))));
        }
        // Values belong to the part: to every unit of it, whichever one was named. Without a number
        // the parts cannot be told apart.
        let of_part = given(&[
            "new_reference",
            "value",
            "footprint",
            "datasheet",
            "fields",
            "library_id",
        ]);
        let whole: Vec<_> = (0..placed.symbols.len())
            .filter(|i| {
                let name = reference(&placed.symbols[*i].1);
                found.contains(i)
                    || of_part && split_reference(name).is_some() && parts.contains(name)
            })
            .collect();
        let definition = match change.text("library_id")? {
            Some(id) => {
                let (library, name) = library_id(id)?;
                let client = placed.schematic.client();
                load_libraries(client, LibraryType::Symbol);
                let items = [(library, name)];
                let found = client.library_definitions(
                    LibraryType::Symbol,
                    &items,
                    Some(&placed.schematic),
                )?;
                let found = found.into_iter().next();
                let found = found.ok_or_else(|| invalid(format!("KiCad does not give {id}")))?;
                Some((library, name, found))
            }
            None => None,
        };
        let more = of_part
            || given(&[
                "dnp",
                "exclude_from_bom",
                "exclude_from_board",
                "exclude_from_simulation",
                "locked",
            ]);
        for at_symbol in whole.into_iter().filter(|_| more) {
            sent.insert(at_symbol);
            let old = &placed.symbols[at_symbol].1;
            let symbol = changed.entry(at_symbol).or_insert_with(|| old.clone());
            change_symbol(symbol, &change)?;
            if let Some((library, name, definition)) = &definition {
                if symbol.int("unit.unit") > definition.int("unit_count").max(1) {
                    return Err(invalid(format!("{library}:{name} has fewer units")));
                }
                let before = pins_of(symbol);
                symbol
                    .set("definition", definition.clone())
                    .set("lib_id.library_nickname", *library)
                    .set("lib_id.entry_name", *name);
                let after = pins_of(symbol);
                for pin in &before {
                    let now = find_pin(&after, &pin.number);
                    if now.as_ref().is_none_or(|n| n.at != pin.at) {
                        moved_pins.push(
                            json!({ "pin": format!("{}.{}", reference(symbol), pin.number),
                            "was": at(pin.at), "now": now.map(|n| at(n.at)) }),
                        );
                    }
                }
            }
        }
        if !more && !given(&["x", "y", "dx", "dy", "angle", "mirror"]) {
            return Err(invalid(format!(
                "a change of {} says nothing to change",
                names.join(" ")
            )));
        }
    }
    check_renamed(&placed, &changed)?;
    if sent.is_empty() {
        return Err(invalid("there is nothing to change"));
    }
    let items: Vec<_> = changed
        .into_iter()
        .filter(|(at, _)| sent.contains(at))
        .map(|(_, symbol)| symbol)
        .collect();
    step(&placed.schematic, args, "Edit symbols", || {
        let done = update(&placed.schematic, args, items)?;
        let mut out = json!({ "symbols": rows(&done) });
        if !moved_pins.is_empty() {
            out["moved_pins"] = json!(moved_pins);
        }
        if !also.is_empty() {
            // The same drawing is on these sheets too.
            out["moved_on_sheets_too"] = json!(also);
        }
        Ok(out)
    })
}

/// Where a point goes when a symbol at `center` that is mirrored or not turns by quarters.
fn turned([x, y]: [i64; 2], [cx, cy]: [i64; 2], quarters: usize, mirrored: bool) -> [i64; 2] {
    let (mut dx, mut dy) = (x - cx, y - cy);
    // A mirror turns the other way round.
    let quarters = if mirrored { 4 - quarters % 4 } else { quarters };
    for _ in 0..quarters % 4 {
        (dx, dy) = (dy, -dx);
    }
    [cx + dx, cy + dy]
}

fn move_symbol(symbol: &mut Message, change: &Args) -> Result<(), ApiError> {
    let [x, y] = symbol.message("position").map(point).unwrap_or_default();
    let to = |now: i64, set: &str, add: &str| {
        let to = length(change, set)?.map_or(now, nm) + length(change, add)?.map_or(0, nm);
        if to.abs() > nm(MAX_LENGTH) {
            return Err(invalid(format!(
                "{set} is beyond KiCad's range of ±{MAX_LENGTH} mm"
            )));
        }
        Ok::<_, ApiError>(to)
    };
    let [dx, dy] = [to(x, "x", "dx")? - x, to(y, "y", "dy")? - y];
    if [dx, dy] != [0, 0] {
        symbol
            .set("position.x_nm", x + dx)
            .set("position.y_nm", y + dy);
        move_fields(symbol, |[x, y]| [x + dx, y + dy]);
    }
    if let Some(angle) = quarter_turn(change)? {
        let before = quarters(symbol);
        symbol.set("transform.orientation", orientation(angle)?);
        // The fields keep their place on the symbol.
        let by = (4 + quarters(symbol) - before) % 4;
        let mirrored = symbol.flag("transform.mirror_x") != symbol.flag("transform.mirror_y");
        let center = [x + dx, y + dy];
        if by != 0 {
            move_fields(symbol, |field| turned(field, center, by, mirrored));
        }
    }
    match change.text("mirror")? {
        Some("none") => {
            for (axis, field) in [("x", "transform.mirror_x"), ("y", "transform.mirror_y")] {
                if symbol.flag(field) {
                    mirror(symbol, axis)?;
                }
            }
        }
        Some(axis) => {
            let field = format!("transform.mirror_{axis}");
            if !["x", "y"].contains(&axis) || !symbol.flag(&field) {
                mirror(symbol, axis)?;
            }
        }
        None => {}
    }
    Ok(())
}

fn change_symbol(symbol: &mut Message, change: &Args) -> Result<(), ApiError> {
    for (key, field) in [
        ("new_reference", "Reference"),
        ("value", "Value"),
        ("footprint", "Footprint"),
        ("datasheet", "Datasheet"),
    ] {
        if let Some(text) = change.text(key)? {
            set_field(symbol, field, Some(text))?;
        }
    }
    if let Some(fields) = change.object("fields")? {
        for name in fields.0.keys() {
            set_field(symbol, name, fields.text(name)?)?;
        }
    }
    for (key, field) in [
        ("dnp", "do_not_populate"),
        ("exclude_from_bom", "exclude_from_bill_of_materials"),
        ("exclude_from_board", "exclude_from_board"),
        ("exclude_from_simulation", "exclude_from_simulation"),
    ] {
        if let Some(value) = change.flag(key)? {
            symbol.set(&format!("attributes.{field}"), value);
        }
    }
    if let Some(locked) = change.flag("locked")? {
        symbol.set("locked", lock(locked));
    }
    Ok(())
}

/// The sheets' files, for the checks a new sheet or a change of a file needs.
pub(super) struct SheetFiles {
    folder: PathBuf,
    /// Each sheet's file from the project's folder, or an absolute path outside of it.
    of: Vec<PathBuf>,
    /// The files that this call gives to new sheets.
    new: BTreeSet<String>,
}

impl SheetFiles {
    pub(super) fn new(schematic: &Schematic, sheets: &[Sheet]) -> Self {
        let folder = plain(&schematic.folder());
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut of = Vec::new();
        for sheet in sheets {
            // A sheet's file is named from its parent's folder.
            folders.truncate(sheet.depth);
            let base = folders.last().cloned().unwrap_or_default();
            let name = sheet.file.replace('\\', "/");
            let file = match name.strip_prefix("${KIPRJMOD}/") {
                Some(inside) => plain(Path::new(inside)),
                None => plain(&folder.join(base).join(&name)),
            };
            let file = match file.strip_prefix(&folder) {
                Ok(inside) => inside.to_owned(),
                Err(_) => file,
            };
            folders.push(file.parent().map(PathBuf::from).unwrap_or_default());
            of.push(file);
        }
        Self {
            folder,
            of,
            new: BTreeSet::new(),
        }
    }

    /// The file of a sheet.
    pub(super) fn path(&self, sheet: usize) -> PathBuf {
        self.folder.join(&self.of[sheet])
    }

    /// What two names of one file have in common. Case does not count, as on Windows and macOS.
    fn key(&self, path: &Path) -> String {
        real(&self.folder.join(path))
            .to_string_lossy()
            .to_lowercase()
    }

    pub(super) fn same(&self, one: usize, other: usize) -> bool {
        self.key(&self.of[one]) == self.key(&self.of[other])
    }

    /// Whether other sheets use the same file.
    pub(super) fn is_shared(&self, sheet: usize) -> bool {
        (0..self.of.len()).any(|s| s != sheet && self.same(s, sheet))
    }

    /// Checks that a new sheet below `parent` can have this file, named from the project's folder, and
    /// returns the name for its symbol, from the parent's folder. KiCad gives a sheet whose file
    /// another one uses an empty page of its own, and saving it would overwrite that file.
    pub(super) fn new_file(
        &mut self,
        schematic: &Schematic,
        parent: usize,
        given: &str,
    ) -> Result<String, ApiError> {
        let name = given.replace('\\', "/");
        let path = plain(&project_path(schematic, &name)?);
        let ends = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("kicad_sch"));
        if !ends || name.ends_with('/') {
            return Err(invalid(format!("{given} is not a .kicad_sch file")));
        }
        if !inside(&self.folder, &path) {
            return Err(invalid(format!(
                "{given} is outside the project's folder: a link leads there"
            )));
        }
        // A link that leads nowhere counts as well.
        let there = |path: &Path| {
            !std::fs::symlink_metadata(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        let key = self.key(&path);
        if there(&path) || self.of.iter().any(|f| self.key(f) == key) {
            return Err(invalid(format!(
                "{given} exists already: a new sheet needs a new file"
            )));
        }
        let file = path.strip_prefix(&self.folder).unwrap_or(&path);
        let from = self.of[parent].parent().unwrap_or(Path::new(""));
        if from.is_absolute() {
            return Err(invalid("the parent sheet's file is outside the project"));
        }
        // The same name from the parent's folder: it is not clear which one is meant.
        let other = self.folder.join(from).join(&name);
        if !from.as_os_str().is_empty() && !file.starts_with(from) && there(&other) {
            return Err(invalid(format!(
                "{given} is named from the project's folder, and {} has a file of that name: \
                 a new sheet needs a new file",
                from.display()
            )));
        }
        if !self.new.insert(key) {
            return Err(invalid(format!("{given} is given twice")));
        }
        Ok(from_folder(from, file))
    }
}

/// How a file is named from a folder, both of them named from the project's folder.
fn from_folder(folder: &Path, file: &Path) -> String {
    let text = |c: Component| c.as_os_str().to_string_lossy().into_owned();
    let (folder, file): (Vec<_>, Vec<_>) = (
        folder.components().map(text).collect(),
        file.components().map(text).collect(),
    );
    let common = folder.iter().zip(&file).take_while(|(a, b)| a == b).count();
    let up = vec!["..".to_owned(); folder.len() - common];
    [up, file[common..].to_vec()].concat().join("/")
}

/// Checks the name of a new sheet below `parent`. The names of the sheets are in the names of the nets,
/// so two of one name would join their nets by name.
pub(super) fn sheet_name(sheets: &[Sheet], parent: &Sheet, name: &str) -> Result<(), ApiError> {
    if name.trim().is_empty() || name.contains(|c: char| c == '/' || c.is_control()) {
        return Err(invalid(format!(
            "{name:?} is not a sheet's name: it is empty or has a slash or a line break"
        )));
    }
    let below = |s: &Sheet| {
        let rest = s.path.strip_prefix(&*parent.path);
        rest.and_then(|r| r.strip_prefix('/'))
            .is_some_and(|r| !r.contains('/'))
    };
    if sheets.iter().any(|s| below(s) && s.name == name) {
        return Err(invalid(format!(
            "there is a sheet {name} below {} already",
            parent.names
        )));
    }
    Ok(())
}

/// Says that a second undo step failed after the first one was made, and takes the new sheet away
/// again. When KiCad may have made the change all the same, the sheet stays: it may hold the parts.
pub(super) fn without_sheet(on: &Schematic, id: &str, e: ApiError) -> ApiError {
    if e.is_uncertain() {
        return e;
    }
    match on.commit("Remove the empty sheet", |s| s.delete(&[id])) {
        Ok(()) => e,
        Err(more) => invalid(format!("{e}; the new, empty sheet is still there: {more}")),
    }
}

pub(super) fn sheet_symbol(name: &str, file: &str, [x, y]: [f64; 2], [w, h]: [f64; 2]) -> Message {
    let field = |text: &str, y: f64, vertical: &str| {
        Message::new("schematic.types.SchematicField")
            .with("text.text", text)
            .with("text.position", vector(x, y))
            .with("text.attributes.size", vector(1.27, 1.27))
            .with("text.attributes.horizontal_alignment", "HA_LEFT")
            .with("text.attributes.vertical_alignment", vertical)
            .with("text.attributes.visible", true)
            .with("visible", true)
    };
    Message::new("schematic.types.SheetSymbol")
        .with("position", vector(x, y))
        .with("size", vector(w, h))
        .with("border_stroke.width.value_nm", nm(0.1524))
        .with("border_stroke.style", "SLS_SOLID")
        .with(
            "name_field",
            field(name, y - 0.7, "VA_BOTTOM").with("name", "Sheetname"),
        )
        .with(
            "filename_field",
            field(file, y + h + 0.6, "VA_TOP").with("name", "Sheetfile"),
        )
}

fn add_sheets(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let schematic = to_edit(kicad, args)?;
    let sheets = schematic.sheets()?;
    let mut items = Vec::new();
    let mut files = SheetFiles::new(&schematic, &sheets);
    let mut names = BTreeSet::new();
    for one in args.objects("sheets")? {
        let (name, file) = (one.needs_text("name")?, one.needs_text("file")?);
        let parent = sheet(&schematic, one.text("parent")?.unwrap_or("/"))?;
        let above = sheets.iter().position(|s| s.path == parent.path);
        let above = above.ok_or_else(|| invalid("the schematic's sheets changed: try again"))?;
        sheet_name(&sheets, &parent, name)?;
        if !names.insert((files.key(&files.of[above]), name)) {
            return Err(invalid(format!("the sheet {name} is given twice")));
        }
        let file = &files.new_file(&schematic, above, file)?;
        let [x, y] = place_of(&one, &format!("the sheet {name}"))?;
        let pins = one.objects("pins")?;
        let mut rows = [0.0_f64; 2];
        let width = length(&one, "width")?.unwrap_or(25.4).max(2.54);
        let mut made = Vec::new();
        for pin in &pins {
            let right = choice(pin, "side", &["left", "right"])? == Some("right");
            rows[usize::from(right)] += 2.54;
            let place = vector(
                if right { x + width } else { x },
                y + rows[usize::from(right)],
            );
            made.push(
                Message::new("schematic.types.SheetPin")
                    .with("position", place.clone())
                    .with("text.position", place)
                    .with("text.text", pin.needs_text("name")?)
                    .with("text.attributes.size", vector(1.27, 1.27))
                    .with("text.attributes.visible", true)
                    .with(
                        "shape",
                        shape_of(choice(pin, "shape", &SHAPES)?.unwrap_or("bidirectional")),
                    )
                    .with("side", if right { "SHS_RIGHT" } else { "SHS_LEFT" })
                    .with("spin_style", if right { "SLSS_LEFT" } else { "SLSS_RIGHT" }),
            );
        }
        let least = rows[0].max(rows[1]) + 2.54;
        let height = length(&one, "height")?.unwrap_or(12.7).max(least);
        let symbol = sheet_symbol(name, file, [x, y], [width, height]);
        items.push((parent, symbol.with_all("pins", made)));
    }
    if items.is_empty() {
        return Err(invalid("there are no sheets to add"));
    }
    step(&schematic, args, "Add sheets", || {
        let mut made = Vec::new();
        for (parent, item) in &items {
            made.extend(schematic.on(parent).create(std::slice::from_ref(item))?);
        }
        Ok(json!({ "created": rows(&made) }))
    })
}

/// `R5` as `R105`.
fn shifted(reference: &str, offset: u32) -> Option<String> {
    let (prefix, number) = split_reference(reference)?;
    Some(format!("{prefix}{}", number.saturating_add(offset)))
}

/// The largest number to add to a reference.
pub(super) const MAX_OFFSET: u32 = 1_000_000_000;

/// The number to add to references so that none is used twice.
pub(super) fn offset(
    asked: Option<u32>,
    references: &[&str],
    taken: &BTreeSet<&str>,
) -> Result<u32, ApiError> {
    let real = || references.iter().filter(|r| !r.starts_with('#'));
    let free = |offset: u32| {
        let new = real().filter_map(|r| shifted(r, offset));
        new.into_iter().all(|r| !taken.contains(r.as_str()))
    };
    match asked {
        Some(offset) if free(offset) => Ok(offset),
        Some(offset) => Err(invalid(format!(
            "with the offset {offset} a reference would be used twice"
        ))),
        None => Ok((1..1000)
            .map(|n| n * 100)
            .find(|n| free(*n))
            .unwrap_or(100_000)),
    }
}

fn copy_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(to_edit(kicad, args)?)?;
    let schematic = &placed.schematic;
    let source = placed.sheet(Some(args.needs_text("source")?))?;
    let from = &placed.sheets[source];
    if from.depth == 0 {
        return Err(invalid("a root sheet cannot be copied"));
    }
    if placed
        .sheets
        .iter()
        .any(|s| s.depth > from.depth && s.path.starts_with(&from.path))
    {
        return Err(invalid(format!(
            "{} has sheets inside; copy those one by one",
            from.names
        )));
    }
    let (name, file) = (args.needs_text("name")?, args.needs_text("file")?);
    let [x, y] = place_of(args, "the new sheet")?;
    let (parent, own) = from.path.rsplit_once('/').unwrap_or_default();
    let parent = placed.sheets.iter().find(|s| s.path == parent);
    let parent = parent.ok_or_else(|| invalid("the sheet has no parent"))?;
    sheet_name(&placed.sheets, parent, name)?;
    let above = placed.sheets.iter().position(|s| s.path == parent.path);
    let mut files = SheetFiles::new(schematic, &placed.sheets);
    let file = files.new_file(schematic, above.unwrap_or(0), file)?;
    let mut symbol = schematic
        .items_by_id(&[own])?
        .pop()
        .ok_or_else(|| invalid("KiCad does not give the sheet's symbol"))?;
    let [ox, oy] = symbol.message("position").map(point).unwrap_or_default();
    let shift = [nm(x) - ox, nm(y) - oy];
    let motion = super::super::geometry::Motion {
        center: [0, 0],
        angle: 0.0,
        shift,
    };
    super::super::geometry::try_transform(&mut symbol, &motion)?;
    symbol.clear("id").clear("path").clear("page_number");
    symbol
        .set("name_field.text.text", name)
        .set("filename_field.text.text", file);
    let rename = args.object("rename_nets")?;
    let mut unused: BTreeSet<&str> = BTreeSet::new();
    for old in rename.iter().flat_map(|r| r.0.keys()) {
        let new = rename.as_ref().map(|r| r.needs_text(old)).transpose()?;
        if new.is_some_and(|n| n.trim().is_empty()) {
            return Err(invalid(format!("rename_nets gives {old} no name")));
        }
        unused.insert(old);
    }
    let mut renamed = |old: &str| {
        unused.remove(old);
        let new = rename.as_ref().map(|r| r.text(old)).transpose()?;
        Ok::<_, ApiError>(new.flatten())
    };
    for pin in symbol.messages_mut("pins") {
        pin.clear("id");
        // The pin goes with the hierarchical label of its name.
        if let Some(new) = renamed(pin.text("text.text"))? {
            pin.set("text.text", new);
        }
    }

    let on_source: Vec<_> = placed
        .symbols
        .iter()
        .filter(|(s, _)| *s == source)
        .map(|(_, s)| s)
        .collect();
    let mut highest = placed.highest();
    let taken: BTreeSet<_> = placed.symbols.iter().map(|(_, s)| reference(s)).collect();
    let on_it: Vec<_> = on_source.iter().map(|s| reference(s)).collect();
    let offset = offset(
        integer(args, "reference_offset", 0..=MAX_OFFSET)?,
        &on_it,
        &taken,
    )?;
    let types: Vec<_> = types(&[], false)?
        .into_iter()
        .filter(|t| !["KOT_SCH_GROUP", "KOT_SCH_SHEET"].contains(t))
        .collect();
    let mut items = schematic.on(from).items(&types)?;
    let mut references = serde_json::Map::new();
    for item in &mut items {
        item.clear("id");
        match item.kind() {
            "SchematicSymbolInstance" => {
                item.clear("path");
                let old = reference(item).to_owned();
                let new = match split_reference(&old) {
                    Some((prefix, _)) if prefix.starts_with('#') => {
                        let next = highest.entry(prefix.to_owned()).or_insert(0);
                        *next = next.saturating_add(1);
                        format!("{prefix}{next:02}")
                    }
                    _ => {
                        let new = shifted(&old, offset).unwrap_or_else(|| old.clone());
                        references.insert(old, json!(new));
                        new
                    }
                };
                set_field(item, "Reference", Some(&new))?;
            }
            "LocalLabel" | "GlobalLabel" | "HierarchicalLabel" => {
                if let Some(new) = renamed(item.text("text.text"))? {
                    item.set("text.text", new);
                }
            }
            _ => {}
        }
    }
    if !unused.is_empty() {
        let unused: Vec<_> = unused.into_iter().collect();
        return Err(invalid(format!(
            "rename_nets: {} has no label {}",
            from.names,
            unused.join(" ")
        )));
    }
    let first = step(schematic, args, "Copy sheet", || {
        Ok(json!({ "sheet": rows(&schematic.on(parent).create(&[symbol])?) }))
    })?;
    if first["applied"] != json!(true) {
        return Ok(json!({ "applied": false, "items": items.len(), "references": references }));
    }
    let id = first["sheet"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let path = format!("{}/{id}", parent.path);
    let filled = schematic.sheets().and_then(|sheets| {
        let sheet = sheets.into_iter().find(|s| s.path == path);
        let sheet = sheet.ok_or_else(|| invalid("KiCad does not list the new sheet"))?;
        schematic
            .on(&sheet)
            .commit("Copy sheet: contents", |s| s.create(&items))
    });
    if let Err(e) = filled {
        // An empty sheet is not what was asked for.
        return Err(without_sheet(schematic, &id, e));
    }
    Ok(
        json!({ "applied": true, "sheet": first["sheet"][0], "items": items.len(), "references": references }),
    )
}

fn update_from_board(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let switches = [
        ("references", "", true),
        ("values", "update_values", true),
        ("footprints", "update_footprints", true),
        ("attributes", "update_attributes", true),
        ("fields", "update_other_fields", false),
        ("net_names", "update_net_names", false),
    ];
    // Only what is switched on takes the place of the default; `false` takes one away from it.
    let mut given = false;
    for (key, ..) in switches {
        given |= args.flag(key)? == Some(true);
    }
    let dry_run = args.flag("dry_run")?.unwrap_or(false);
    let mut settings =
        Message::new("common.commands.BackAnnotationSettings").with("dry_run", dry_run);
    let mut any = false;
    for (key, field, usual) in switches {
        let on = args.flag(key)?.unwrap_or(usual && !given);
        any |= on;
        if !field.is_empty() {
            settings.set(field, on);
        } else if on {
            settings.set("reference_mode", "BARM_UPDATE_REFERENCES");
        }
    }
    if !any {
        return Err(invalid(
            "everything is switched off: there is nothing to take over",
        ));
    }
    let schematic = kicad.schematic()?;
    let report = schematic.update_from_board(&kicad.board()?, &settings)?;
    Ok(json!({
        "applied": !dry_run,
        "errors": report.int("error_count"),
        "warnings": report.int("warning_count"),
        "changes": report.int("change_count"),
        "report": report.text("report").lines().collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_pin_numbers() {
        assert_eq!(numbers("[1-3,7]"), ["1", "2", "3", "7"]);
        assert_eq!(numbers("12"), ["12"]);
        assert_eq!(split_reference("#PWR012"), Some(("#PWR", 12)));
        assert_eq!(split_reference("TP"), None);
    }

    fn symbol(orientation: &str, mirror_y: bool) -> Message {
        let pin = Message::new("schematic.types.SchematicPin")
            .with("number", "1")
            .with("orientation", "SPO_RIGHT")
            .with("position", vector(-5.08, 2.54));
        let child = Message::new("schematic.types.SchematicSymbolChild").with("item", pin.pack());
        Message::new("schematic.types.SchematicSymbolInstance")
            .with("position", vector(100.0, 100.0))
            .with("transform.orientation", orientation)
            .with("transform.mirror_y", mirror_y)
            .with("definition.items", child)
    }

    /// KT-TOOLS-4.1
    #[test]
    fn pins_turn_and_mirror_with_the_symbol() {
        let end = |o: &str, m: bool| {
            let pin = pins_of(&symbol(o, m)).remove(0);
            (pin.at.map(super::super::super::to_mm), pin.away)
        };
        assert_eq!(end("SSO_0", false), ([94.92, 102.54], 2));
        assert_eq!(end("SSO_90", false), ([102.54, 105.08], 3));
        assert_eq!(end("SSO_180", false), ([105.08, 97.46], 0));
        assert_eq!(end("SSO_0", true), ([105.08, 102.54], 0));
    }

    #[test]
    fn a_point_on_a_wire() {
        assert!(touches(([0, 0], [10, 0]), [5, 0]) && touches(([0, 0], [10, 10]), [10, 10]));
        assert!(!touches(([0, 0], [10, 0]), [11, 0]) && !touches(([0, 0], [10, 0]), [5, 1]));
    }
}
