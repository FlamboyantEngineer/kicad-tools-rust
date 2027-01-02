//! Tools that read and edit the open schematic.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

use serde_json::{Value as Json, json};

use super::super::geometry::point;
use super::super::ops::connect::shape_of;
use super::super::ops::sheets::{MAX_OFFSET, SheetFiles, sheet_name, sheet_symbol};
use super::super::ops::symbols::{
    Placed, check_fields, check_reference, find_pin, mirror, move_fields, pin_nets, pins_of,
    quarters, reference, set_field, split_reference,
};
use super::super::ops::{
    self, Connections, CopyOptions, LabelKind, Mirror, NetMark, NetStyle, NewSymbol, Pin, PinName,
    PinNet, WireEnd,
};
use super::super::proto::Message;
use super::super::schematic::orientation;
use super::super::{ApiError, LibraryType, Schematic, item_id, nm, vector};
use super::board::lock;
use super::items::{row, rows};
use super::sheets::new_sheet;
use super::{
    Args, Effect, Entry, Scope, Toolbox, at, done, expect_revision, fits, invalid, library_id,
    load_libraries, page, sheet, step, step_of, update, vector_nm,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "list_schematic_nets",
        description: "The nets of the open schematic with their pins, such as R1.2, over all sheets.",
        effect: Effect::Reads,
        scope: Scope::Schematic,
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
        scope: Scope::Schematic,
        properties: r#"
            "references": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids."}"#,
        required: &["references"],
        run: pins,
    },
    Entry {
        name: "place_symbols",
        description: "Place symbols from libraries on the schematic and connect their pins, all in one undo step. connect maps pin numbers to nets: each pin gets a label facing away from the symbol, or the power symbol named like the net. no_connect marks pins left open on purpose. The reply gives the place of every pin. Keep everything on the 1.27 mm grid.",
        effect: Effect::Edits,
        scope: Scope::Schematic,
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
        scope: Scope::Schematic,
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
        description: "Change placed symbols: reference, value, footprint, other fields, flags, place, or the library symbol. Values and fields go to every unit of a part. Use ids for parts that share a reference. Wires stay where they are when a symbol moves.",
        effect: Effect::Edits,
        scope: Scope::Schematic,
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
        scope: Scope::Schematic,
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
        scope: Scope::Schematic,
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
        scope: Scope::Schematic,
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

fn pin_row(pin: &Pin, net: Option<&str>) -> Json {
    let mut out = json!({ "number": pin.number, "type": pin.kind, "at": at(pin.at),
        "away": pin.away.name() });
    if !pin.name.is_empty() && pin.name != "~" {
        out["name"] = json!(pin.name);
    }
    if let Some(net) = net {
        out["net"] = json!(net);
    }
    out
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

const SHAPES: [&str; 5] = ["input", "output", "bidirectional", "tristate", "passive"];

/// The highest unit of a symbol that is looked for; KiCad's own symbols have far fewer.
const MAX_UNIT: u32 = 10_000;

/// Checks the references that symbols are to have: a new one is not that of another part.
fn check_renamed(
    placed: &Placed,
    changed: &BTreeMap<usize, Message>,
    groups: &BTreeMap<&str, Group>,
) -> Result<(), ApiError> {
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
                && match groups.get(old) {
                    Some(Group::Units(_)) => true,
                    Some(Group::Separate) => item_id(its) == item_id(symbol),
                    None => unit(its) != unit(symbol),
                };
            if !same {
                return Err(invalid(format!("{new} would be used twice")));
            }
        }
    }
    Ok(())
}

/// How the arguments of a tool draw nets.
fn net_style<'a>(args: &Args<'a>) -> Result<NetStyle<'a>, ApiError> {
    let usual = NetStyle::default();
    Ok(NetStyle {
        label: match net_mark(args, "label_kind")? {
            Some(NetMark::Label(kind)) => kind,
            None => usual.label,
            Some(NetMark::Power) => {
                return Err(invalid("label_kind is global or local or hierarchical"));
            }
        },
        power_library: args.text("power_library")?.unwrap_or(usual.power_library),
        stub: length(args, "stub")?.map_or(usual.stub, nm),
    })
}

fn net_mark(args: &Args, key: &str) -> Result<Option<NetMark>, ApiError> {
    let marks = [
        ("global", NetMark::Label(LabelKind::Global)),
        ("local", NetMark::Label(LabelKind::Local)),
        ("hierarchical", NetMark::Label(LabelKind::Hierarchical)),
        ("power", NetMark::Power),
    ];
    let name = choice(args, key, &marks.map(|(name, _)| name))?;
    Ok(marks
        .into_iter()
        .find_map(|(n, m)| (Some(n) == name).then_some(m)))
}

/// The mirror of a symbol; `none` and no mirror are the same here.
fn axis(args: &Args) -> Result<Option<Mirror>, ApiError> {
    let axis = choice(args, "mirror", &["x", "y", "none"])?;
    Ok(match axis {
        Some("x") => Some(Mirror::X),
        Some("y") => Some(Mirror::Y),
        _ => None,
    })
}

fn place_symbols(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut symbols = Vec::new();
    for one in args.objects("symbols")? {
        let id = one.needs_text("library_id")?;
        let mut new = NewSymbol::new(id, place_of(&one, id)?.map(nm));
        new.sheet = one.text("sheet")?;
        new.angle = quarter_turn(&one)?.unwrap_or(0);
        new.mirror = axis(&one)?;
        new.unit = integer(&one, "unit", 1..=MAX_UNIT)?.unwrap_or(1);
        new.reference = one.text("reference")?;
        for (key, field) in [("value", "Value"), ("footprint", "Footprint")] {
            new.fields.extend(one.text(key)?.map(|text| (field, text)));
        }
        if let Some(fields) = one.object("fields")? {
            new.fields.extend(texts_of(&fields)?);
        }
        new.do_not_populate = one.flag("dnp")?;
        if let Some(nets) = one.object("connect")? {
            new.connect = texts_of(&nets)?;
        }
        new.no_connect = one.texts("no_connect")?;
        symbols.push(new);
    }
    let style = net_style(args)?;
    let schematic = to_edit(kicad, args)?;
    let report = ops::place_symbols(&schematic, &symbols, &style, &step_of(args)?)?;
    let placed = report.placed.iter().map(|s| {
        let pins: Vec<_> = s.pins.iter().map(|p| pin_row(p, None)).collect();
        json!({ "reference": s.reference, "sheet": s.sheet, "pins": pins })
    });
    let placed: Vec<_> = placed.collect();
    Ok(done(
        report.applied,
        json!({ "placed": placed, "created_items": report.created }),
    ))
}

/// The members of an object that are all texts.
fn texts_of<'a>(object: &Args<'a>) -> Result<Vec<(&'a str, &'a str)>, ApiError> {
    let keys = object.0.keys();
    keys.map(|key| Ok((key.as_str(), object.needs_text(key)?)))
        .collect()
}

fn connect_pins(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut pins = Vec::new();
    for one in args.objects("connections")? {
        let to = if one.flag("no_connect")? == Some(true) {
            PinNet::NoConnect
        } else {
            PinNet::Net {
                name: one.needs_text("net")?,
                mark: net_mark(&one, "kind")?,
            }
        };
        pins.push((pin_name(&one, one.needs_text("reference")?)?, to));
    }
    let mut wires = Vec::new();
    for one in args.objects("wires")? {
        let end = |key: &str| {
            let end = one
                .object(key)?
                .ok_or_else(|| invalid("a wire has no from or to"))?;
            if let Some(reference) = end.text("reference")? {
                return Ok(WireEnd::Pin(pin_name(&end, reference)?));
            }
            match (length(&end, "x")?, length(&end, "y")?) {
                (Some(x), Some(y)) => Ok(WireEnd::At([nm(x), nm(y)])),
                _ => Err(invalid("the end of a wire is a pin or a point")),
            }
        };
        wires.push([end("from")?, end("to")?]);
    }
    let connections = Connections {
        pins,
        wires,
        sheet: args.text("sheet")?,
        style: net_style(args)?,
    };
    let schematic = to_edit(kicad, args)?;
    let report = ops::connect_pins(&schematic, &connections, &step_of(args)?)?;
    let mut out =
        json!({ "applied": report.applied, "already_connected": report.already_connected });
    if report.created.is_empty() {
        return Ok(out);
    }
    out["created"] = rows(&report.created);
    if !report.wires_over_pins.is_empty() {
        out["wires_over_pins"] = json!(report.wires_over_pins);
    }
    Ok(out)
}

fn pin_name<'a>(args: &Args<'a>, reference: &'a str) -> Result<PinName<'a>, ApiError> {
    let pin = args.needs_text("pin")?;
    Ok(PinName { reference, pin })
}

enum Group {
    Units(Vec<usize>),
    Separate,
}

/// Classify repeated numbered references before any changes. A second copy
/// of a unit or a different library symbol rules out a shared part.
fn part_groups(symbols: &[(usize, Message)]) -> BTreeMap<&str, Group> {
    let mut previous = BTreeMap::new();
    let mut repeated = BTreeMap::new();
    for (index, (_, symbol)) in symbols.iter().enumerate() {
        let name = reference(symbol);
        if let Some(other) = previous.insert(name, index)
            && split_reference(name).is_some()
        {
            repeated
                .entry(name)
                .or_insert_with(|| vec![other])
                .push(index);
        }
    }
    repeated
        .into_iter()
        .map(|(name, group)| {
            let mut library = None;
            let mut units = BTreeMap::new();
            let separate = group.iter().any(|&index| {
                let symbol = &symbols[index].1;
                let link = symbol
                    .message("lib_id")
                    .or_else(|| symbol.message("definition.id"));
                let unit = symbol.int("unit.unit").max(1);
                let id = item_id(symbol);
                *library.get_or_insert(link) != link
                    || units
                        .insert(unit, id)
                        .is_some_and(|old| id.is_empty() || old != id)
            });
            (
                name,
                if separate {
                    Group::Separate
                } else {
                    Group::Units(group)
                },
            )
        })
        .collect()
}

fn edit_symbols(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(to_edit(kicad, args)?)?;
    let id_of = |at: usize| item_id(&placed.symbols[at].1);
    let groups = part_groups(&placed.symbols);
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
            let names: Vec<_> = fields.0.keys().map(String::as_str).collect();
            check_fields(&names, "new_reference")?;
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
        let mut whole: BTreeSet<_> = found.into_iter().collect();
        if of_part {
            for name in parts {
                if let Some(Group::Units(units)) = groups.get(name) {
                    whole.extend(units);
                }
            }
            for &index in &whole {
                let name = reference(&placed.symbols[index].1);
                if matches!(groups.get(name), Some(Group::Separate))
                    && !names.contains(&id_of(index))
                {
                    return Err(invalid(format!(
                        "{name} names different parts. Give the symbol ids"
                    )));
                }
            }
        }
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
    check_renamed(&placed, &changed, &groups)?;
    if sent.is_empty() {
        return Err(invalid("there is nothing to change"));
    }
    // KiCad 11.0.0-rc1 finds a symbol only through its own sheet.
    let mut items: BTreeMap<usize, Vec<Message>> = BTreeMap::new();
    for (at, symbol) in changed.into_iter().filter(|(at, _)| sent.contains(at)) {
        items.entry(placed.symbols[at].0).or_default().push(symbol);
    }
    for symbols in items.values_mut() {
        placed.ready(symbols)?;
    }
    step(&placed.schematic, args, "Edit symbols", || {
        let mut done = Vec::new();
        for (sheet, symbols) in items {
            let sheet = placed.schematic.on(&placed.sheets[sheet]);
            done.extend(update(&sheet, args, symbols)?);
        }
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
    if change.get("mirror").is_some() {
        match axis(change)? {
            Some(axis) if symbol.flag(axis.field()) => {}
            Some(axis) => mirror(symbol, axis),
            None => {
                for axis in [Mirror::X, Mirror::Y] {
                    if symbol.flag(axis.field()) {
                        mirror(symbol, axis);
                    }
                }
            }
        }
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
        if !names.insert((files.key_of(above), name)) {
            return Err(invalid(format!("the sheet {name} is given twice")));
        }
        let file = &files.new_file(above, file)?;
        let [x, y] = place_of(&one, &format!("the sheet {name}"))?.map(nm);
        let pins = one.objects("pins")?;
        let mut rows = [0_i64; 2];
        let width = nm(length(&one, "width")?.unwrap_or(25.4).max(2.54));
        let mut made = Vec::new();
        for pin in &pins {
            let right = choice(pin, "side", &["left", "right"])? == Some("right");
            rows[usize::from(right)] += nm(2.54);
            let place = vector_nm([
                if right { x + width } else { x },
                y + rows[usize::from(right)],
            ]);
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
        let least = rows[0].max(rows[1]) + nm(2.54);
        let height = nm(length(&one, "height")?.unwrap_or(12.7)).max(least);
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

fn copy_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let source = args.needs_text("source")?;
    let new = new_sheet(args)?;
    let rename = args.object("rename_nets")?;
    let rename = rename.as_ref().map(texts_of).transpose()?;
    let options = CopyOptions {
        reference_offset: integer(args, "reference_offset", 0..=MAX_OFFSET)?,
        rename_nets: rename.into_iter().flatten().collect(),
    };
    let schematic = to_edit(kicad, args)?;
    let report = ops::copy_sheet(&schematic, source, &new, &options, &step_of(args)?)?;
    let mut out = json!({ "applied": report.applied, "items": report.items,
        "references": report.references });
    if let Some(sheet) = &report.sheet {
        out["sheet"] = row(sheet);
    }
    Ok(out)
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

    /// KT-TOOLS-4.5
    #[test]
    fn symbol_edits_expand_only_to_units_of_one_part() {
        let symbol = |id: &str, unit: i64, part: &str| {
            (
                0,
                Message::new("schematic.types.SchematicSymbolInstance")
                    .with("id.value", id)
                    .with("reference_field.text.text", "U1")
                    .with("lib_id.entry_name", part)
                    .with("unit.unit", unit),
            )
        };
        let grouped = |last| {
            let symbols = [symbol("a", 1, "Amp"), symbol("b", 2, "Amp"), last];
            matches!(part_groups(&symbols).get("U1"), Some(Group::Units(all)) if all == &[0, 1, 2])
        };
        assert!(grouped(symbol("c", 3, "Amp")));
        assert!(grouped(symbol("b", 2, "Amp")));
        assert!(!grouped(symbol("c", 1, "Amp")));
        assert!(!grouped(symbol("c", 3, "Other")));
    }
}
