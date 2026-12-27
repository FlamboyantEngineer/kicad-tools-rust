//! Tools that compare the open document with itself: what changed, and what is drawn on what.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value as Json, json};

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Document, Schematic, item_id, nm, to_mm};
use super::items::{row, types};
use super::schematic::body;
use super::{Args, Effect, Entry, Scope, Toolbox, at, digest, invalid, is_board, page, sheet};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_design_changes",
        description: "The items added, removed or changed since an earlier call, whoever changed them. The first call, without since, only remembers the design and gives the revision to ask about later. The last eight are remembered.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#"
            "since": {"type": "string", "description": "A revision this tool gave."},
            "document": {"enum": ["pcb", "schematic"]},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: changes,
    },
    Entry {
        name: "check_schematic_layout",
        description: "Look over the drawing of the schematic: symbols on each other, labels on symbols or on each other, wires through symbols, and what is off the grid. Loose ends are in run_design_checks. Sizes of texts are estimates.",
        effect: Effect::Reads,
        scope: Scope::Schematic,
        properties: r#"
            "sheet": {"type": "string", "description": "A sheet's name or path. Default all."},
            "grid": {"type": "number", "description": "In mm. Default 1.27."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: layout,
    },
];

/// The items of a design by sheet and id: their content, and the row about each.
pub(super) type Items = BTreeMap<String, (String, Json)>;

/// A design [`changes`] was asked about.
#[derive(Debug)]
pub(super) struct Snapshot {
    revision: String,
    /// Which document it is of: see [`name_of`].
    document: String,
    items: Items,
}

pub(super) type Snapshots = Mutex<Vec<Snapshot>>;

/// A text that is another for another document.
fn name_of(document: &Document) -> String {
    let path = document.path().unwrap_or_default();
    let kind = document.spec().enumeration("type");
    format!("{kind} {} {}", document.folder().display(), path.display())
}

const REMEMBERED: usize = 8;

/// The items of the document, zones without their fills.
pub(super) fn read_items(document: &Document) -> Result<Items, ApiError> {
    let mut items = BTreeMap::new();
    let mut add = |found: Vec<Message>, sheet: Option<&str>| {
        for mut item in found {
            let mut about = row(&item);
            if let Some(sheet) = sheet {
                about["sheet"] = json!(sheet);
            }
            without_fills(&mut item);
            let key = format!("{}{}", sheet.unwrap_or_default(), item_id(&item));
            items.insert(key, (item.to_json().to_string(), about));
        }
    };
    if is_board(document) {
        add(document.items(&types(&[], true)?)?, None);
    } else {
        let schematic = Schematic::new(document);
        for sheet in schematic.sheets()? {
            let found = schematic.on(&sheet).items(&types(&[], false)?)?;
            add(found, Some(&sheet.names));
        }
    }
    Ok(items)
}

/// Clears the fills of a zone, or of the zones in a footprint.
fn without_fills(item: &mut Message) {
    match item.kind() {
        "Zone" => {
            item.clear("filled_polygons").clear("filled");
        }
        "FootprintInstance" => {
            for part in item.messages_mut("definition.items") {
                if let Some(mut zone) = part.unpack().filter(|p| p.kind() == "Zone") {
                    without_fills(&mut zone);
                    *part = zone.pack();
                }
            }
        }
        _ => {}
    }
}

pub(super) fn revision_of(items: &Items) -> String {
    let mut all = String::new();
    for (key, (text, _)) in items {
        all.extend([key.as_str(), text.as_str()]);
    }
    digest(all.as_bytes())
}

fn changes(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let document = kicad.document(args)?;
    let items = read_items(&document)?;
    let (now, name) = (revision_of(&items), name_of(&document));
    let mut known = kicad
        .snapshots
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut out = Vec::new();
    if let Some(since) = args.text("since")? {
        let mut of_revision = known.iter().filter(|s| s.revision == since).peekable();
        if of_revision.peek().is_none() {
            return Err(invalid(format!(
                "the revision {since} is not remembered: call without since, and read the design again"
            )));
        }
        let old = of_revision.find(|s| s.document == name);
        let old = old.ok_or_else(|| {
            invalid(format!(
                "the revision {since} is of another document: call without since"
            ))
        })?;
        let old = &old.items;
        let mut note = |about: &Json, how: &str| {
            let mut about = about.clone();
            about["change"] = json!(how);
            out.push(about);
        };
        for (key, (text, about)) in &items {
            match old.get(key) {
                None => note(about, "added"),
                Some((before, _)) if before != text => note(about, "changed"),
                Some(_) => {}
            }
        }
        for (_, (_, about)) in old.iter().filter(|(key, _)| !items.contains_key(*key)) {
            note(about, "removed");
        }
    }
    known.retain(|s| s.revision != now || s.document != name);
    if known.len() >= REMEMBERED {
        known.remove(0);
    }
    known.push(Snapshot {
        revision: now.clone(),
        document: name,
        items,
    });
    drop(known);
    let mut out = page(args, "changes", out, 100)?;
    out["revision"] = json!(now);
    Ok(out)
}

/// The box of a symbol's drawing, a sheet, or about that of a label's text, in millimetres.
pub(super) fn extent(item: &Message) -> Option<[f64; 4]> {
    let at = |f: &str| item.message(f).map(point).unwrap_or_default();
    let [x, y] = at("position");
    let area = match item.kind() {
        "SchematicSymbolInstance" => body(item)?,
        "SheetSymbol" => {
            let [w, h] = at("size");
            [x, y, x + w, y + h]
        }
        _ => {
            let [_, size] = at("text.attributes.size");
            let count = item.text("text.text").chars().count();
            let long = i64::try_from(count).unwrap_or(0) * size * 9 / 10;
            // The text stands on the line, a little above it.
            match item.enumeration("spin_style").as_str() {
                "SLSS_UP" => [x - size, y - long, x, y],
                "SLSS_LEFT" => [x - long, y - size, x, y],
                "SLSS_BOTTOM" => [x - size, y, x, y + long],
                _ => [x, y - size, x + long, y],
            }
        }
    };
    Some(area.map(to_mm))
}

/// Whether two boxes share more than an edge.
fn overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    let by = |i: usize| a[i + 2].min(b[i + 2]) - a[i].max(b[i]);
    by(0) > 0.05 && by(1) > 0.05
}

/// Whether a level or upright line goes through the inside of a box and does not only end there.
fn crosses([x1, y1]: [f64; 2], [x2, y2]: [f64; 2], [l, t, r, b]: [f64; 4]) -> bool {
    let within = |v: f64, a: f64, b: f64| v > a + 0.05 && v < b - 0.05;
    if (y1 - y2).abs() < 1e-6 {
        within(y1, t, b) && x1.min(x2) <= l && x1.max(x2) >= r
    } else {
        (x1 - x2).abs() < 1e-6 && within(x1, l, r) && y1.min(y2) <= t && y1.max(y2) >= b
    }
}

fn layout(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let schematic = kicad.schematic()?;
    let sheets = match args.text("sheet")? {
        Some(name) => vec![sheet(&schematic, name)?],
        None => schematic.sheets()?,
    };
    let grid = args.number("grid")?.unwrap_or(1.27);
    if grid <= 0.0 {
        return Err(invalid("grid is a length in mm above 0"));
    }
    let grid = nm(grid);
    let mut found = Vec::new();
    for page in &sheets {
        let on = schematic.on(page);
        let kinds = ["symbol", "wire", "label", "sheet"];
        let items = on.items(&types(&kinds, false)?)?;
        let mut note = |problem: &str, which: &[&Message], place: [i64; 2]| {
            let which = which.iter().map(|i| {
                let about = row(i);
                json!({ "id": item_id(i), "kind": about["kind"], "name": about["name"] })
            });
            let which: Vec<_> = which.collect();
            let sheet = &page.names;
            found.push(
                json!({ "problem": problem, "sheet": sheet, "at": at(place), "items": which }),
            );
        };
        let end = |i: &Message, f: &str| i.message(f).map(point).unwrap_or_default();
        let (wires, others): (Vec<_>, Vec<_>) =
            items.iter().partition(|i| i.kind() == "SchematicLine");
        let off = |p: &[i64; 2]| p.iter().any(|v| v % grid != 0);
        for wire in &wires {
            if let Some(end) = ["start", "end"]
                .map(|f| end(wire, f))
                .iter()
                .find(|p| off(p))
            {
                note("off the grid", &[wire], *end);
            }
        }
        let boxes: Vec<_> = others.iter().map(|i| extent(i)).collect();
        for (n, (a, area)) in others.iter().zip(&boxes).enumerate() {
            let place = end(a, "position");
            if off(&place) {
                note("off the grid", &[a], place);
            }
            let Some(area) = area else { continue };
            for wire in wires
                .iter()
                .filter(|_| a.kind() == "SchematicSymbolInstance")
            {
                let ends = ["start", "end"].map(|f| end(wire, f).map(to_mm));
                if crosses(ends[0], ends[1], *area) {
                    note("a wire goes through a symbol", &[wire, a], place);
                }
            }
            for (b, other) in others.iter().zip(&boxes).skip(n + 1) {
                if other.is_none_or(|other| !overlap(*area, other)) {
                    continue;
                }
                let label = |i: &Message| i.kind().ends_with("Label");
                let what = match (label(a), label(b)) {
                    (true, true) => "labels lie on each other",
                    (false, false) => "symbols or sheets lie on each other",
                    _ => "a label lies on a symbol or sheet",
                };
                note(what, &[a, b], end(b, "position"));
            }
        }
    }
    page(args, "problems", found, 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-TOOLS-4.8
    #[test]
    fn boxes_and_wires() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert!(overlap(a, [9.0, 9.0, 12.0, 12.0]) && !overlap(a, [10.0, 0.0, 12.0, 5.0]));
        assert!(crosses([-1.0, 5.0], [11.0, 5.0], a) && !crosses([-1.0, 5.0], [0.0, 5.0], a));
        assert!(!crosses([-1.0, 10.0], [11.0, 10.0], a));
    }
}
