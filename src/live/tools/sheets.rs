//! Tools that change the hierarchy of the open schematic.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::ops::Range;
use std::path::PathBuf;

use serde_json::{Value as Json, json};

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Schematic, item_id, vector};
use super::items::{field_text, row};
use super::schematic::{
    Connector, Pin, Placed, label, new_file, pins_of, reference, shape_of, sheet_symbol,
    split_reference, touches,
};
use super::{Args, Effect, Entry, Toolbox, invalid, step};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "move_to_sheet",
        description: "Move parts, and the wiring that only serves them, from a sheet to a new sheet with its own new file. Where a net goes on to parts that stay, the new sheet gets a hierarchical label and a sheet pin; nets with a power symbol or global label go on through one. References and places stay. Two undo steps. The reply lists every connection that is not as before; there should be none.",
        effect: Effect::Edits,
        properties: r#"
            "references": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids. All on one sheet, with all their units there."},
            "name": {"type": "string"}, "file": {"type": "string", "description": "A new .kicad_sch file, from the project's folder."},
            "x": {"type": "number"}, "y": {"type": "number"}"#,
        required: &["references", "name", "file", "x", "y"],
        run: move_to_sheet,
    },
    Entry {
        name: "reuse_sheet",
        description: "Add another sheet that uses the same file as an existing one, such as for the next channel: later edits of the drawing show in both. References are numbered on by reference_offset. KiCad has no command for this, so the tool changes the saved files and has KiCad read them again: the schematic has to be saved, and its undo history is lost. copy_sheet makes an independent copy.",
        effect: Effect::Writes,
        properties: r#"
            "source": {"type": "string", "description": "A sheet's name or path."},
            "name": {"type": "string"},
            "x": {"type": "number"}, "y": {"type": "number"},
            "reference_offset": {"type": "integer", "description": "Default the next hundred that is free."},
            "dry_run": {"type": "boolean", "description": "Report the new references and change nothing. Default false."}"#,
        required: &["source", "name", "x", "y"],
        run: reuse_sheet,
    },
];

/// Which places of a sheet are connected.
struct Contacts {
    places: BTreeMap<[i64; 2], usize>,
    parent: Vec<usize>,
}

impl Contacts {
    fn new(points: BTreeSet<[i64; 2]>, wires: &[([i64; 2], [i64; 2])]) -> Self {
        let places: BTreeMap<_, _> = points
            .into_iter()
            .enumerate()
            .map(|(n, p)| (p, n))
            .collect();
        let mut out = Self {
            parent: (0..places.len()).collect(),
            places,
        };
        for wire in wires {
            let on = out.places.iter().filter(|(p, _)| touches(*wire, **p));
            let on: Vec<_> = on.map(|(_, n)| *n).collect();
            for pair in on.windows(2) {
                let (a, b) = (out.root(pair[0]), out.root(pair[1]));
                out.parent[a] = b;
            }
        }
        out
    }

    fn root(&self, mut n: usize) -> usize {
        while self.parent[n] != n {
            n = self.parent[n];
        }
        n
    }

    fn group(&self, place: [i64; 2]) -> Option<usize> {
        self.places.get(&place).map(|n| self.root(*n))
    }
}

/// What touches: the pins of parts, and what draws the net.
#[derive(Default)]
struct Group {
    moving: Vec<(String, Pin)>,
    /// Something that stays is connected: a part, a sheet or a bus.
    stays: bool,
    /// Net names with the kind of label: `local`, `global`, `hierarchical` or `power`.
    names: Vec<(String, &'static str)>,
}

fn label_kind(item: &Message) -> Option<&'static str> {
    match item.kind() {
        "LocalLabel" => Some("local"),
        "GlobalLabel" => Some("global"),
        "HierarchicalLabel" => Some("hierarchical"),
        _ => None,
    }
}

/// Which pins are connected with each other, power symbols left out. What a net is called does not
/// count.
fn partition(kicad: &Toolbox) -> Result<BTreeSet<BTreeSet<String>>, ApiError> {
    let placed = Placed::read(kicad)?;
    let mut names = BTreeMap::new();
    for (sheet, symbol) in &placed.symbols {
        if reference(symbol).starts_with('#') {
            continue;
        }
        for pin in pins_of(symbol) {
            let name = format!("{}.{}", reference(symbol), pin.number);
            names.insert((placed.sheets[*sheet].path.clone(), pin.id), name);
        }
    }
    let nets = placed.schematic.nets(&["KOT_SCH_PIN"])?;
    let pins = nets.into_iter().map(|net| {
        let all = net.items.into_iter();
        let all = all.flat_map(|(sheet, ids)| ids.into_iter().map(move |id| (sheet.clone(), id)));
        all.filter_map(|key| names.get(&key).cloned()).collect()
    });
    Ok(pins.filter(|p: &BTreeSet<_>| !p.is_empty()).collect())
}

fn move_to_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(kicad)?;
    let schematic = &placed.schematic;
    let (name, file) = (args.needs_text("name")?, args.needs_text("file")?);
    new_file(schematic, &placed.sheets, file)?;
    let (Some(x), Some(y)) = (args.number("x")?, args.number("y")?) else {
        return Err(invalid("x and y are missing"));
    };
    let chosen: BTreeSet<_> = placed
        .named(&args.texts("references")?)?
        .into_iter()
        .collect();
    let Some(source) = chosen.first().map(|i| placed.symbols[*i].0) else {
        return Err(invalid("references names no symbol"));
    };
    if chosen.iter().any(|i| placed.symbols[*i].0 != source) {
        return Err(invalid("the symbols are on more than one sheet"));
    }
    let from = &placed.sheets[source];
    if placed.sheets.iter().filter(|s| s.file == from.file).count() > 1 {
        return Err(invalid(format!("{} is used by several sheets", from.file)));
    }
    let on = schematic.on(from);
    let types: Vec<_> = super::items::types(&[], false)?;
    let drawing: Vec<_> = on
        .items(&types)?
        .into_iter()
        .filter(|i| i.kind() != "SchematicSymbolInstance")
        .collect();
    let here: Vec<_> = placed
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, (s, _))| *s == source)
        .collect();

    // What touches what.
    let end = |i: &Message, f: &str| i.message(f).map(point).unwrap_or_default();
    let is_wire = |i: &Message| i.kind() == "SchematicLine" && i.enumeration("type") == "SLT_WIRE";
    let is_bus = |i: &Message| i.kind() == "SchematicLine" && i.enumeration("type") == "SLT_BUS";
    let mut points = BTreeSet::new();
    let mut wires = Vec::new();
    let places = |i: &Message| -> Vec<[i64; 2]> {
        match i.kind() {
            "SchematicLine" if is_wire(i) || is_bus(i) => vec![end(i, "start"), end(i, "end")],
            "Junction" | "NoConnectMarker" => vec![end(i, "position")],
            "SheetSymbol" => i.messages("pins").map(|p| end(p, "position")).collect(),
            "BusEntry" => {
                let ([x, y], [w, h]) = (end(i, "position"), end(i, "size"));
                vec![[x, y], [x + w, y + h]]
            }
            _ if label_kind(i).is_some() => vec![end(i, "position")],
            _ => Vec::new(),
        }
    };
    for item in &drawing {
        points.extend(places(item));
        if is_wire(item) || is_bus(item) {
            wires.push((end(item, "start"), end(item, "end")));
        }
    }
    for (_, (_, symbol)) in &here {
        points.extend(pins_of(symbol).iter().map(|p| p.at));
    }
    let contacts = Contacts::new(points, &wires);
    let mut groups: BTreeMap<usize, Group> = BTreeMap::new();
    let mut powers = Vec::new();
    for (index, (_, symbol)) in &here {
        let power = reference(symbol).starts_with('#') && !chosen.contains(index);
        let is_net = symbol.enumeration("definition.type") == "SST_GLOBAL_POWER";
        for pin in pins_of(symbol) {
            let Some(root) = contacts.group(pin.at) else {
                continue;
            };
            let group = groups.entry(root).or_default();
            if power {
                if is_net {
                    group
                        .names
                        .push((field_text(symbol, "value_field").to_owned(), "power"));
                }
                powers.push((*index, root));
            } else if chosen.contains(index) {
                group.moving.push((reference(symbol).to_owned(), pin));
            } else {
                group.stays = true;
            }
        }
    }
    for item in &drawing {
        for place in places(item) {
            let Some(root) = contacts.group(place) else {
                continue;
            };
            let group = groups.entry(root).or_default();
            if let Some(kind) = label_kind(item) {
                group.names.push((item.text("text.text").to_owned(), kind));
            }
            group.stays |= is_bus(item) || matches!(item.kind(), "SheetSymbol" | "BusEntry");
        }
    }
    let moves = |root: usize| {
        groups
            .get(&root)
            .is_some_and(|g| !g.moving.is_empty() && !g.stays)
    };

    // The names that connect the new sheet with its parent, and how the parent calls them.
    let mut crossing: BTreeMap<String, &str> = BTreeMap::new();
    let staying: BTreeSet<_> = groups
        .iter()
        .filter(|(root, _)| !moves(**root))
        .flat_map(|(_, g)| {
            g.names
                .iter()
                .filter(|(_, k)| *k == "local")
                .map(|(n, _)| n.clone())
        })
        .collect();
    let mut inside: Vec<Message> = Vec::new();
    let mut outside: Vec<Message> = Vec::new();
    let mut gone: Vec<String> = Vec::new();
    let mut connector = Connector::new(&placed, args)?;
    for index in &chosen {
        inside.push(placed.symbols[*index].1.clone());
        gone.push(item_id(&placed.symbols[*index].1).to_owned());
    }
    for (index, root) in powers {
        let symbol = &placed.symbols[index].1;
        if moves(root) && !gone.contains(&item_id(symbol).to_owned()) {
            inside.push(symbol.clone());
            gone.push(item_id(symbol).to_owned());
        }
    }
    for item in &drawing {
        let whole = places(item)
            .first()
            .and_then(|p| contacts.group(*p))
            .is_some_and(moves);
        if !whole {
            continue;
        }
        gone.push(item_id(item).to_owned());
        let text = if label_kind(item).is_some() {
            item.text("text.text").to_owned()
        } else {
            String::new()
        };
        match label_kind(item) {
            Some("hierarchical") => {
                crossing.insert(text.clone(), "hierarchical");
                inside.push(item.clone());
            }
            Some("local") if staying.contains(&text) => {
                crossing.entry(text.clone()).or_insert("local");
                let spin = ["SLSS_RIGHT", "SLSS_UP", "SLSS_LEFT", "SLSS_BOTTOM"];
                let away = spin
                    .iter()
                    .position(|s| *s == item.enumeration("spin_style"));
                inside.push(label(
                    "hierarchical",
                    &text,
                    end(item, "position"),
                    away.unwrap_or(0),
                    "SLSH_BIDI",
                ));
            }
            _ => inside.push(item.clone()),
        }
    }
    for group in groups.values().filter(|g| g.stays && !g.moving.is_empty()) {
        let by = |kind: &str| {
            group
                .names
                .iter()
                .find(|(_, k)| *k == kind)
                .map(|(n, _)| n.as_str())
        };
        let mut done = BTreeSet::new();
        let everywhere = by("power")
            .map(|n| (n, "power"))
            .or(by("global").map(|n| (n, "global")));
        let (first, pin) = &group.moving[0];
        let net = by("local").or(by("hierarchical"));
        let own = format!(
            "{first}_{}",
            if pin.name.is_empty() || pin.name == "~" {
                &pin.number
            } else {
                &pin.name
            }
        );
        let own: String = own
            .chars()
            .filter(|c| c.is_alphanumeric() || "_+-".contains(*c))
            .collect();
        for (_, pin) in &group.moving {
            if !done.insert(pin.at) {
                continue;
            }
            if let Some((net, kind)) = everywhere {
                inside.extend(connector.connect(pin, net, Some(kind))?);
            } else {
                let name = net.unwrap_or(&own);
                inside.push(label(
                    "hierarchical",
                    name,
                    pin.at,
                    pin.away,
                    shape_of(&pin.kind),
                ));
            }
        }
        if everywhere.is_none() {
            let kind = if by("local").is_none() && by("hierarchical").is_some() {
                "hierarchical"
            } else {
                "local"
            };
            crossing.insert(net.unwrap_or(&own).to_owned(), kind);
            if net.is_none() {
                // The wire still ends where the pin was.
                outside.push(label(
                    "local",
                    &own,
                    pin.at,
                    (pin.away + 2) % 4,
                    "SLSH_BIDI",
                ));
            }
        }
    }

    let height = (crossing.len() as f64 * 2.54 + 2.54).max(12.7);
    let mut pins = Vec::new();
    for (n, (net, kind)) in crossing.iter().enumerate() {
        let place = vector(x, y + 2.54 * (n as f64 + 1.0));
        outside.push(label(kind, net, point(&place), 2, "SLSH_BIDI"));
        pins.push(
            Message::new("schematic.types.SheetPin")
                .with("position", place.clone())
                .with("text.position", place)
                .with("text.text", net.as_str())
                .with("text.attributes.size", vector(1.27, 1.27))
                .with("text.attributes.visible", true)
                .with("shape", "SLSH_BIDI")
                .with("side", "SHS_LEFT")
                .with("spin_style", "SLSS_RIGHT"),
        );
    }
    let symbol = sheet_symbol(name, file, [x, y], [25.4, height]).with_all("pins", pins);
    for item in &mut inside {
        item.clear("id");
        if item.kind() == "SchematicSymbolInstance" {
            item.clear("path");
        }
    }
    let plan = json!({
        "items": inside.len(),
        "sheet_pins": crossing.keys().collect::<Vec<_>>(),
    });
    if args.flag("dry_run")? == Some(true) {
        return Ok(json!({ "applied": false, "plan": plan }));
    }
    let before = partition(kicad)?;
    let first = step(schematic, args, "Move to sheet", || {
        let made = on.create(&[symbol])?;
        Ok(json!({ "sheet": row(&made[0]), "id": item_id(&made[0]) }))
    })?;
    let id = first["id"].as_str().unwrap_or_default().to_owned();
    let path = format!("{}/{id}", from.path);
    let filled = schematic.sheets().and_then(|sheets| {
        let sheet = sheets.into_iter().find(|s| s.path == path);
        let sheet = sheet.ok_or_else(|| invalid("KiCad does not list the new sheet"))?;
        let gone: Vec<_> = gone.iter().map(String::as_str).collect();
        schematic.commit("Move to sheet: contents", |_| {
            on.delete(&gone)?;
            if !outside.is_empty() {
                on.create(&outside)?;
            }
            schematic.on(&sheet).create(&inside)
        })
    });
    if let Err(e) = filled {
        let _ = on.commit("Remove the empty sheet", |s| s.delete(&[&id]));
        return Err(e);
    }
    let after = partition(kicad)?;
    let changed: Vec<_> = json_nets(before.difference(&after), "was")
        .chain(json_nets(after.difference(&before), "is"))
        .collect();
    Ok(
        json!({ "applied": true, "sheet": first["sheet"], "plan": plan, "changed_connections": changed }),
    )
}

fn json_nets<'a>(
    nets: impl Iterator<Item = &'a BTreeSet<String>>,
    key: &'static str,
) -> impl Iterator<Item = Json> {
    nets.map(move |n| json!({ key: n }))
}

/// The range of the list that starts at `start` in KiCad's file format.
fn list(text: &str, start: usize) -> Range<usize> {
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for (i, b) in text.as_bytes()[start..].iter().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return start..start + i + 1;
                }
            }
            _ => {}
        }
    }
    start..text.len()
}

/// The text of the quoted value after `head` in `inside`.
fn value(inside: &str, head: &str) -> Option<Range<usize>> {
    let start = inside.find(head)? + head.len();
    let end = inside[start..].find('"')?;
    Some(start..start + end)
}

fn uuid() -> String {
    let bits = || RandomState::new().build_hasher().finish();
    let (a, b) = (bits(), bits());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xffff,
        a & 0xfff,
        (b >> 48) & 0x3fff | 0x8000,
        b & 0xffff_ffff_ffff
    )
}

/// Match the line endings of the file saved by KiCad.
fn newline(text: &str) -> &'static str {
    if text
        .split_once('\n')
        .is_some_and(|(first, _)| first.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    }
}

/// Gives every symbol and sheet below `old` a second place below `new`.
fn second_place(
    text: &str,
    old: &str,
    new: &str,
    mut renamed: impl FnMut(&str) -> String,
    page: &mut u32,
) -> String {
    let mut out = String::with_capacity(text.len() * 5 / 4);
    let mut done = 0;
    let head = format!("(path \"{old}");
    let eol = newline(text);
    while let Some(found) = text[done..].find(&head) {
        let range = list(text, done + found);
        let entry = &text[range.clone()];
        out.push_str(&text[done..range.end]);
        done = range.end;
        // Not a path that only starts alike.
        if !entry[head.len()..].starts_with(['"', '/']) {
            continue;
        }
        let mut copy = entry.replacen(old, new, 1);
        if let Some(range) = value(&copy, "(reference \"") {
            let reference = renamed(&copy[range.clone()]);
            copy.replace_range(range, &reference);
        } else if let Some(range) = value(&copy, "(page \"") {
            *page += 1;
            copy.replace_range(range, &page.to_string());
        }
        let line = text[..range.start].rfind('\n').map_or(0, |n| n + 1);
        out.push_str(eol);
        out.push_str(&text[line..range.start]);
        out.push_str(&copy);
    }
    out.push_str(&text[done..]);
    out
}

/// A copy of the sheet's list with a name, a place, a page and identifiers of its own.
fn second_sheet(sheet: &str, id: &str, name: &str, shift: [f64; 2], page: u32) -> Option<String> {
    let mut out = sheet.to_owned();
    let mut from = 0;
    while let Some(found) = out[from..].find("(at ") {
        let start = from + found + 4;
        let end = start + out[start..].find(')')?;
        let mut parts: Vec<String> = out[start..end].split(' ').map(str::to_owned).collect();
        for (part, by) in parts.iter_mut().zip(shift) {
            let moved = (part.parse::<f64>().ok()? + by) * 1e6;
            *part = (moved.round() / 1e6).to_string();
        }
        out.replace_range(start..end, &parts.join(" "));
        from = start;
    }
    let mut from = 0;
    let mut first = true;
    while let Some(range) = value(&out[from..], "(uuid \"") {
        let range = from + range.start..from + range.end;
        let new = if first { id.to_owned() } else { uuid() };
        first = false;
        from = range.start + new.len();
        out.replace_range(range, &new);
    }
    let range = value(&out, "(property \"Sheetname\" \"")?;
    let name = crate::write::quote(name);
    out.replace_range(range, name.trim_matches('"'));
    let range = value(&out, "(page \"")?;
    out.replace_range(range, &page.to_string());
    Some(out)
}

fn sheet_range(text: &str, own: &str) -> Option<Range<usize>> {
    let header = format!("\n\t(sheet{}", newline(text));
    let uuid = format!("(uuid \"{own}\")");
    text.match_indices(&header)
        .map(|(start, _)| list(text, start + 2))
        .find(|range| text[range.clone()].contains(&uuid))
}

fn reuse_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let placed = Placed::read(kicad)?;
    let schematic = &placed.schematic;
    let source = &placed.sheets[placed.sheet(Some(args.needs_text("source")?))?];
    let name = args.needs_text("name")?;
    if source.depth == 0 {
        return Err(invalid("a root sheet cannot be used again"));
    }
    if name.contains(['"', '/', '\\']) || name.trim().is_empty() {
        return Err(invalid("the name is empty or has a quote or slash"));
    }
    let (Some(x), Some(y)) = (args.number("x")?, args.number("y")?) else {
        return Err(invalid("x and y are missing"));
    };
    let (parent, own) = source.path.rsplit_once('/').unwrap_or_default();
    let parent = placed.sheets.iter().find(|s| s.path == parent);
    let parent = parent.ok_or_else(|| invalid("the sheet has no parent"))?;
    if placed
        .sheets
        .iter()
        .filter(|s| s.file == parent.file)
        .count()
        > 1
    {
        return Err(invalid(format!(
            "{} is itself used by several sheets",
            parent.file
        )));
    }
    let within = |s: &str| {
        s == source.path
            || s.strip_prefix(&*source.path)
                .is_some_and(|r| r.starts_with('/'))
    };
    let below: Vec<_> = placed
        .symbols
        .iter()
        .filter(|(s, _)| within(&placed.sheets[*s].path))
        .map(|(_, s)| reference(s))
        .collect();
    let taken: BTreeSet<_> = placed.symbols.iter().map(|(_, s)| reference(s)).collect();
    let offset = super::schematic::offset(args.number("reference_offset")?, &below, &taken)?;
    let mut highest = placed.highest();
    let mut references = serde_json::Map::new();
    let mut renamed = |old: &str| match split_reference(old) {
        Some((prefix, _)) if prefix.starts_with('#') => {
            let next = highest.entry(prefix.to_owned()).or_insert(0);
            *next += 1;
            format!("{prefix}{next:02}")
        }
        Some((prefix, number)) => {
            let new = format!("{prefix}{}", number.saturating_add(offset));
            references.insert(old.to_owned(), json!(new));
            new
        }
        None => old.to_owned(),
    };
    let same: Vec<_> = placed
        .sheets
        .iter()
        .filter(|s| {
            s.path.starts_with(&*parent.path) && s.names == format!("{}{name}/", parent.names)
        })
        .collect();
    if !same.is_empty() {
        return Err(invalid(format!("there is a sheet {name} already")));
    }
    let dry_run = args.flag("dry_run")? == Some(true);
    if schematic.is_modified()? != Some(false) && !dry_run {
        return Err(invalid(
            "save the schematic first: this works on the saved files",
        ));
    }

    let folder = schematic.folder();
    let files: BTreeSet<PathBuf> = placed
        .sheets
        .iter()
        .filter(|s| within(&s.path))
        .map(|s| folder.join(&s.file))
        .collect();
    let main = folder.join(&parent.file);
    if files.contains(&main) {
        return Err(invalid("the sheet holds its own parent"));
    }
    let id = uuid();
    let new = format!("{}/{id}", parent.path);
    let mut page = placed
        .sheets
        .iter()
        .filter_map(|s| s.page.parse().ok())
        .max()
        .unwrap_or(placed.sheets.len() as u32)
        + 1;
    let own_page = page;
    let read = |path: &PathBuf| {
        let text = std::fs::read_to_string(path);
        text.map_err(|e| invalid(format!("{}: {e}", path.display())))
    };
    let mut writes = Vec::new();
    let text = read(&main)?;
    let range = sheet_range(&text, own).ok_or_else(|| {
        invalid(format!(
            "{} does not hold the sheet as KiCad writes it",
            main.display()
        ))
    })?;
    let sheet = &text[range.clone()];
    let now = sheet.split_once("(at ").and_then(|(_, at)| {
        let mut at = at.split([' ', ')']).map(str::parse::<f64>);
        Some([at.next()?.ok()?, at.next()?.ok()?])
    });
    let now = now.ok_or_else(|| invalid("the sheet has no place in the file"))?;
    let copy = second_sheet(sheet, &id, name, [x - now[0], y - now[1]], own_page);
    let copy = copy.ok_or_else(|| invalid("the sheet in the file is not as KiCad writes it"))?;
    writes.push((
        main,
        format!(
            "{}{}\t{copy}{}",
            &text[..range.end],
            newline(&text),
            &text[range.end..]
        ),
        text.clone(),
    ));
    for file in files {
        let text = read(&file)?;
        let changed = second_place(&text, &source.path, &new, &mut renamed, &mut page);
        writes.push((file, changed, text));
    }
    let names: Vec<_> = writes
        .iter()
        .map(|(p, ..)| p.to_string_lossy().into_owned())
        .collect();
    if dry_run {
        return Ok(json!({ "applied": false, "references": references, "files": names }));
    }
    let restore = |count: usize| {
        for (path, _, old) in &writes[..count] {
            let _ = std::fs::write(path, old);
        }
    };
    for (n, (path, changed, _)) in writes.iter().enumerate() {
        if let Err(e) = std::fs::write(path, changed) {
            restore(n + 1);
            return Err(invalid(format!("{}: {e}", path.display())));
        }
    }
    let read_again = schematic.revert().and_then(|()| {
        let there = Schematic::new(schematic)
            .sheets()?
            .into_iter()
            .any(|s| s.path == new);
        there
            .then_some(())
            .ok_or_else(|| invalid("KiCad does not list the new sheet"))
    });
    if let Err(e) = read_again {
        restore(writes.len());
        let _ = schematic.revert();
        return Err(e);
    }
    Ok(
        json!({ "applied": true, "sheet": format!("{}{name}/", parent.names), "references": references, "files": names }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_unix_sheet_line_endings() {
        for newline in ["\n", "\r\n"] {
            let sheet = format!("(sheet{newline}\t\t(uuid \"a\"){newline}\t)");
            let text = format!("(kicad_sch{newline}\t{sheet}{newline})");
            assert_eq!(&text[sheet_range(&text, "a").unwrap()], sheet);
            let placed = format!("\t(path \"/a\" (page \"1\")){newline}");
            let copy = second_place(&placed, "/a", "/b", str::to_owned, &mut 1);
            assert_eq!(
                copy,
                format!("{placed}\t(path \"/b\" (page \"2\")){newline}")
            );
        }
    }

    /// KT-TOOLS-4.9
    #[test]
    fn a_second_place_for_every_symbol() {
        let text = "(symbol\n\t(path \"/a/b\"\n\t\t(reference \"R1\"))\n\t(path \"/a/bc\"\n\t\t(reference \"R2\")))";
        let out = second_place(text, "/a/b", "/a/n", |r| format!("{r}00"), &mut 3);
        assert!(out.contains("(path \"/a/n\"\n\t\t(reference \"R100\"))"));
        assert_eq!(out.matches("(path").count(), 3);
        let nested = "(path \"/a/b/c\" (page \"3\"))";
        let out = second_place(nested, "/a/b", "/a/n", str::to_owned, &mut 3);
        assert!(out.ends_with("(path \"/a/n/c\" (page \"4\"))"));
    }

    #[test]
    fn lists_end_at_their_own_parenthesis() {
        let text = r#"x (a "\")" (b)) c"#;
        assert_eq!(&text[list(text, 2)], r#"(a "\")" (b))"#);
        let (a, b) = (uuid(), uuid());
        assert!(a != b && a.len() == 36 && &a[14..15] == "4");
    }

    /// KT-TOOLS-4.8
    #[test]
    fn contact_goes_along_wires() {
        let points = BTreeSet::from([[0, 0], [5, 0], [10, 0], [20, 0]]);
        let contacts = Contacts::new(points, &[([0, 0], [10, 0])]);
        assert_eq!(contacts.group([0, 0]), contacts.group([5, 0]));
        assert_ne!(contacts.group([0, 0]), contacts.group([20, 0]));
        assert_eq!(contacts.group([1, 1]), None);
    }
}
