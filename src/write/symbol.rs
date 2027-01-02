//! Writes library symbols.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use ecad_model::geometry::{Contour, Coord, Fill, LineEndingStyle, Point, Shape, TextStyle};
use ecad_model::schematic::{
    BoxMargins, Field, FieldRole, Pin, PinDecoration, PinElectrical, SchGraphic, SchSymbol,
    SchTextBox, SimModel, write_simulation_word,
};

use super::unmodelled::OldPin;
use super::{
    Kind, Losses, Unmodelled, Written, arc_parts, color, contour_points, custom_property, effects,
    flag, is_finite, mm, num, on_circle, quote, quote_text, stroke,
};
use crate::common;
use crate::sch::{LEGACY_ARC_FIX_UNTIL, LITERAL_TILDE, MAX_EXPANDED_ITEMS};

/// The symbol library version written: KiCad 9.
pub const SYMBOL_VERSION: u32 = 20_241_209;

// Library format versions that changed a spelling. KiCad refuses a whole library over one
// token it does not know, so each is written only from its version on.

/// Up to this version `~CS~` is an overbar, later `~{CS}`.
const OLD_OVERBARS_UNTIL: u32 = 20_210_605;
/// KiCad 7: fields have no `(id n)`, texts have colors and font faces, and there are text boxes
/// and shown field names.
pub(crate) const KICAD_7: u32 = 20_220_914;
/// The description is a field; before, it is the property `ki_description`.
const DESCRIPTION_FIELD: u32 = 20_230_620;
/// KiCad 8: `(hide yes)`, `(bold yes)` and `(italic yes)` in `effects`, and `exclude_from_sim`.
const EFFECTS_FLAGS: u32 = 20_231_120;
/// `(hide yes)` for pins, `pin_names` and `pin_numbers` too. KiCad 8 accepts only `hide` there.
const SYMBOL_FLAGS: u32 = 20_241_004;
/// KiCad 9: text boxes have margins.
const TEXT_BOX_MARGINS: u32 = 20_241_209;
/// Rectangles have a corner radius.
const RECTANGLE_RADIUS: u32 = 20_250_829;
/// KiCad 10: `(hide yes)` and `(show_name yes)` beside the `effects` of a field.
const FIELD_FLAGS: u32 = 20_251_024;
/// Ellipses.
const ELLIPSES: u32 = 20_260_508;
/// Line endings.
const LINE_ENDINGS: u32 = 20_260_710;

/// Pins have custom properties. Other items have them from 20260830 on.
pub(crate) const CUSTOM_PIN_PROPERTIES: u32 = 20_261_106;

/// The version of a library that states none: all the newest rules hold, as for the reader.
pub(crate) const NEWEST: u32 = u32::MAX;

/// KiCad's default text size, 50 mil.
const TEXT_SIZE: Coord = 1_270_000;
/// KiCad's unit of length in schematics.
const UNIT: Coord = 100;

/// The name of a library symbol, without the `library:` before it. A library's name ends at the first
/// colon, as in KiCad's own ids.
pub(crate) fn base_name(symbol: &SchSymbol) -> &str {
    let id = symbol.lib_id.as_str();
    id.split_once(':').map_or(id, |(_, name)| name)
}

/// Writes `symbol` with all its units as one `(symbol …)` entry of a `.kicad_sym` library, in
/// the spelling of library format `version` (see [`SYMBOL_VERSION`]), and tells what the text does
/// not hold: what KiCad has no form for, or not yet in `version`.
///
/// The symbol is as [`crate::read_symbol_library`] reads it: at the origin, unrotated, its name
/// in `lib_id`. What is before the first colon there is taken for the name of a library, dropped and
/// told. A colon of the name itself is `{colon}`, as KiCad writes it. Fields keep their place;
/// properties without a field are written hidden, except the reference and the value.
///
/// A pin with several [`Pin::pad_numbers`] is written as one pin for each pad at the same place, of
/// which only the first shows its texts. A number that is none of the pads goes into the field
/// `Pin numbers`. The question marks after a reference are left out, and `*` as a reference or value
/// means that there is none.
///
/// A simulation model becomes the `Sim.*` fields. The caller saves its text as the file they
/// name, relative to the project. It is not embedded in the symbol: KiCad 9 to 11 find a file
/// inside a symbol in the model dialog, but not when they simulate.
///
/// Stacked pins are written one by one, and shapes the version lacks as short straight edges.
/// An angle that is not a finite number is written as zero and told. A pin text of size zero has
/// no size of its own and gets KiCad's default, unless the pin shows neither text.
/// What [`crate::read_symbol_library`] itself does not keep is not told: alternate pin
/// functions, body styles after the first, texts of units after the first, private items, pin
/// maps and embedded files. [`crate::library::put_symbol`] keeps those of a symbol it replaces.
pub fn symbol(symbol: &SchSymbol, version: u32) -> Written {
    let (text, lost) = NewSymbol::of(symbol, base_name(symbol)).write(version, None);
    Written {
        text,
        diagnostics: lost.into_diagnostics(),
    }
}

/// A symbol as a library is to have it: with a pin for each pad, and no placeholders.
pub(crate) struct NewSymbol<'n> {
    pub symbol: SchSymbol,
    name: &'n str,
    lost: Losses,
    /// Whether pins were numbered by their pads.
    by_pad: bool,
}

impl<'n> NewSymbol<'n> {
    /// `symbol` under the name `name`, which is its `lib_id` or the end of that.
    pub fn of(symbol: &SchSymbol, name: &'n str) -> Self {
        let mut lost = Losses::default();
        name_in(symbol, name, &mut lost);
        let mut symbol = symbol.clone();
        match symbol.designator.trim_end_matches('?') {
            "" | "*" if !symbol.designator.is_empty() => {
                lost.about(
                    Kind::Placeholder,
                    "the reference {:?}, which stands for none",
                    &symbol.designator,
                );
                symbol.designator = "U".to_owned();
            }
            bare => symbol.designator = bare.to_owned(),
        }
        if symbol.value == "*" {
            lost.add(Kind::Placeholder, "the value \"*\", which stands for none");
            name.clone_into(&mut symbol.value);
        }
        let by_pad = number_by_pads(&mut symbol, &mut lost);
        Self {
            symbol,
            name,
            lost,
            by_pad,
        }
    }

    /// The text, and what it does not hold. The symbol takes the place of one that held `kept`.
    pub fn write(self, version: u32, kept: Option<Unmodelled<'_>>) -> (String, Losses) {
        let Self {
            symbol,
            name,
            mut lost,
            by_pad,
        } = self;
        let mut kept = kept.unwrap_or_default();
        lost.append(std::mem::take(&mut kept.lost));
        // Their pins are named by the numbers from before.
        let maps = |head: &str| matches!(head, "pin_maps" | "associated_footprints");
        if by_pad && kept.lists.iter().any(|(head, _)| maps(head)) {
            kept.lists.retain(|(head, _)| !maps(head));
            lost.add(
                Kind::Other,
                "the pin maps from before, since the pins have the numbers of the pads",
            );
        }
        let (text, more) = entry(&symbol, name, version, &kept);
        lost.append(more);
        (text, lost)
    }
}

/// Tells what of the id of `symbol` is not in `name`.
pub(crate) fn name_in(symbol: &SchSymbol, name: &str, lost: &mut Losses) {
    let library = symbol.lib_id.strip_suffix(name);
    let library = library.and_then(|l| l.strip_suffix(':'));
    if let Some(library) = library.filter(|l| !l.is_empty()) {
        lost.about(
            Kind::Name,
            "{:?} from before the colon of the name, which ends the name of a library",
            library,
        );
    }
}

/// The field for the numbers of pins that are none of their pads.
const PIN_NUMBERS: &str = "Pin numbers";

/// Gives `symbol` one pin for each pad of a pin, with the number of the pad, at the place of the pin. KiCad
/// connects pins at one place, and the pads by their numbers. Returns whether there was anything to do.
pub(super) fn number_by_pads(symbol: &mut SchSymbol, lost: &mut Losses) -> bool {
    let units = std::iter::once(&symbol.pins).chain(symbol.other_units.iter().map(|u| &u.pins));
    let mapped = |p: &&Pin| p.pad_numbers() != std::slice::from_ref(&p.number);
    let pads: usize = units
        .flatten()
        .map(|p| if mapped(&p) { p.pad_numbers.len() } else { 1 })
        .sum();
    // Too many stay as they are, which the writer of each pin tells.
    if pads > MAX_EXPANDED_ITEMS {
        return false;
    }
    let mut any = false;
    let mut renamed: Vec<(String, Vec<String>)> = Vec::new();
    let units = std::iter::once(&mut symbol.pins);
    for pins in units.chain(symbol.other_units.iter_mut().map(|u| &mut u.pins)) {
        if !pins.iter().any(|p| mapped(&p)) {
            continue;
        }
        any = true;
        let mut out = Vec::with_capacity(pins.len());
        for mut pin in std::mem::take(pins) {
            if !mapped(&&pin) {
                out.push(pin);
                continue;
            }
            let mut seen = std::collections::HashSet::new();
            let mut pads = std::mem::take(&mut pin.pad_numbers);
            pads.retain(|pad| seen.insert(pad.clone()));
            if let Some(own) = pads.iter().position(|pad| *pad == pin.number) {
                // It keeps the number that it shows.
                pads[..=own].rotate_right(1);
            } else if !renamed.iter().any(|(number, _)| *number == pin.number) {
                renamed.push((pin.number.clone(), pads.clone()));
            }
            let mut pads = pads.into_iter();
            pin.number = pads.next().unwrap_or_default();
            pin.stack = None;
            let further = Pin {
                show_name: false,
                show_number: false,
                name_size: 0,
                number_size: 0,
                hidden_net: None,
                color: None,
                // Two outputs that are connected are an error in KiCad's check.
                electrical: match pin.electrical {
                    PinElectrical::Output | PinElectrical::PowerOut => PinElectrical::Passive,
                    other => other,
                },
                ..pin.clone()
            };
            out.push(pin);
            out.extend(pads.map(|number| Pin {
                number,
                ..further.clone()
            }));
        }
        *pins = out;
    }
    if renamed.is_empty() {
        return any;
    }
    let first: HashMap<&str, &str> = renamed
        .iter()
        .filter_map(|(number, pads)| Some((number.as_str(), pads.first()?.as_str())))
        .collect();
    for pin in symbol
        .simulation
        .iter_mut()
        .flat_map(|m| &mut m.nodes)
        .filter_map(|n| n.pin.as_mut())
    {
        if let Some(pad) = first.get(pin.as_str()) {
            (*pad).clone_into(pin);
        }
    }
    if symbol.simulation.is_none()
        && symbol
            .properties
            .get("Sim.Pins")
            .is_some_and(|pins| !pins.is_empty())
    {
        lost.add(
            Kind::Other,
            "the pins that Sim.Pins names, since they have the numbers of the pads",
        );
    }
    for (number, _) in &renamed {
        lost.about(
            Kind::PinNumber,
            "the number of pin {}, which is that of its pad there",
            number,
        );
    }
    let numbers = renamed
        .iter()
        .map(|(number, pads)| format!("{number}={}", pads.join(",")));
    let numbers = numbers.collect::<Vec<_>>().join(" ");
    let field = symbol.properties.entry(PIN_NUMBERS.to_owned());
    field.or_insert(numbers);
    any
}

/// The parts of a symbol with an angle that is not finite.
pub(crate) fn not_finite(symbol: &SchSymbol) -> Losses {
    let mut found = Losses::default();
    let texts = symbol.fields.iter().map(|f| (&f.name, &f.text));
    let boxes = symbol.text_boxes.iter().map(|b| (&b.text.text, &b.text));
    for (name, text) in texts.chain(boxes) {
        if !text.rotation.is_finite() {
            let name = if name.is_empty() { &text.text } else { name };
            found.about(
                Kind::Other,
                "the angle of the text {:?}, which is no number",
                name,
            );
        }
    }
    let units = symbol.other_units.iter().map(|u| (&u.pins, &u.graphics));
    for (pins, graphics) in std::iter::once((&symbol.pins, &symbol.graphics)).chain(units) {
        for p in pins.iter().filter(|p| !p.direction.is_finite()) {
            found.about(
                Kind::Other,
                "the direction of pin {}, which is no number",
                &p.number,
            );
        }
        if !graphics.iter().all(|g| is_finite(&g.shape)) {
            found.add(Kind::Other, "the angle of a drawing, which is no number");
        }
    }
    found
}

/// The entry of `symbol` as it is, under the name `name`, in the place of one that held `kept`, and what
/// the text does not hold.
pub(super) fn entry(
    symbol: &SchSymbol,
    name: &str,
    version: u32,
    kept: &Unmodelled<'_>,
) -> (String, Losses) {
    let mut w = Writer {
        version,
        kept,
        lost: not_finite(symbol),
        o: String::new(),
    };
    if name.is_empty() {
        w.lost.add(Kind::Name, "the name, which is empty");
    }
    if !symbol.images.is_empty() {
        w.lost.count(Kind::Other, "{} images", symbol.images.len());
    }
    // KiCad 11.0.0-rc1 does not open a library in which a symbol itself has some.
    if symbol.custom.is_some() {
        let what = "the custom properties of the symbol";
        w.lost.add(Kind::Other, what);
    }
    let _ = writeln!(w.o, "\t(symbol {}", quote(name));
    let has = |head: &str| kept.lists.iter().any(|(h, _)| h == head);
    if symbol.power && !has("power") {
        w.o.push_str("\t\t(power)\n");
    }
    let mut units = vec![(symbol.unit.max(1), &symbol.graphics, &symbol.pins)];
    units.extend(
        symbol
            .other_units
            .iter()
            .map(|u| (u.unit, &u.graphics, &u.pins)),
    );
    let pins: Vec<&Pin> = units.iter().flat_map(|u| u.2).collect();
    let hide = flag("hide", version < SYMBOL_FLAGS);
    let hidden = Hidden {
        names: pins.iter().all(|p| !p.show_name),
        numbers: pins.iter().all(|p| !p.show_number),
    };
    if let Some(p) = pins.first() {
        if hidden.numbers {
            let _ = writeln!(w.o, "\t\t(pin_numbers{hide})");
        }
        let hide = if hidden.names { hide.as_str() } else { "" };
        let _ = writeln!(w.o, "\t\t(pin_names (offset {}){hide})", mm(p.name_offset));
    }
    if version >= EFFECTS_FLAGS && !has("exclude_from_sim") {
        w.o.push_str("\t\t(exclude_from_sim no)\n");
    }
    let yes_no = |b: bool| if b { "yes" } else { "no" };
    let _ = writeln!(
        w.o,
        "\t\t(in_bom {})\n\t\t(on_board {})",
        yes_no(!symbol.exclude_from_bom),
        yes_no(!symbol.exclude_from_board)
    );
    // Embedded files and fonts follow the body, as in KiCad's own files.
    let (last, first): (Vec<_>, Vec<_>) = kept
        .lists
        .iter()
        .partition(|(head, _)| head.starts_with("embedded_"));
    for (_, list) in first {
        let _ = writeln!(w.o, "\t\t{list}");
    }
    w.fields(symbol);

    let mut bodies: BTreeMap<(u32, u32), String> = BTreeMap::new();
    let numbered: Vec<(u32, &Pin)> = units
        .iter()
        .flat_map(|(unit, _, pins)| pins.iter().map(|p| (*unit, p)))
        .collect();
    let old_pins = kept.pins_of(&numbered);
    let mut used = vec![false; kept.pins.len()];
    let mut old_pins = old_pins.into_iter();
    for (i, (unit, graphics, pins)) in units.into_iter().enumerate() {
        let body = bodies.entry((unit, 1)).or_default();
        for g in graphics {
            w.graphic(body, g);
        }
        if i == 0 {
            for f in symbol.fields.iter().filter(|f| f.name.is_empty()) {
                w.text(body, f);
            }
            for b in &symbol.text_boxes {
                w.text_box(body, b);
            }
        }
        for p in pins {
            let old = old_pins.next().flatten();
            if let Some(i) = old {
                used[i] = true;
            }
            w.pin(body, p, hidden, old.map(|i| &kept.pins[i]), false);
        }
    }
    let lost_pins = kept.pins.iter().zip(&used);
    for (old, _) in lost_pins.filter(|(old, used)| !**used && !old.lists.is_empty()) {
        w.lost.about(
            Kind::Other,
            "the alternate functions or settings of pin {}",
            &old.numbers.join(", "),
        );
    }
    for (&key, items) in &kept.bodies {
        let body = bodies.entry(key).or_default();
        for item in items {
            let _ = writeln!(body, "\t\t\t{item}");
        }
    }
    let Writer { mut o, lost, .. } = w;
    for ((unit, style), body) in bodies {
        let name = quote(&format!("{name}_{unit}_{style}"));
        let _ = writeln!(o, "\t\t(symbol {name}\n{body}\t\t)");
    }
    for (_, list) in last {
        let _ = writeln!(o, "\t\t{list}");
    }
    o.push_str("\t)\n");
    (o, lost)
}

/// One pin as a symbol with names and numbers shown has it. With `exact`, a text of size zero is
/// written as such and not as one without a size.
pub(super) fn pin(p: &Pin, version: u32, exact: bool) -> String {
    let shown = Hidden {
        names: false,
        numbers: false,
    };
    one(version, |w, o| w.pin(o, p, shown, None, exact))
}

/// One drawn shape.
pub(super) fn graphic(g: &SchGraphic, version: u32) -> String {
    one(version, |w, o| w.graphic(o, g))
}

fn one(version: u32, write: impl FnOnce(&mut Writer<'_>, &mut String)) -> String {
    let mut o = String::new();
    let mut w = Writer {
        version,
        kept: &Unmodelled::default(),
        lost: Losses::default(),
        o: String::new(),
    };
    write(&mut w, &mut o);
    o
}

/// Which pin texts the symbol hides for all its pins.
#[derive(Clone, Copy)]
struct Hidden {
    names: bool,
    numbers: bool,
}

struct Writer<'a> {
    version: u32,
    kept: &'a Unmodelled<'a>,
    lost: Losses,
    o: String,
}

/// `text` with its overbars (`~{CS}`) as in files before version 20210606 (`~CS~`); undoes
/// [`common::convert_overbars`]. A text without one is given back as it is.
fn old_overbars(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut any = false;
    while let Some((before, after)) = rest.split_once("~{") {
        let (under, after) = after.split_once('}')?;
        out.extend([before, "~", under, "~"]);
        any = true;
        rest = after;
    }
    out.push_str(rest);
    // Two bars in a row, or a bar with a blank, have no form there.
    (any && common::convert_overbars(&out) == text).then_some(out)
}

/// A field whose name KiCad takes for that of a standard one, which has another value.
const TAKEN: &str = "the field {:?}, which KiCad takes for a standard one";

impl Writer<'_> {
    /// A name or value with overbars in the notation of the version.
    fn overbars<'t>(&mut self, text: &'t str) -> Cow<'t, str> {
        if self.version > OLD_OVERBARS_UNTIL || !text.contains("~{") {
            return text.into();
        }
        old_overbars(text).map_or_else(
            || {
                self.lost.about(Kind::Look, "the overbars of {:?}", text);
                text.into()
            },
            Cow::Owned,
        )
    }

    /// The fields every symbol has, in KiCad's order, then the rest in the symbol's.
    fn fields(&mut self, symbol: &SchSymbol) {
        let simulation = symbol
            .simulation
            .as_ref()
            .map_or_else(Vec::new, simulation_fields);
        let property = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| symbol.properties.get(*k).filter(|v| !v.is_empty()))
                .cloned()
                .unwrap_or_default()
        };
        let description = property(&["Description", "description", "ki_description"]);
        let standard = [
            ("Reference", FieldRole::Reference, symbol.designator.clone()),
            ("Value", FieldRole::Value, symbol.value.clone()),
            (
                "Footprint",
                FieldRole::Footprint,
                symbol.footprint.clone().unwrap_or_default(),
            ),
            (
                "Datasheet",
                FieldRole::Datasheet,
                property(&["Datasheet", "datasheet"]),
            ),
            ("Description", FieldRole::Other, description.clone()),
        ];
        let described = self.version >= DESCRIPTION_FIELD;
        let standard = &standard[..if described { 5 } else { 4 }];
        let mut written: Vec<&str> = vec!["description", "datasheet"];
        // The model's own keys for these facts, which are the fields' unless both are given.
        for key in ["description", "datasheet"] {
            let main = if key == "datasheet" {
                &standard[3].2
            } else {
                &description
            };
            let own = symbol.properties.get(key);
            let old = symbol.properties.get("ki_description");
            let same = own == Some(main) || key == "description" && own == old;
            if own.is_some_and(|v| !v.is_empty()) && !same {
                self.lost.about(Kind::Other, TAKEN, key);
            }
        }
        for (i, (key, role, value)) in standard.iter().enumerate() {
            let named = symbol.fields.iter().find(|f| f.name == *key);
            let field = named.or_else(|| {
                // The same field under another tool's name.
                let same = |f: &&Field| *role != FieldRole::Other && f.role == *role;
                symbol.fields.iter().find(same)
            });
            written.push(key);
            written.extend(field.map(|f| f.name.as_str()));
            // The reference and the value show unless the symbol hides them.
            let place = match i {
                0 => Some(Point::new(0, TEXT_SIZE)),
                1 => Some(Point::new(0, -TEXT_SIZE)),
                _ => None,
            };
            let value = match i {
                1 => self.overbars(value),
                _ => value.into(),
            };
            self.field(i, key, &value, field, place);
        }
        let mut id = standard.len();
        let names = symbol.fields.iter().map(|f| f.name.as_str());
        for key in names.chain(symbol.properties.keys().map(String::as_str)) {
            // A model given here replaces the fields of an earlier one.
            if key.is_empty()
                || written.contains(&key)
                || (key.starts_with("Sim.") && !simulation.is_empty())
            {
                continue;
            }
            written.push(key);
            let field = symbol.fields.iter().find(|f| f.name == key);
            let value = symbol
                .properties
                .get(key)
                .or(field.map(|f| &f.text.text))
                .cloned()
                .unwrap_or_default();
            if key == "ki_description" {
                if described {
                    if !value.is_empty() && value != description {
                        self.lost.about(Kind::Other, TAKEN, key);
                    }
                    continue;
                }
            } else if key == "Description" && !described {
                // Then a field like any other, if the symbol has both.
                if !symbol.properties.contains_key("ki_description") {
                    continue;
                }
            } else if let Some((_, _, main)) = standard
                .iter()
                .find(|(name, ..)| name.eq_ignore_ascii_case(key))
            {
                // KiCad takes it for the standard field.
                if !value.is_empty() && value != *main {
                    self.lost.about(Kind::Other, TAKEN, key);
                }
                continue;
            }
            self.field(id, key, &value, field, None);
            id += 1;
        }
        if !described && !description.is_empty() && !written.contains(&"ki_description") {
            self.field(id, "ki_description", &description, None, None);
            id += 1;
        }
        for (key, value) in &simulation {
            let field = symbol.fields.iter().find(|f| f.name == *key);
            self.field(id, key, value, field, None);
            id += 1;
        }
        for old in &self.kept.fields {
            let key = old.name.as_str();
            let replaced = !simulation.is_empty() && key.starts_with("Sim.");
            if !old.value.is_empty() && !written.contains(&key) && !replaced {
                self.lost.about(Kind::Other, "the field {:?}", key);
            }
        }
    }

    /// A field; without a [`Field`] it is hidden at the origin, or shown at `place`.
    fn field(
        &mut self,
        id: usize,
        key: &str,
        value: &str,
        field: Option<&Field>,
        place: Option<Point>,
    ) {
        let plain = TextStyle::default();
        let (at, rotation, visible, style) = field.map_or(
            (place.unwrap_or(Point::ZERO), 0.0, place.is_some(), &plain),
            |f| {
                let t = &f.text;
                (t.position, t.rotation, t.visible, &t.style)
            },
        );
        let beside = self.version >= FIELD_FLAGS;
        let mut settings = String::new();
        if self.version < KICAD_7 {
            let _ = write!(settings, " (id {id})");
        }
        let _ = write!(settings, " (at {} {})", xy(at), num(rotation));
        if field.is_some_and(|f| f.show_name) {
            if self.version < KICAD_7 {
                self.lost
                    .about(Kind::Look, "that the field {:?} shows its name", key);
            } else {
                settings.push_str(if beside {
                    " (show_name yes)"
                } else {
                    " (show_name)"
                });
            }
        }
        let old = self.kept.fields.iter().find(|f| f.name == key);
        let private = old.is_some_and(|f| f.private);
        let mut tail = String::new();
        if !visible && !old.is_some_and(|f| f.private && f.shown) {
            let hide = flag("hide", self.version < EFFECTS_FLAGS);
            if beside { &mut settings } else { &mut tail }.push_str(&hide);
        }
        for list in old.iter().flat_map(|f| &f.lists) {
            let _ = write!(settings, " {list}");
        }
        let private = if private { "private " } else { "" };
        let effects = self.effects(style, &tail, key);
        if self.version < LITERAL_TILDE && value == "~" {
            self.lost
                .about(Kind::Other, "the literal tilde in field {:?}", key);
        }
        let _ = writeln!(
            self.o,
            "\t\t(property {private}{} {}\n\t\t\t{}\n\t\t\t{effects}\n\t\t)",
            quote(key),
            quote_text(value),
            settings.trim_start()
        );
    }

    fn effects(&mut self, style: &TextStyle, tail: &str, text: &str) -> String {
        let mut style = TextStyle {
            mirrored: false,
            thickness: common::stored_pen(style, self.version),
            ..style.clone()
        };
        if self.version < KICAD_7 {
            let spaced = (style.effective_line_spacing() - 1.0).abs() > 1e-9;
            if style.color.is_some() || style.font.is_some() || spaced {
                self.lost
                    .about(Kind::Look, "the color, font or line spacing of {:?}", text);
            }
            style.color = None;
            style.font = None;
            style.line_spacing = 1.0;
        }
        effects(&style, TEXT_SIZE, self.version < EFFECTS_FLAGS, tail)
    }

    /// A text of the body, which the reader keeps as a field without a name.
    fn text(&mut self, o: &mut String, f: &Field) {
        let t = &f.text;
        if !t.visible {
            self.lost
                .about(Kind::Other, "the hidden text {:?}", &t.text);
            return;
        }
        let effects = self.effects(&t.style, "", &t.text);
        // Unlike all other angles in the file, this one is in tenths of a degree.
        let _ = writeln!(
            o,
            "\t\t\t(text {} (at {} {}) {effects})",
            quote_text(&self.overbars(&t.text)),
            xy(t.position),
            num(t.rotation.rem_euclid(360.0) * 10.0),
        );
    }

    fn text_box(&mut self, o: &mut String, b: &SchTextBox) {
        let text = &b.text.text;
        if self.version < KICAD_7 {
            self.lost.about(Kind::Other, "the text box {:?}", text);
            return;
        }
        let m = &b.margins;
        let margins = if self.version >= TEXT_BOX_MARGINS {
            let sides = [m.left, m.top, m.right, m.bottom].map(mm);
            format!(" (margins {})", sides.join(" "))
        } else {
            // KiCad 7 and 8 have a fixed one.
            let fixed = BoxMargins::uniform((b.text.style.height as f64 * 0.8).round() as Coord);
            if *m != fixed {
                self.lost
                    .about(Kind::Look, "the margins of the text box {:?}", text);
            }
            String::new()
        };
        let effects = self.effects(&b.text.style, "", text);
        let _ = writeln!(
            o,
            "\t\t\t(text_box {} (at {} {}) (size {} {}){margins} {} {} {effects})",
            quote_text(text),
            xy(Point::new(b.min.x, b.max.y)),
            num(b.text.rotation),
            mm(b.max.x - b.min.x),
            mm(b.min.y - b.max.y),
            stroke(&b.stroke, width(b.stroke.width)),
            fill(b.fill),
        );
    }

    fn graphic(&mut self, o: &mut String, g: &SchGraphic) {
        let mut ends = String::new();
        if g.stroke.has_endings() && common::is_open(&g.shape) {
            if self.version >= LINE_ENDINGS {
                ends = endings(g);
            } else {
                self.lost.add(Kind::Look, "the line endings of a drawing");
            }
        }
        let tail = format!(
            "{}{ends} {}",
            stroke(&g.stroke, width(g.stroke.width)),
            fill(g.fill)
        );
        let polyline = |points: &[Point]| format!("(polyline {} {tail})", pts(points));
        let closed = |outline: &Contour| {
            let mut points = contour_points(outline);
            points.extend(points.first().copied());
            polyline(&points)
        };
        let line = match &g.shape {
            Shape::Rect {
                min,
                max,
                corner_radius,
            } => {
                let radius = match *corner_radius {
                    r if r <= 0 => String::new(),
                    r if self.version >= RECTANGLE_RADIUS => format!(" (radius {})", mm(r)),
                    r => {
                        let outline = closed(&Contour::rounded_rect(*min, *max, r));
                        let _ = writeln!(o, "\t\t\t{outline}");
                        return;
                    }
                };
                format!(
                    "(rectangle (start {}) (end {}){radius} {tail})",
                    xy(*min),
                    xy(*max)
                )
            }
            Shape::Circle { center, radius } => format!(
                "(circle (center {}) (radius {}) {tail})",
                xy(*center),
                mm(*radius)
            ),
            Shape::Line { start, end } => polyline(&[*start, *end]),
            Shape::Polyline { points } => polyline(points),
            Shape::Arc {
                center,
                radius,
                start_angle,
                sweep,
            } => {
                // KiCad 7 and newer draw a longer arc of an old library the short way round.
                let most = if self.version <= LEGACY_ARC_FIX_UNTIL {
                    180.0
                } else {
                    359.0
                };
                let Some(parts) = arc_parts(*start_angle, *sweep, most) else {
                    let circle = format!(
                        "(circle (center {}) (radius {}) {tail})",
                        xy(*center),
                        mm(*radius)
                    );
                    let _ = writeln!(o, "\t\t\t{circle}");
                    return;
                };
                let arcs = parts.into_iter().map(|(start, sweep)| {
                    let at = |a: f64| xy(on_circle(*center, *radius, a));
                    format!(
                        "(arc (start {}) (mid {}) (end {}) {tail})",
                        at(start),
                        at(start + sweep / 2.0),
                        at(start + sweep)
                    )
                });
                arcs.collect::<Vec<_>>().join("\n\t\t\t")
            }
            Shape::Polygon(poly) => {
                if !poly.holes.is_empty() {
                    self.lost.add(Kind::Other, "the holes of a polygon");
                }
                closed(&poly.outline)
            }
            Shape::Bezier { points } => format!("(bezier {} {tail})", pts(points)),
            Shape::Ellipse {
                center,
                radius_x,
                radius_y,
                rotation,
            } => {
                if self.version >= ELLIPSES {
                    // KiCad turns it clockwise.
                    format!(
                        "(ellipse (center {}) (major_radius {}) (minor_radius {}) \
                         (rotation_angle {}) {tail})",
                        xy(*center),
                        mm(*radius_x),
                        mm(*radius_y),
                        num((-rotation).rem_euclid(360.0))
                    )
                } else {
                    let radii = (*radius_x, *radius_y);
                    let turn = (0.0, 360.0);
                    let points = common::ellipse_arc_points(*center, radii, *rotation, turn, 1.0);
                    polyline(&points)
                }
            }
        };
        let _ = writeln!(o, "\t\t\t{line}");
    }

    fn pin(
        &mut self,
        o: &mut String,
        p: &Pin,
        hidden: Hidden,
        old: Option<&OldPin<'_>>,
        exact: bool,
    ) {
        let number = &p.number;
        // KiCad reads whole quarter turns only.
        let direction = (p.direction / 90.0).round() * 90.0;
        if (p.direction - direction).abs() > 0.01 {
            self.lost.about(Kind::Look, "the slant of pin {}", number);
        }
        if p.hidden_net.is_some() {
            self.lost
                .about(Kind::Copper, "the net pin {} joins while hidden", number);
        }
        for (given, what) in [
            (p.color.is_some(), "the colors of pins"),
            (p.decoration_width.is_some(), "the line width of pin marks"),
            (!p.description.is_empty(), "the descriptions of pins"),
        ] {
            if given {
                self.lost.add(Kind::Look, what);
            }
        }
        if p.pad_numbers() != std::slice::from_ref(number) {
            self.lost.about(Kind::Copper, "the pads of pin {}", number);
        }
        if self.version < LITERAL_TILDE {
            if p.name == "~" {
                self.lost
                    .about(Kind::Other, "the literal tilde naming pin {}", number);
            }
            if number == "~" {
                self.lost.add(Kind::Copper, "a literal tilde pin number");
            }
        }
        let name = match p.name.as_str() {
            "" if self.version < LITERAL_TILDE => "~",
            name => name,
        };
        let name = self.overbars(name);
        // Zero stands for a text without a size, unless the pin had it in the file or shows no text
        // beside pins that do: KiCad hides the texts of a single pin by this size alone.
        let bare = !(p.show_name || p.show_number || hidden.names && hidden.numbers);
        let bare = bare && p.name_size <= 0 && p.number_size <= 0;
        let zero = old.map_or([exact; 2], |old| old.zero_sizes);
        let zero = zero.map(|zero| zero || bare);
        let size = |s: Coord, zero: bool| mm(if s > 0 || zero { s.max(0) } else { TEXT_SIZE });
        let text = |s: Coord, zero: bool, shown: bool| {
            let hide = if shown {
                String::new()
            } else {
                flag("hide", self.version < EFFECTS_FLAGS)
            };
            format!("(effects (font (size {s} {s})){hide})", s = size(s, zero))
        };
        let hide = if p.hidden {
            flag("hide", self.version < SYMBOL_FLAGS)
        } else {
            String::new()
        };
        let _ = write!(
            o,
            "\t\t\t(pin {} {} (at {} {}) (length {}){hide}\n\t\t\t\t(name {} {})\n\t\t\t\t(number {} {})\n",
            electrical(p.electrical),
            decoration(p.decoration),
            xy(p.position),
            num(direction.rem_euclid(360.0)),
            mm(p.length),
            quote(&name),
            text(p.name_size, zero[0], p.show_name || hidden.names),
            quote(number),
            text(p.number_size, zero[1], p.show_number || hidden.numbers),
        );
        for list in old.iter().flat_map(|old| old.kept(p)) {
            let _ = writeln!(o, "\t\t\t\t{list}");
        }
        let custom = p.custom.as_deref();
        if custom.is_some_and(|c| !c.own.is_empty()) {
            let what = "the custom properties of the placed pin {}";
            self.lost.about(Kind::Other, what, number);
        }
        let custom = custom.map(|c| &c.library).filter(|c| !c.is_empty());
        if let Some(custom) = custom {
            if self.version < CUSTOM_PIN_PROPERTIES {
                let what = "the custom properties of pin {}";
                self.lost.about(Kind::Other, what, number);
            } else {
                for (key, value) in custom {
                    let _ = writeln!(o, "\t\t\t\t{}", custom_property(key, value));
                }
            }
        }
        o.push_str("\t\t\t)\n");
    }
}

/// A hidden field of a symbol on a sheet of `version`. `at` has its two coordinates as the file spells them, and
/// `id` is the number that a field has before KiCad 7.
#[cfg(feature = "edit")]
pub(crate) fn hidden_field(version: u32, id: usize, key: &str, value: &str, at: &str) -> String {
    let id = if version < KICAD_7 {
        format!(" (id {id})")
    } else {
        String::new()
    };
    let hide = flag("hide", version < EFFECTS_FLAGS);
    let (beside, inside) = if version >= FIELD_FLAGS {
        (hide.as_str(), "")
    } else {
        ("", hide.as_str())
    };
    format!(
        "(property {} {}{id} (at {at} 0){beside} (effects (font (size 1.27 1.27)){inside}))",
        quote(key),
        quote(value)
    )
}

fn xy(p: Point) -> String {
    format!("{} {}", mm(p.x), mm(p.y))
}

fn pts(points: &[Point]) -> String {
    let list: Vec<String> = points.iter().map(|p| format!("(xy {})", xy(*p))).collect();
    format!("(pts {})", list.join(" "))
}

/// The width of a stroke. Any negative one means none, but has to survive KiCad's rounding.
fn width(width: Coord) -> Coord {
    if width < 0 { width.min(-UNIT) } else { width }
}

fn fill(fill: Fill) -> String {
    let (word, color) = match fill {
        Fill::None => ("none", String::new()),
        Fill::Outline => ("outline", String::new()),
        Fill::Background => ("background", String::new()),
        Fill::Color(c) => ("color", color(c)),
    };
    format!("(fill (type {word}){color})")
}

fn endings(g: &SchGraphic) -> String {
    let mut o = String::new();
    for (word, ending) in [
        ("start_shape", g.stroke.start_ending),
        ("end_shape", g.stroke.end_ending),
    ] {
        let Some(e) = ending else { continue };
        let style = match e.style {
            LineEndingStyle::Arrow => "arrow",
            LineEndingStyle::OpenArrow => "arrow_open",
            LineEndingStyle::Circle => "circle",
            LineEndingStyle::Square => "square",
        };
        let _ = write!(o, " ({word} {style}");
        for (word, size) in [("length", e.length), ("width", e.width)] {
            if size > 0 {
                let _ = write!(o, " ({word} {})", mm(size));
            }
        }
        if e.stroke_width > 0 {
            let _ = write!(o, " (stroke (width {}) (type solid))", mm(e.stroke_width));
        }
        o.push(')');
    }
    o
}

fn electrical(kind: PinElectrical) -> &'static str {
    match kind {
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
    }
}

fn decoration(shape: PinDecoration) -> &'static str {
    match shape {
        PinDecoration::Line => "line",
        PinDecoration::Inverted => "inverted",
        PinDecoration::Clock => "clock",
        PinDecoration::InvertedClock => "inverted_clock",
        PinDecoration::InputLow => "input_low",
        PinDecoration::OutputLow => "output_low",
        PinDecoration::FallingEdgeClock => "edge_clock_high",
        PinDecoration::ClockLow => "clock_low",
        PinDecoration::NonLogic => "non_logic",
    }
}

/// The fields KiCad's simulator reads a model from: `Sim.Device`, `Sim.Library`, `Sim.Name`, `Sim.Pins` and `Sim.Params`, those
/// that say something. [`simulation`](crate::library::simulation) reads them again.
pub fn simulation_fields(m: &SimModel) -> Vec<(&'static str, String)> {
    fn list<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> String {
        let mut out = String::new();
        for (key, value) in pairs {
            if !out.is_empty() {
                out.push(' ');
            }
            write_simulation_word(&mut out, key, false);
            out.push('=');
            write_simulation_word(&mut out, value, false);
        }
        out
    }
    let mut fields = vec![("Sim.Device", m.kind.clone())];
    if !m.name.is_empty() {
        fields.push(("Sim.Library", m.file.clone()));
        fields.push(("Sim.Name", m.name.clone()));
    }
    let pins = m
        .nodes
        .iter()
        .filter_map(|n| Some((n.pin.as_deref()?, n.name.as_str())));
    fields.push(("Sim.Pins", list(pins)));
    let params = m.params.iter().map(|(k, v)| (k.as_str(), v.as_str()));
    fields.push(("Sim.Params", list(params)));
    fields.retain(|(_, v)| !v.is_empty());
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::geometry::{HAlign, Stroke, Text};
    use ecad_model::schematic::UnitBody;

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
                symbol(&wrote, version).text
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
