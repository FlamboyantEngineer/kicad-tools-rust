//! New symbols with their nets.

use std::collections::{BTreeMap, BTreeSet};

use super::super::proto::Message;
use super::super::{ApiError, Schematic};
use super::connect::{Connector, NetStyle, Wanted, no_connect};
use super::step::on_document;
use super::symbols::{
    Mirror, Pin, Placed, check_fields, check_reference, find_pin, mirror, pins_of, reference,
    set_field, split_reference, template,
};
use super::{Step, invalid};

/// A symbol for [`place_symbols`].
#[derive(Debug, Clone)]
pub struct NewSymbol<'a> {
    /// The library symbol, such as `Device:R`.
    pub library_id: &'a str,
    /// The name or path of its sheet. Without one it is the root sheet.
    pub sheet: Option<&'a str>,
    /// The place.
    pub at: [i64; 2],
    /// 0, 90, 180 or 270, counterclockwise.
    pub angle: u16,
    /// A mirror after the turn.
    pub mirror: Option<Mirror>,
    /// The unit, from 1.
    pub unit: u32,
    /// The reference. Without one it is the next that is free, such as `R12`.
    pub reference: Option<&'a str>,
    /// Texts of fields by name, such as `Value` and `Footprint`. The others are as in the library.
    pub fields: Vec<(&'a str, &'a str)>,
    /// Whether the part stays off the board. Without this it is as in the library.
    pub do_not_populate: Option<bool>,
    /// Nets by the number of the pin.
    pub connect: Vec<(&'a str, &'a str)>,
    /// The numbers of pins that are left open on purpose.
    pub no_connect: Vec<&'a str>,
}

impl<'a> NewSymbol<'a> {
    /// The first unit of a library symbol, on the root sheet and with the next free reference.
    pub fn new(library_id: &'a str, at: [i64; 2]) -> Self {
        Self {
            library_id,
            sheet: None,
            at,
            angle: 0,
            mirror: None,
            unit: 1,
            reference: None,
            fields: Vec::new(),
            do_not_populate: None,
            connect: Vec::new(),
            no_connect: Vec::new(),
        }
    }
}

/// A symbol that [`place_symbols`] placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedSymbol {
    /// Its reference.
    pub reference: String,
    /// The names of its sheet, such as `/Power/`.
    pub sheet: String,
    /// The pins of the unit.
    pub pins: Vec<Pin>,
}

/// What [`place_symbols`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceReport {
    /// Whether the schematic was changed: not in a dry run.
    pub applied: bool,
    /// The symbols, in the order they were given.
    pub placed: Vec<PlacedSymbol>,
    /// How many items were made, with labels, power symbols, wires and marks.
    pub created: usize,
}

/// Places symbols from libraries and puts nets on their pins. The next free references start after those
/// that the call gives itself.
///
/// # Errors
/// When there is no such library symbol, unit, pin or sheet, when a reference is placed already or pins on
/// one place would get different nets, and as [`Document::commit`](super::super::Document::commit).
pub fn place_symbols(
    schematic: &Schematic,
    symbols: &[NewSymbol],
    style: &NetStyle,
    step: &Step,
) -> Result<PlaceReport, ApiError> {
    if symbols.is_empty() {
        return Err(invalid("there are no symbols to place"));
    }
    let placed = Placed::read(schematic.clone())?;
    if placed.sheets.is_empty() {
        return Err(invalid("the schematic has no sheet"));
    }
    let mut connector = Connector::new(&placed, *style);
    let mut taken: BTreeSet<(String, i64)> = placed
        .symbols
        .iter()
        .map(|(_, s)| (reference(s).to_owned(), s.int("unit.unit").max(1)))
        .collect();
    let mut by_sheet: BTreeMap<usize, Vec<Message>> = BTreeMap::new();
    let mut report = Vec::new();
    for (prefix, number) in symbols.iter().filter_map(|s| split_reference(s.reference?)) {
        let highest = connector.highest.entry(prefix.to_owned()).or_insert(0);
        *highest = number.max(*highest);
    }
    for new in symbols {
        let (id, unit) = (new.library_id, new.unit);
        let names: Vec<_> = new.fields.iter().map(|(name, _)| *name).collect();
        check_fields(&names, "reference")?;
        on_document(&format!("the place of {id}"), new.at)?;
        let at_sheet = placed.sheet(new.sheet)?;
        let on = schematic.on(&placed.sheets[at_sheet]);
        let mut symbol = template(&on, id, new.at, new.angle, unit)?;
        let units = symbol.int("definition.unit_count").max(1);
        if !(1..=units).contains(&i64::from(unit)) {
            return Err(invalid(format!("{id} has no unit {unit}")));
        }
        if let Some(axis) = new.mirror {
            mirror(&mut symbol, axis);
        }
        let name = if let Some(name) = new.reference {
            check_reference(name)?;
            name.to_owned()
        } else {
            let prefix = reference(&symbol);
            let prefix = prefix.trim_end_matches(|c: char| c == '?' || c.is_ascii_digit());
            connector.next(if prefix.is_empty() { "U" } else { prefix })
        };
        if !taken.insert((name.clone(), unit.into())) {
            return Err(invalid(format!("{name} is placed already")));
        }
        set_field(&mut symbol, "Reference", Some(&name))?;
        for (field, text) in &new.fields {
            set_field(&mut symbol, field, Some(text))?;
        }
        if let Some(dnp) = new.do_not_populate {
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
        for (number, net) in &new.connect {
            let pin = find(number)?;
            // Stacked pins share one end.
            let what = format!("pin {number} of {id}");
            if wanted.first(&what, at_sheet, &pin, None, Some((net, None)))? {
                items.extend(connector.connect(&pin, net, None)?);
            }
        }
        for number in &new.no_connect {
            let pin = find(number)?;
            let what = format!("pin {number} of {id}");
            if wanted.first(&what, at_sheet, &pin, None, None)? {
                items.push(no_connect(pin.at));
            }
        }
        report.push(PlacedSymbol {
            reference: name,
            sheet: placed.sheets[at_sheet].names.clone(),
            pins,
        });
        let all = by_sheet.entry(at_sheet).or_default();
        all.push(symbol);
        all.extend(items);
    }
    let created = step.make(schematic, "Place symbols", || {
        let mut made = 0;
        for (sheet, items) in &by_sheet {
            made += schematic.on(&placed.sheets[*sheet]).create(items)?.len();
        }
        Ok(made)
    })?;
    Ok(PlaceReport {
        applied: !step.dry_run,
        placed: report,
        created,
    })
}
