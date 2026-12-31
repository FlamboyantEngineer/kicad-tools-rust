//! Electrical properties in the open schematic.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::electrical::Property;
use ecad_model::schematic::{CustomProperties, LabelKind, NetLabel, Pin, SchSymbol};
use ecad_model::{Design, Diagnostic};

use super::super::proto::Message;
use super::super::{ApiError, LibraryType, Schematic, item_id};
use super::invalid;
use super::step::{Step, library_id, load_libraries};
use super::symbols::Placed;
use crate::edit::electrical::{self as edit, Edited, in_force, is_pin};
use crate::edit::{ElectricalChange, ElectricalConflict, PropertyOwner};
use crate::sch::expand_stacked_pin_number;

/// Diagnostic code for a value that KiCad keeps in the schematic's copy of a library symbol.
const IN_LIBRARY_COPY: &str = "kicad.live.in-library-copy";

/// The items that have electrical properties in KiCad's API.
const KINDS: [&str; 5] = [
    "KOT_SCH_SYMBOL",
    "KOT_SCH_LABEL",
    "KOT_SCH_GLOBAL_LABEL",
    "KOT_SCH_HIER_LABEL",
    "KOT_SCH_DIRECTIVE_LABEL",
];

type Texts = BTreeMap<String, String>;

/// What [`change_electrical`] did.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct ElectricalReport {
    /// Whether the schematic was changed. Not in a dry run, nor when there was nothing to do.
    pub applied: bool,
    /// The changes that were made, or would be, by their places in the list.
    pub changed: Vec<usize>,
    /// The changes with nothing to do.
    pub already: Vec<usize>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, ElectricalConflict)>,
    /// What to know about the changes that were made.
    pub diagnostics: Vec<Diagnostic>,
}

/// The symbols of a schematic that `name` names by a designator or a unique id. A sheet that is used twice is there once.
pub(in crate::live) fn symbols<'d>(
    design: &'d Design,
    name: &str,
) -> impl Iterator<Item = &'d SchSymbol> {
    let is_it = move |s: &&SchSymbol| {
        s.uid.as_deref() == Some(name)
            || s.designator == name
            || s.instance_designators.values().any(|d| d == name)
    };
    let sheets = design.schematic.iter().flat_map(|s| &s.sheets);
    sheets.flat_map(|s| &s.symbols).filter(is_it)
}

/// Every label and directive of a schematic, and the pins of its sheets.
pub(in crate::live) fn labels(design: &Design) -> impl Iterator<Item = (&str, &NetLabel)> {
    let sheets = design.schematic.iter().flat_map(|s| &s.sheets);
    sheets.flat_map(|s| {
        let pins = s.sheet_symbols.iter().flat_map(|sheet| &sheet.pins);
        let all = s.labels.iter().chain(pins);
        all.map(|label| (s.name.as_str(), label))
    })
}

/// The pin of a placed symbol that `number` stands for, one of those that it shows. The numbers of a stacked pin give the
/// first of them.
fn pin_of<'s>(symbol: &'s SchSymbol, number: &str) -> Option<&'s Pin> {
    let mut pins = symbol.pins.as_slice();
    while let Some(first) = pins.first() {
        let (stack, rest) = pins.split_at(stack_len(first, pins.len()));
        if stack.iter().any(|p| p.number == number) {
            return Some(first);
        }
        pins = rest;
    }
    None
}

/// A stacked number mapped to pads stays one pin.
fn stack_len(first: &Pin, left: usize) -> usize {
    first
        .stack
        .as_ref()
        .filter(|_| !first.number.starts_with('['))
        .map_or(1, |s| s.count.clamp(1, left))
}

/// The properties of one pin.
#[derive(Clone)]
struct PinTexts {
    /// Those in force before the changes.
    was: Texts,
    library: Texts,
    own: Texts,
}

/// The new properties of a placed symbol or label. What is not to change is not here.
#[derive(Default)]
struct New {
    own: Option<Texts>,
    pins: BTreeMap<String, PinTexts>,
}

/// Why the API has no place for a change.
fn unsupported(change: &ElectricalChange) -> Option<String> {
    let library = matches!(change.owner, PropertyOwner::LibraryPin { .. });
    library.then(|| {
        format!(
            "{} of {}: KiCad's API does not change the library symbols of an open schematic. Change the library, or the \
             pins of the parts",
            change.property, change.owner
        )
    })
}

/// The properties in a message.
fn texts_of(item: &Message) -> Texts {
    let all = item.messages("custom_properties");
    all.map(|p| (p.text("key").to_owned(), p.text("value").to_owned()))
        .collect()
}

fn set_texts(item: &mut Message, texts: &Texts) {
    item.clear("custom_properties");
    for (key, value) in texts {
        let property = Message::new("common.types.CustomProperty")
            .with("key", key.as_str())
            .with("value", value.as_str());
        item.push("custom_properties", property);
    }
}

/// The pins in the library symbol of a placed one that stand for `number`, on all units and in all body styles.
fn library_pins<'m>(items: impl Iterator<Item = &'m Message>, number: &str) -> Vec<Message> {
    let pins = items.filter_map(|child| child.message("item")?.unpack());
    pins.filter(|p| p.kind() == "SchematicPin" && is_pin(p.text("number"), number))
        .collect()
}

impl New {
    /// Puts the properties into the schematic as it was read, to see what counts with them.
    fn show(&self, id: &str, design: &mut Design) {
        let sheets = design.schematic.iter_mut().flat_map(|s| &mut s.sheets);
        let is_it = |uid: &Option<String>| uid.as_deref() == Some(id);
        for sheet in sheets {
            for label in sheet.labels.iter_mut().filter(|l| is_it(&l.uid)) {
                if let Some(own) = &self.own {
                    label.custom.clone_from(own);
                }
            }
            for symbol in sheet.symbols.iter_mut().filter(|s| is_it(&s.uid)) {
                if let Some(own) = &self.own {
                    symbol.custom.get_or_insert_default().own.clone_from(own);
                }
                if self.pins.is_empty() {
                    continue;
                }
                let mut pins = symbol.pins.as_mut_slice();
                while let Some(first) = pins.first() {
                    let count = stack_len(first, pins.len());
                    let texts = self.pins.get(&first.number);
                    let (stack, rest) = pins.split_at_mut(count);
                    if let Some(texts) = texts {
                        for pin in stack {
                            pin.custom = Some(Box::new(CustomProperties {
                                own: texts.own.clone(),
                                library: texts.library.clone(),
                            }));
                        }
                    }
                    pins = rest;
                }
            }
        }
    }

    /// Puts the properties into the item that KiCad gave.
    fn put(&self, item: &mut Message) -> Result<(), ApiError> {
        if let Some(own) = &self.own {
            set_texts(item, own);
        }
        if self.pins.is_empty() {
            return Ok(());
        }
        let mut missing: BTreeSet<_> = self.pins.keys().collect();
        for child in item.messages_mut("definition.items") {
            let pin = child.message("item").and_then(Message::unpack);
            let Some(mut pin) = pin.filter(|p| p.kind() == "SchematicPin") else {
                continue;
            };
            let number = pin.text("number");
            let found = self.pins.get_key_value(number).or_else(|| {
                let stack = expand_stacked_pin_number(number)?;
                stack.iter().find_map(|n| self.pins.get_key_value(n))
            });
            if let Some((number, texts)) = found {
                missing.remove(number);
                let edited = Edited {
                    was: texts.was.clone(),
                    now: in_force(&texts.library, &texts.own),
                };
                let new = edited.on(texts_of(&pin));
                set_texts(&mut pin, &new);
                child.set("item", pin.pack());
            }
        }
        if let Some(number) = missing.first() {
            return Err(ApiError::UnexpectedAnswer(format!(
                "KiCad did not give pin {number} of {} in its definition",
                item_id(item)
            )));
        }
        Ok(())
    }
}

/// The properties of the pins of an item by number, to see whether KiCad kept them.
fn pins_in(item: &Message) -> Vec<(String, Texts)> {
    // A label has no pins.
    let has_pins = item.has_field("definition");
    let children = has_pins.then(|| item.messages("definition.items"));
    let children = children.into_iter().flatten();
    let pins = children.filter_map(|child| child.message("item")?.unpack());
    let pins = pins.filter(|p| p.kind() == "SchematicPin");
    let mut pins: Vec<_> = pins
        .map(|p| (p.text("number").to_owned(), texts_of(&p)))
        .collect();
    pins.sort();
    pins
}

/// The changes against what the schematic has.
struct Work<'a> {
    schematic: &'a Schematic,
    design: &'a Design,
    changes: &'a [ElectricalChange],
    out: ElectricalReport,
    new: BTreeMap<String, New>,
}

impl Work<'_> {
    /// Does to one object what a change says. Gives its new properties when they are others.
    fn take(&mut self, i: usize, own: &Texts, library: &Texts) -> Option<Texts> {
        match self.changes[i].step(own, library) {
            edit::Step::Already => self.out.already.push(i),
            edit::Step::Changed(now) => self.conflict(i, ElectricalConflict::Changed { now }),
            edit::Step::To(new) => {
                self.out.changed.push(i);
                return Some(new);
            }
        }
        None
    }

    fn conflict(&mut self, i: usize, why: ElectricalConflict) {
        self.out.conflicts.push((i, why));
    }

    /// The one object of several with a name. Without it there is a conflict.
    fn one<T>(&mut self, i: usize, mut found: Vec<(Option<String>, T)>) -> Option<(String, T)> {
        if found.len() > 1 {
            let ids = found.into_iter().filter_map(|(id, _)| id).collect();
            self.conflict(i, ElectricalConflict::SeveralOwners(ids));
            return None;
        }
        let found = found.pop().and_then(|(id, object)| Some((id?, object)));
        if found.is_none() {
            self.conflict(i, ElectricalConflict::NoOwner);
        }
        found
    }

    fn label(&mut self, i: usize, id: &str) -> Result<(), ApiError> {
        let design = self.design;
        let found = labels(design).filter(|(_, l)| l.uid.as_deref() == Some(id));
        let found = found.map(|(_, l)| (l.uid.clone(), l)).collect();
        let Some((id, label)) = self.one(i, found) else {
            return Ok(());
        };
        if label.kind == LabelKind::SheetPin {
            return Err(invalid(format!(
                "{id} is a pin of a sheet, and KiCad's API does not give their properties: use the hierarchical label \
                 inside the sheet, or another label on the net"
            )));
        }
        let known = self.new.get(&id).and_then(|n| n.own.as_ref());
        let own = known.unwrap_or(&label.custom).clone();
        if let Some(own) = self.take(i, &own, &Texts::new()) {
            self.new.entry(id).or_default().own = Some(own);
        }
        Ok(())
    }

    fn symbol(&mut self, i: usize, name: &str) {
        let design = self.design;
        let found = symbols(design, name).map(|s| (s.uid.clone(), s));
        let found = found.collect();
        let Some((id, symbol)) = self.one(i, found) else {
            return;
        };
        let known = self.new.get(&id).and_then(|n| n.own.clone());
        let own = known.or_else(|| symbol.custom.as_ref().map(|c| c.own.clone()));
        if let Some(own) = self.take(i, &own.unwrap_or_default(), &Texts::new()) {
            self.new.entry(id).or_default().own = Some(own);
        }
    }

    fn pin(&mut self, i: usize, name: &str, number: &str) -> Result<(), ApiError> {
        let design = self.design;
        let found = symbols(design, name).filter_map(|s| Some((s, pin_of(s, number)?)));
        let found = found.map(|(s, p)| (s.uid.clone(), (s, p))).collect();
        let Some((id, (symbol, pin))) = self.one(i, found) else {
            return Ok(());
        };
        let number = pin.number.as_str();
        let known = self.new.get(&id).and_then(|n| n.pins.get(number)).cloned();
        let mut texts = known.unwrap_or_else(|| {
            let custom = pin.custom.as_deref().cloned().unwrap_or_default();
            PinTexts {
                was: in_force(&custom.library, &custom.own),
                library: custom.library,
                own: custom.own,
            }
        });
        let property = self.changes[i].property;
        let of_library = self.changes[i].value.is_none()
            && !stated(&texts.own, property)
            && stated(&texts.library, property);
        if of_library {
            if !self.back_to_library(i, symbol, number, &mut texts.library)? {
                return Ok(());
            }
        } else if let Some(own) = self.take(i, &texts.own, &texts.library) {
            texts.own = own;
        } else {
            return Ok(());
        }
        let new = self.new.entry(id).or_default();
        new.pins.insert(number.to_owned(), texts);
        Ok(())
    }

    /// Takes off a value that is in the schematic's copy of the library symbol, where KiCad puts that of a pin when no other
    /// part uses the copy. The library has what counts then. Tells whether that is anything else.
    fn back_to_library(
        &mut self,
        i: usize,
        symbol: &SchSymbol,
        number: &str,
        copy: &mut Texts,
    ) -> Result<bool, ApiError> {
        let change = &self.changes[i];
        let Some(library) = self.library(&symbol.lib_id, number)? else {
            let message = format!(
                "{} of {} is in the schematic's copy of {}, and KiCad does not have that library to compare: it stays",
                change.property, change.owner, symbol.lib_id
            );
            let told = Diagnostic::warning(IN_LIBRARY_COPY, message);
            self.out.diagnostics.push(told);
            self.out.already.push(i);
            return Ok(false);
        };
        let mut new = copy.clone();
        for key in [change.property.key(), change.property.meta_key()] {
            match library.get(&key) {
                Some(text) => new.insert(key, text.clone()),
                None => new.remove(&key),
            };
        }
        if new == *copy {
            self.out.already.push(i);
            return Ok(false);
        }
        let now = copy.get(&change.property.key());
        let as_planned = |was: &String| was == now.map_or("", String::as_str);
        if !change.was.as_ref().is_none_or(as_planned) {
            let now = now.cloned();
            self.conflict(i, ElectricalConflict::Changed { now });
            return Ok(false);
        }
        *copy = new;
        self.out.changed.push(i);
        Ok(true)
    }

    /// The properties of a pin in the library itself. `None` when KiCad does not have the symbol.
    fn library(&self, id: &str, number: &str) -> Result<Option<Texts>, ApiError> {
        let Ok(id) = library_id(id) else {
            return Ok(None);
        };
        let client = self.schematic.client();
        load_libraries(client, LibraryType::Symbol);
        let found = client.library_definitions(LibraryType::Symbol, &[id], Some(&**self.schematic));
        let found = match found {
            Err(ApiError::NotFound { .. } | ApiError::Refused { .. }) => return Ok(None),
            found => found?,
        };
        let pins = found
            .first()
            .map(|s| library_pins(s.messages("items"), number));
        Ok(pins.and_then(|pins| pins.first().map(texts_of)))
    }
}

fn stated(texts: &Texts, property: Property) -> bool {
    texts.contains_key(&property.key()) || texts.contains_key(&property.meta_key())
}

/// Sets electrical properties of placed symbols, their pins, labels and directives in the open schematic, as one undo step.
/// Changes that do not fit any more are conflicts, and all others are made, as in
/// [`change_electrical`](crate::edit::change_electrical) for a file.
///
/// KiCad takes the properties of a placed pin from the schematic's copy of its library symbol. When other parts use the
/// copy, KiCad makes one for the changed part. When none does, KiCad changes the copy, so that the value reads as one of the
/// library; a diagnostic says so.
///
/// After any change of a pin through its API, KiCad 11.0.0-rc1 takes the symbol for another than the library's, and its
/// electrical rule check warns of `lib_symbol_mismatch`. It can also crash when a second unit of a part is changed, so there
/// a part with several units is refused before anything is sent. The change of a file has neither effect.
///
/// # Errors
/// [`ApiError::Invalid`] when a value is none of its property, the property cannot be on its object, or KiCad's API has no
/// place for it: library symbols with their pins, and the pins of sheets; or when it could crash KiCad. Nothing is changed then. Or when KiCad refuses a
/// change or does not keep it, which drops the whole step.
///
/// # Examples
///
/// ```no_run
/// use ecad_model::electrical::{Property, Value};
/// use kicad_tools::edit::{ElectricalChange, PropertyOwner};
/// use kicad_tools::live::{Client, ops};
///
/// let change = ElectricalChange {
///     owner: PropertyOwner::Pin { symbol: "U1".into(), pin: "2".into() },
///     property: Property::RiseTimeS,
///     value: Some(Value::Number(8e-10)),
///     meta: None,
///     was: None,
/// };
/// let schematic = Client::connect()?.schematic()?;
/// let report = ops::change_electrical(&schematic, &[change], &ops::Step::default())?;
/// println!("{} changed", report.changed.len());
/// # Ok::<(), kicad_tools::live::ApiError>(())
/// ```
pub fn change_electrical(
    schematic: &Schematic,
    changes: &[ElectricalChange],
    step: &Step,
) -> Result<ElectricalReport, ApiError> {
    Ok(change(schematic, changes, step)?.0)
}

/// [`change_electrical`], with the schematic as it is afterwards. After a dry run it is as it would be.
pub(in crate::live) fn change(
    schematic: &Schematic,
    changes: &[ElectricalChange],
    step: &Step,
) -> Result<(ElectricalReport, Design), ApiError> {
    let wrong = |c: &ElectricalChange| c.fault().or_else(|| unsupported(c));
    let faults: Vec<_> = changes.iter().filter_map(wrong).collect();
    if !faults.is_empty() {
        return Err(invalid(faults.join("; ")));
    }
    let mut design = schematic.design()?;
    let mut work = Work {
        schematic,
        design: &design,
        changes,
        out: ElectricalReport::default(),
        new: BTreeMap::new(),
    };
    for (i, change) in changes.iter().enumerate() {
        match &change.owner {
            PropertyOwner::Label { id } => work.label(i, id)?,
            PropertyOwner::Symbol { symbol } => work.symbol(i, symbol),
            PropertyOwner::Pin { symbol, pin } => work.pin(i, symbol, pin)?,
            PropertyOwner::LibrarySymbol { .. } | PropertyOwner::LibraryPin { .. } => {}
        }
    }
    let Work { mut out, new, .. } = work;
    if new.is_empty() {
        return Ok((out, design));
    }
    let mut items = on_sheets(schematic, &new)?;
    if new.keys().any(|id| symbols(&design, id).next().is_some()) {
        let placed = Placed::read(schematic.clone())?;
        for (_, items) in &mut items {
            placed.ready(items)?;
        }
    }
    step.send(schematic, "Change electrical properties", || {
        for (sheet, items) in items {
            let sent = items.iter();
            let mut sent: BTreeMap<_, _> = sent
                .map(|i| (item_id(i).to_owned(), (texts_of(i), pins_in(i))))
                .collect();
            for item in step.update(&sheet, items)? {
                let id = item_id(&item);
                let kept = |(own, pins): &(Texts, Vec<_>)| {
                    // Without a change of its pins a symbol goes without them.
                    *own == texts_of(&item) && (pins.is_empty() || *pins == pins_in(&item))
                };
                if !sent.remove(id).as_ref().is_some_and(kept) {
                    return Err(ApiError::UnexpectedAnswer(format!(
                        "KiCad did not keep the properties of {id}"
                    )));
                }
            }
        }
        Ok(())
    })?;
    out.applied = !step.dry_run;
    if out.applied && new.values().any(|n| !n.pins.is_empty()) {
        // Where KiCad put the values of pins only shows in the schematic itself.
        design = schematic.design()?;
        out.diagnostics.extend(in_library_copy(&design, &new));
    } else {
        for (id, new) in &new {
            new.show(id, &mut design);
        }
    }
    Ok((out, design))
}

/// The changed items by the sheets they are on, for KiCad 11.0.0-rc1 changes an item only through its own sheet. A sheet that
/// is used twice has one drawing, which is changed once.
fn on_sheets(
    schematic: &Schematic,
    new: &BTreeMap<String, New>,
) -> Result<Vec<(Schematic, Vec<Message>)>, ApiError> {
    let mut missing: BTreeSet<&str> = new.keys().map(String::as_str).collect();
    let mut out = Vec::new();
    for sheet in schematic.sheets()? {
        if missing.is_empty() {
            break;
        }
        let sheet = schematic.on(&sheet);
        let mut items = sheet.items(&KINDS)?;
        items.retain(|item| missing.remove(item_id(item)));
        for item in &mut items {
            if let Some(new) = new.get(item_id(item)) {
                new.put(item)?;
            }
        }
        if !items.is_empty() {
            out.push((sheet, items));
        }
    }
    match missing.first() {
        Some(id) => Err(ApiError::not_found("item", *id)),
        None => Ok(out),
    }
}

/// Says which pins have their new value in the schematic's copy of a library symbol.
fn in_library_copy(design: &Design, new: &BTreeMap<String, New>) -> Option<Diagnostic> {
    let mut pins = Vec::new();
    for (id, new) in new {
        let Some(symbol) = symbols(design, id).next() else {
            continue;
        };
        for (number, texts) in &new.pins {
            let own = pin_of(symbol, number).and_then(|p| p.custom.as_ref());
            if !texts.own.is_empty() && own.is_none_or(|c| c.own.is_empty()) {
                pins.push(format!("{} pin {number}", symbol.designator));
            }
        }
    }
    (!pins.is_empty()).then(|| {
        let message = "no other part uses the schematic's copy of this library symbol, so KiCad changed the copy, and \
                       these values read as those of the library";
        let mut told = Diagnostic::info(IN_LIBRARY_COPY, message);
        told.items = pins;
        told
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-EM-2.4: the pins of two body styles have one number, and what others keep there can differ.
    #[test]
    fn pins_of_one_number_keep_what_else_they_have() {
        let texts = |volts: &str, note: &str| {
            let all = [("em.v1.voltage_swing_v", volts), ("note", note)];
            Texts::from(all.map(|(k, v)| (k.to_owned(), v.to_owned())))
        };
        let mut item = Message::new("schematic.types.SchematicSymbolInstance");
        for note in ["plain", "de morgan"] {
            let mut pin = Message::new("schematic.types.SchematicPin").with("number", "1");
            set_texts(&mut pin, &texts("3", note));
            let child = Message::new("schematic.types.SchematicSymbolChild");
            item.push("definition.items", child.with("item", pin.pack()));
        }
        let pin = PinTexts {
            was: texts("3", "plain"),
            library: texts("3", "plain"),
            own: Texts::from([("em.v1.voltage_swing_v".to_owned(), "5".to_owned())]),
        };
        let new = New {
            own: None,
            pins: BTreeMap::from([("1".to_owned(), pin)]),
        };
        new.put(&mut item).unwrap();
        let expected = ["de morgan", "plain"].map(|note| ("1".to_owned(), texts("5", note)));
        assert_eq!(pins_in(&item), expected);
    }
}
