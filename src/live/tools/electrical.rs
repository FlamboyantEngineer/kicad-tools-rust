//! Tools that read and change the electrical properties in the open schematic.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::Design;
use ecad_model::electrical::{
    Level, Meta, Origin, Property, Source, Target, VERSION, Value, is_key, resolve,
};
use ecad_model::schematic::{CustomProperties, LabelKind, NetLabel, Pin, SchSymbol};
use serde_json::{Value as Json, json};

use super::super::ApiError;
use super::super::ops::electrical::{change, labels, symbols};
use super::super::ops::names::fits;
use super::schematic::to_edit;
use super::{Args, Effect, Entry, Scope, Toolbox, invalid, page, revision, step_of};
use crate::edit::{ElectricalChange, PropertyOwner};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_electrical_properties",
        description: "The electrical properties (em.v1) of placed symbols, their pins, labels and directives in the open schematic. own has the texts on the object itself, library those of its library symbol or pin. effective has the values in force for this one object, each with where it comes from and what it replaces; a value that is missing is not known. faults says what is wrong and counts for nothing. The effective values of a pin leave out what labels say about its net. Values are in SI units. Without references and labels: everything that states something.",
        effect: Effect::Reads,
        scope: Scope::Schematic,
        properties: r#"
            "references": {"type": "array", "items": {"type": "string"}, "description": "References or ids of symbols. All their pins are listed, also those that state nothing."},
            "labels": {"type": "array", "items": {"type": "string"}, "description": "Ids of labels and directives, or net names, or patterns with * and ?."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Symbols and labels. Default 50."}"#,
        required: &[],
        run: get,
    },
    Entry {
        name: "edit_electrical_properties",
        description: "Set or reset electrical properties of placed symbols, single pins, labels and directives in the open schematic, in one undo step. Each change is for one property of one object. A change whose was does not hold any more is left out and listed in conflicts, and the others are made. objects has the values in force afterwards, also in a dry run. Defaults of library symbols are changed in the library, not here. Parts with several units are refused in KiCad 11.0.0-rc1, which can crash on them: change the closed file.",
        effect: Effect::Edits,
        scope: Scope::Schematic,
        properties: r#"
            "changes": {"type": "array", "items": {"type": "object", "properties": {
                "reference": {"type": "string", "description": "A placed symbol, or its id. One with several units on the schematic needs the id, except for a pin."},
                "pin": {"type": "string", "description": "The number of a pin of it, for a value of this pin."},
                "label": {"type": "string", "description": "In place of a reference: the id of a label or directive, for a value of its net."},
                "property": {"enum": ["spectrum", "susceptibility_spectrum", "repetition_frequency_hz", "rise_time_s", "fall_time_s", "edge_time_basis", "voltage_low_v", "voltage_high_v", "voltage_swing_v", "current_swing_a", "supply_voltage_v", "supply_rails_v", "source_impedance_ohm", "load_impedance_ohm", "input_capacitance_f", "output_capacitance_f", "receiver_vil_max_v", "receiver_vih_min_v", "allowable_noise_v", "target_impedance_ohm", "target_diff_impedance_ohm", "operating_mode", "drive_setting", "slew_setting", "ibis_file", "ibis_component", "ibis_model", "ibis_pin", "role", "aggressiveness", "susceptibility", "routing_priority"]},
                "value": {"type": ["number", "string", "array", "object"], "items": {"type": "object"}, "description": "In SI units, such as 1e-9 for a rise time of 1 ns. supply_rails_v has volts by name, such as {\"VDD\": 1.8}. A spectrum is a list of {\"f_min_hz\", \"f_max_hz\", \"level\", \"kind\"}."},
                "reset": {"type": "boolean", "description": "In place of a value: take the property off this object, with its evidence, so that the library's counts again."},
                "evidence": {"type": "object", "description": "Where the value comes from. Give it whenever it is known.", "properties": {
                    "source_kind": {"enum": ["datasheet", "ibis", "measurement", "user", "estimate", "derived"]},
                    "source_ref": {"type": "string", "description": "File or address with revision and page or table."},
                    "confidence": {"enum": ["high", "medium", "low", "unknown"]},
                    "conditions": {"type": "object", "description": "Such as supply, temperature, load and thresholds."},
                    "note": {"type": "string"},
                    "dependencies": {"type": "array", "items": {"type": "string"}}}},
                "was": {"type": "string", "description": "The text in own, or in library when own has none, that this change was planned on. Empty for none."}},
                "required": ["property"]}}"#,
        required: &["changes"],
        run: edit,
    },
];

type Texts = BTreeMap<String, String>;

/// An object that speaks for a pin, symbol or label.
fn source<'p>(level: Level, object: &str, properties: &'p Texts) -> Source<'p> {
    let origin = Origin {
        level,
        object: object.to_owned(),
        sheet: String::new(),
        uid: None,
        pin: None,
    };
    Source { origin, properties }
}

/// What a row says about one object: its own texts, those of its library, and the values that count.
fn described(
    mut row: Json,
    [own, library]: [&Texts; 2],
    sources: &[Source<'_>],
    target: Target,
) -> Result<Json, ApiError> {
    let texts = |all: &Texts| -> BTreeMap<String, String> {
        let ours = all.iter().filter(|(k, _)| is_key(k));
        ours.map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    let resolved = resolve(sources, target);
    let json = |value: serde_json::Result<Json>| {
        value.map_err(|e| ApiError::UnexpectedAnswer(e.to_string()))
    };
    for (key, texts) in [("own", texts(own)), ("library", texts(library))] {
        if !texts.is_empty() {
            row[key] = json!(texts);
        }
    }
    if !resolved.values.is_empty() {
        row["effective"] = json(serde_json::to_value(&resolved.values))?;
    }
    if !resolved.faults.is_empty() {
        row["faults"] = json(serde_json::to_value(&resolved.faults))?;
    }
    Ok(row)
}

/// The designators of a symbol: several on a sheet that is used more than once.
fn designators(symbol: &SchSymbol) -> BTreeSet<&str> {
    let all = symbol.instance_designators.values().map(String::as_str);
    let all: BTreeSet<_> = all.collect();
    if all.is_empty() {
        return BTreeSet::from([symbol.designator.as_str()]);
    }
    all
}

/// Whether some of the properties are electrical ones.
fn states(custom: Option<&CustomProperties>) -> bool {
    custom.is_some_and(|c| c.own.keys().chain(c.library.keys()).any(|k| is_key(k)))
}

fn pin_row(symbol: &SchSymbol, pin: &Pin, part: &CustomProperties) -> Result<Json, ApiError> {
    let none = CustomProperties::default();
    let custom = pin.custom.as_deref().unwrap_or(&none);
    let name = format!("{} pin {}", symbol.designator, pin.number);
    let sources = [
        source(Level::LibrarySymbol, &symbol.lib_id, &part.library),
        source(Level::LibraryPin, &symbol.lib_id, &custom.library),
        source(Level::Symbol, &symbol.designator, &part.own),
        source(Level::Pin, &name, &custom.own),
    ];
    let mut row = json!({ "number": pin.number });
    if !pin.name.is_empty() && pin.name != "~" {
        row["name"] = json!(pin.name);
    }
    let texts = [&custom.own, &custom.library];
    described(row, texts, &sources, Target::Endpoint)
}

/// A symbol with those of its pins that `shown` lets through.
fn symbol_row(symbol: &SchSymbol, shown: impl Fn(&Pin) -> bool) -> Result<Json, ApiError> {
    let none = CustomProperties::default();
    let part = symbol.custom.as_deref().unwrap_or(&none);
    let sources = [
        source(Level::LibrarySymbol, &symbol.lib_id, &part.library),
        source(Level::Symbol, &symbol.designator, &part.own),
    ];
    let row = json!({ "references": designators(symbol), "id": symbol.uid,
        "library_id": symbol.lib_id });
    let texts = [&part.own, &part.library];
    let mut row = described(row, texts, &sources, Target::Endpoint)?;
    let pins = symbol.pins.iter().filter(|p| shown(p));
    let pins: Vec<_> = pins
        .map(|p| pin_row(symbol, p, part))
        .collect::<Result<_, _>>()?;
    if !pins.is_empty() {
        row["pins"] = json!(pins);
    }
    Ok(row)
}

fn label_row(sheet: &str, label: &NetLabel) -> Result<Json, ApiError> {
    let kind = match label.kind {
        LabelKind::Local => "label",
        LabelKind::Global => "global_label",
        LabelKind::Hierarchical => "hierarchical_label",
        LabelKind::Directive => "directive",
        LabelKind::SheetPin => "sheet_pin",
        LabelKind::Power => "power",
    };
    let mut row = json!({ "label": label.uid, "kind": kind, "sheet": sheet });
    if !label.text.text.is_empty() {
        row["net"] = json!(label.text.text);
    }
    let sources = [source(Level::Net, &label.text.text, &label.custom)];
    let texts = [&label.custom, &Texts::new()];
    described(row, texts, &sources, Target::Net)
}

fn get(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let schematic = kicad.schematic()?;
    let (references, nets) = (args.filter("references")?, args.filter("labels")?);
    let now = revision(&schematic)?;
    let design = schematic.design()?;
    let mut rows = Vec::new();
    for name in &references {
        let before = rows.len();
        for symbol in symbols(&design, name) {
            rows.push(symbol_row(symbol, |_| true)?);
        }
        if rows.len() == before {
            return Err(ApiError::not_found("symbol", *name));
        }
    }
    for name in &nets {
        let is_pattern = name.contains(['*', '?']);
        let mut found = labels(&design).filter(|(_, l)| {
            let net = &l.text.text;
            l.uid.as_deref() == Some(name) || net == name || is_pattern && fits(name, net)
        });
        let before = rows.len();
        found.try_for_each(|(sheet, label)| {
            rows.push(label_row(sheet, label)?);
            Ok::<_, ApiError>(())
        })?;
        if rows.len() == before && !is_pattern {
            return Err(ApiError::not_found("label", *name));
        }
    }
    if references.is_empty() && nets.is_empty() {
        let sheets = design.schematic.iter().flat_map(|s| &s.sheets);
        for symbol in sheets.flat_map(|s| &s.symbols) {
            let of_pin = |p: &Pin| states(p.custom.as_deref());
            if states(symbol.custom.as_deref()) || symbol.pins.iter().any(of_pin) {
                rows.push(symbol_row(symbol, of_pin)?);
            }
        }
        for (sheet, label) in labels(&design) {
            if label.custom.keys().any(|k| is_key(k)) {
                rows.push(label_row(sheet, label)?);
            }
        }
    }
    let mut out = page(args, "objects", rows, 50)?;
    out["schema_version"] = json!(VERSION);
    out["revision"] = json!(now);
    Ok(out)
}

/// One change as the arguments give it.
fn change_of(args: &Args) -> Result<ElectricalChange, ApiError> {
    let name = args.needs_text("property")?;
    let property =
        Property::from_name(name).ok_or_else(|| invalid(format!("no property {name}")))?;
    let (reference, pin) = (args.text("reference")?, args.text("pin")?);
    let owner = match (reference, pin, args.text("label")?) {
        (Some(symbol), None, None) => PropertyOwner::Symbol {
            symbol: symbol.to_owned(),
        },
        (Some(symbol), Some(pin), None) => PropertyOwner::Pin {
            symbol: symbol.to_owned(),
            pin: pin.to_owned(),
        },
        (None, None, Some(id)) => PropertyOwner::Label { id: id.to_owned() },
        (None, Some(_), _) => return Err(invalid("pin needs the reference of its symbol")),
        _ => return Err(invalid("a change is for a reference or for a label")),
    };
    let value = args
        .get("value")
        .map(|v| Value::parse(property, &v.to_string()));
    let value = value.transpose();
    let value = value.map_err(|why| invalid(format!("{name} of {owner}: {why}")))?;
    if value.is_some() == args.flag("reset")?.unwrap_or(false) {
        return Err(invalid(format!(
            "{name} of {owner} needs either a value or reset"
        )));
    }
    let meta = args.get("evidence").map(|v| Meta::parse(&v.to_string()));
    let meta = meta.transpose();
    let meta = meta.map_err(|why| invalid(format!("evidence of {name} of {owner}: {why}")))?;
    Ok(ElectricalChange {
        owner,
        property,
        value,
        meta,
        was: args.text("was")?.map(str::to_owned),
    })
}

/// The objects of `changes` as they are in `design`, each once with the pins that the changes name.
fn touched(design: &Design, changes: &[&ElectricalChange]) -> Result<Vec<Json>, ApiError> {
    let mut parts: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut nets = BTreeSet::new();
    for change in changes {
        match &change.owner {
            PropertyOwner::Label { id } => {
                nets.insert(id.as_str());
            }
            PropertyOwner::Pin { symbol, pin } => {
                parts.entry(symbol).or_default().insert(pin);
            }
            PropertyOwner::Symbol { symbol } => {
                parts.entry(symbol).or_default();
            }
            PropertyOwner::LibrarySymbol { .. } | PropertyOwner::LibraryPin { .. } => {}
        }
    }
    let mut rows = Vec::new();
    for (name, pins) in parts {
        let shown = |p: &Pin| pins.contains(p.number.as_str());
        for symbol in symbols(design, name) {
            if pins.is_empty() || symbol.pins.iter().any(shown) {
                rows.push(symbol_row(symbol, shown)?);
            }
        }
    }
    for (sheet, label) in labels(design) {
        if label.uid.as_deref().is_some_and(|id| nets.contains(id)) {
            rows.push(label_row(sheet, label)?);
        }
    }
    Ok(rows)
}

fn edit(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let changes = args.objects("changes")?;
    let changes: Vec<_> = changes.iter().map(change_of).collect::<Result<_, _>>()?;
    if changes.is_empty() {
        return Err(invalid("changes is empty"));
    }
    let schematic = to_edit(kicad, args)?;
    let (report, design) = change(&schematic, &changes, &step_of(args)?)?;
    let conflicts = report.conflicts.iter().map(|(at, why)| {
        let change = &changes[*at];
        json!({ "change": at, "object": change.owner.to_string(),
            "property": change.property, "why": why.to_string() })
    });
    let conflicts: Vec<_> = conflicts.collect();
    let made: Vec<_> = report.changed.iter().map(|at| &changes[*at]).collect();
    let mut out = json!({ "applied": report.applied, "schema_version": VERSION,
        "changed": report.changed, "already": report.already, "objects": touched(&design, &made)? });
    if !conflicts.is_empty() {
        out["conflicts"] = json!(conflicts);
    }
    if !report.diagnostics.is_empty() {
        let notes = report.diagnostics.iter();
        out["notes"] = notes
            .map(|d| json!({ "code": d.code, "message": d.message, "about": d.items }))
            .collect();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-EM-3.3: the tool knows the properties of the model, in its order.
    #[test]
    fn the_schema_lists_every_property() {
        let tool = super::super::tools();
        let tool = tool.iter().find(|t| t.name == "edit_electrical_properties");
        let change = &tool.unwrap().schema["properties"]["changes"]["items"];
        let names = Property::ALL.map(Property::name);
        assert_eq!(change["properties"]["property"]["enum"], json!(names));
    }

    /// KT-EM-1.3: the schema lets through every kind of value, also supplies by name.
    #[test]
    fn supplies_by_name_can_be_set() {
        let tool = super::super::tools();
        let tool = tool.iter().find(|t| t.name == "edit_electrical_properties");
        let change = &tool.unwrap().schema["properties"]["changes"]["items"];
        let types = &change["properties"]["value"]["type"];
        assert_eq!(*types, json!(["number", "string", "array", "object"]));
        let given = json!({"reference": "U1", "property": "supply_rails_v",
            "value": {"VDD": 1.8, "VEE": -5}});
        let change = change_of(&Args(given.as_object().unwrap())).unwrap();
        let rails = [("VDD".to_owned(), 1.8), ("VEE".to_owned(), -5.0)];
        assert_eq!(change.value, Some(Value::Rails(rails.into())));
    }
}
