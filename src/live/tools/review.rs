//! Tools that compare the open document with itself: what changed, and what is drawn on what.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value as Json, json};

use super::super::ops::items::types;
use super::super::ops::{self, LayoutOptions};
use super::super::proto::Message;
use super::super::{ApiError, Document, Schematic, item_id, nm};
use super::items::row;
use super::{Args, Effect, Entry, Scope, Toolbox, at, digest, invalid, is_board, page};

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

fn layout(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let options = LayoutOptions {
        sheet: args.text("sheet")?,
        grid: args
            .number("grid")?
            .map_or(LayoutOptions::default().grid, nm),
    };
    let found = ops::layout_problems(&kicad.schematic()?, &options)?;
    let rows = found.iter().map(|problem| {
        let items = problem.items.iter().map(|i| {
            let about = row(i);
            json!({ "id": item_id(i), "kind": about["kind"], "name": about["name"] })
        });
        json!({ "problem": problem.kind.to_string(), "code": problem.kind.code(),
            "sheet": problem.sheet, "at": at(problem.at), "items": items.collect::<Vec<_>>() })
    });
    page(args, "problems", rows.collect(), 100)
}
