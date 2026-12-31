//! Placed symbols with their pins and fields.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Client, LibraryType, Schematic, Sheet, item_id, to_mm};
use super::items::field_text;
use super::step::{library_id, load_libraries, sheet, tried};
use super::{invalid, names};

/// A direction on a sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Along x.
    Right,
    /// Against y, which goes down.
    Up,
    /// Against x.
    Left,
    /// Along y.
    Down,
}

impl Direction {
    pub(super) const ALL: [Self; 4] = [Self::Right, Self::Up, Self::Left, Self::Down];

    /// Its name, such as `right`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Up => "up",
            Self::Left => "left",
            Self::Down => "down",
        }
    }

    /// One nanometre that way.
    pub(super) fn step(self) -> [i64; 2] {
        match self {
            Self::Right => [1, 0],
            Self::Up => [0, -1],
            Self::Left => [-1, 0],
            Self::Down => [0, 1],
        }
    }

    pub(super) fn opposite(self) -> Self {
        match self {
            Self::Right => Self::Left,
            Self::Up => Self::Down,
            Self::Left => Self::Right,
            Self::Down => Self::Up,
        }
    }

    pub(super) fn is_level(self) -> bool {
        matches!(self, Self::Right | Self::Left)
    }
}

/// A pin of a placed symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// Its id.
    pub id: String,
    /// Its number, such as `7`, or `[1-3,7]` for several in one.
    pub number: String,
    /// Its name; one without a name may have `~`.
    pub name: String,
    /// Its electrical type, such as `power_in`.
    pub kind: String,
    /// Where a wire connects.
    pub at: [i64; 2],
    /// The way from there that leads away from the symbol.
    pub away: Direction,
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

pub(in crate::live) fn quarters(symbol: &Message) -> usize {
    match symbol.enumeration("transform.orientation").as_str() {
        "SSO_90" => 1,
        "SSO_180" => 2,
        "SSO_270" => 3,
        _ => 0,
    }
}

/// The pins of a placed symbol's unit.
pub(in crate::live) fn pins_of(symbol: &Message) -> Vec<Pin> {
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
                "SPO_UP" => Direction::Up,
                "SPO_LEFT" => Direction::Left,
                "SPO_DOWN" => Direction::Down,
                _ => Direction::Right,
            };
            let to_body = placed(body.step(), symbol);
            let mut ways = Direction::ALL.into_iter();
            let away = ways.find(|way| way.opposite().step() == to_body);
            let away = away.unwrap_or(Direction::Right);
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
pub(in crate::live) fn body(symbol: &Message) -> Option<[i64; 4]> {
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

pub(in crate::live) fn reference(symbol: &Message) -> &str {
    field_text(symbol, "reference_field")
}

/// Every placed symbol with its sheet.
pub(in crate::live) struct Placed {
    pub(in crate::live) schematic: Schematic,
    pub(in crate::live) sheets: Vec<Sheet>,
    pub(in crate::live) symbols: Vec<(usize, Message)>,
}

/// This one crashes when a second unit of a part is changed through its API, and what the user did not save is lost.
const LOSES_UNITS: &str = "11.0.0-rc1";

/// Whether the KiCad of this client may crash when units of a part are changed.
fn loses_units(client: &Client) -> Result<bool, ApiError> {
    Ok(client.version()?.full.contains(LOSES_UNITS))
}

/// The kind of a placed symbol.
pub(in crate::live) const SYMBOL: &str = "SchematicSymbolInstance";

/// Gives symbols the library that KiCad 11.0.0-rc1 leaves out for a part with a copy of its library symbol for itself: there
/// it names the copy, and would write that name into the file as the library link. The text of the schematic has the link.
pub(in crate::live) fn with_library_ids(
    schematic: &Schematic,
    items: &mut [Message],
) -> Result<(), ApiError> {
    let lacks = |i: &&mut Message| {
        i.kind() == SYMBOL
            && i.text("definition.id.library_nickname").is_empty()
            && !i.text("definition.id.entry_name").is_empty()
    };
    let mut items = items.iter_mut().filter(lacks).peekable();
    if items.peek().is_none() {
        return Ok(());
    }
    let design = schematic.design()?;
    let sheets = design.schematic.iter().flat_map(|s| &s.sheets);
    let links = sheets.flat_map(|s| &s.symbols);
    let links: HashMap<_, _> = links
        .filter_map(|s| Some((s.uid.as_deref()?, s.lib_id.as_str())))
        .collect();
    for item in items {
        let link = links.get(item_id(item)).ok_or_else(|| {
            invalid(format!(
                "KiCad does not tell the library of {}, and would lose it. Nothing was sent",
                field_text(item, "reference_field")
            ))
        })?;
        // A link without a library is as KiCad gave it.
        if let Some((library, name)) = link.split_once(':') {
            for id in ["definition.id", "lib_id"] {
                item.set(&format!("{id}.library_nickname"), library)
                    .set(&format!("{id}.entry_name"), name);
            }
        }
    }
    Ok(())
}

impl Placed {
    /// Makes changed items fit to be sent. A symbol whose library symbol stays goes without it: KiCad 11.0.0-rc1 takes one
    /// that comes along for another than the library's, and forgets the library of a part with a copy for itself.
    ///
    /// # Errors
    /// When the change could crash KiCad, or would lose the library.
    pub(in crate::live) fn ready(&self, items: &mut [Message]) -> Result<(), ApiError> {
        let symbols = items.iter().filter(|i| i.kind() == SYMBOL);
        let ids: BTreeSet<_> = symbols.map(item_id).collect();
        if !ids.is_empty() && loses_units(self.schematic.client())? {
            self.check_units(&ids)?;
        }
        let all = self.symbols.iter();
        let before: HashMap<_, _> = all
            .map(|(_, s)| (item_id(s), s.message("definition")))
            .collect();
        for item in items.iter_mut().filter(|i| i.kind() == SYMBOL) {
            if before.get(item_id(item)) == Some(&item.message("definition")) {
                item.clear("definition");
            }
        }
        with_library_ids(&self.schematic, items)
    }

    /// Refuses a change of the symbols `ids` when one is a unit of a part that has others on the sheets, where
    /// [`loses_units`]. Another unit may have been changed before, by anyone, and KiCad does not tell.
    fn check_units(&self, ids: &BTreeSet<&str>) -> Result<(), ApiError> {
        let unit = |s: &Message| s.int("unit.unit").max(1);
        let mut units: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
        for (_, symbol) in &self.symbols {
            units
                .entry(field_text(symbol, "reference_field"))
                .or_default()
                .insert(unit(symbol));
        }
        let changed = self.symbols.iter().map(|(_, s)| s);
        let changed = changed.filter(|s| ids.contains(item_id(s)));
        let parts = changed.map(|s| field_text(s, "reference_field"));
        let parts: BTreeSet<_> = parts.filter(|p| units[p].len() > 1).collect();
        if parts.is_empty() {
            return Ok(());
        }
        let parts: Vec<_> = parts.into_iter().collect();
        Err(invalid(format!(
            "{} has several units, and KiCad {LOSES_UNITS} can crash and lose unsaved work when they are changed while the \
             schematic is open. Nothing was sent. Save and close the schematic, and change its file",
            parts.join(", ")
        )))
    }

    pub(in crate::live) fn read(schematic: Schematic) -> Result<Self, ApiError> {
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

    pub(in crate::live) fn sheet(&self, name: Option<&str>) -> Result<usize, ApiError> {
        let Some(name) = name else { return Ok(0) };
        let found = sheet(&self.schematic, name)?;
        let at = self.sheets.iter().position(|s| s.path == found.path);
        at.ok_or_else(|| ApiError::not_found("sheet", name))
    }

    /// The symbols that references, patterns and ids name: every unit. None is an error. A reference that
    /// is there, such as the `R?` of a part without a number, is no pattern.
    pub(in crate::live) fn named(&self, names: &[&str]) -> Result<Vec<usize>, ApiError> {
        let mut out = Vec::new();
        for name in names {
            let all = self.symbols.iter().map(|(_, s)| (reference(s), item_id(s)));
            let found = names::named(all, name);
            if found.is_empty() {
                return Err(ApiError::not_found("symbol", *name));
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
    pub(in crate::live) fn part(&self, name: &str) -> Result<Vec<usize>, ApiError> {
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
    pub(super) fn pin(&self, name: &str, number: &str) -> Result<(usize, Pin), ApiError> {
        let symbols = self.part(name)?;
        let found = symbols.iter().find_map(|at| {
            let (sheet, symbol) = &self.symbols[*at];
            find_pin(&pins_of(symbol), number).map(|p| (*sheet, p))
        });
        found.ok_or_else(|| invalid(format!("{name} has no pin {number} on a placed unit")))
    }

    /// The highest number used after each prefix of a reference.
    pub(in crate::live) fn highest(&self) -> BTreeMap<String, u32> {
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

pub(in crate::live) fn find_pin(pins: &[Pin], number: &str) -> Option<Pin> {
    let is = |p: &&Pin| p.number == number || numbers(&p.number).iter().any(|n| n == number);
    pins.iter().find(is).cloned()
}

/// `R12` as `R` and 12.
pub(in crate::live) fn split_reference(reference: &str) -> Option<(&str, u32)> {
    let digits = reference
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .len();
    let number = reference[digits..].parse().ok()?;
    Some((&reference[..digits], number))
}

/// Checks a reference before a symbol gets it.
pub(in crate::live) fn check_reference(name: &str) -> Result<(), ApiError> {
    let wrong = |c: char| c.is_whitespace() || c.is_control() || c == '"';
    if name.is_empty() || name.contains(wrong) {
        return Err(invalid(format!("{name:?} is not a reference")));
    }
    Ok(())
}

/// Checks that `fields` leaves the reference to its own argument.
pub(in crate::live) fn check_fields(names: &[&str], argument: &str) -> Result<(), ApiError> {
    if names.contains(&"Reference") {
        return Err(invalid(format!(
            "fields has Reference: give it as {argument}"
        )));
    }
    if names.iter().any(|name| name.trim().is_empty()) {
        return Err(invalid("fields has a field without a name"));
    }
    Ok(())
}

/// The net of every pin by sheet path and the pin's id.
pub(in crate::live) fn pin_nets(
    schematic: &Schematic,
) -> Result<BTreeMap<(String, String), String>, ApiError> {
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

/// A symbol as KiCad places it, to change before it is made: placing it for real and changing it
/// afterwards would take two undo steps.
pub(in crate::live) fn template(
    schematic: &Schematic,
    id: &str,
    place: [i64; 2],
    angle: u16,
    unit: u32,
) -> Result<Message, ApiError> {
    let (library, name) = library_id(id)?;
    load_libraries(schematic.client(), LibraryType::Symbol);
    let mut symbol = tried(schematic, || {
        schematic.place(library, name, place.map(to_mm), angle, unit, None)
    })?;
    symbol.clear("id");
    Ok(symbol)
}

/// What a mirror turns over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mirror {
    /// Top and bottom.
    X,
    /// Left and right.
    Y,
}

impl Mirror {
    pub(in crate::live) fn field(self) -> &'static str {
        match self {
            Self::X => "transform.mirror_x",
            Self::Y => "transform.mirror_y",
        }
    }
}

/// Mirrors a symbol and where its fields are.
pub(in crate::live) fn mirror(symbol: &mut Message, axis: Mirror) {
    symbol.set(axis.field(), !symbol.flag(axis.field()));
    let [cx, cy] = symbol.message("position").map(point).unwrap_or_default();
    move_fields(symbol, |[x, y]| match axis {
        Mirror::X => [x, 2 * cy - y],
        Mirror::Y => [2 * cx - x, y],
    });
}

const FIELDS: [&str; 5] = [
    "reference_field",
    "value_field",
    "footprint_field",
    "datasheet_field",
    "description_field",
];

pub(in crate::live) fn move_fields(symbol: &mut Message, to: impl Fn([i64; 2]) -> [i64; 2]) {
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
pub(in crate::live) fn set_field(
    symbol: &mut Message,
    name: &str,
    text: Option<&str>,
) -> Result<(), ApiError> {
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

#[cfg(test)]
mod tests {
    use super::super::super::vector;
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
            (pin.at.map(to_mm), pin.away)
        };
        assert_eq!(end("SSO_0", false), ([94.92, 102.54], Direction::Left));
        assert_eq!(end("SSO_90", false), ([102.54, 105.08], Direction::Down));
        assert_eq!(end("SSO_180", false), ([105.08, 97.46], Direction::Right));
        assert_eq!(end("SSO_0", true), ([105.08, 102.54], Direction::Right));
    }
}
