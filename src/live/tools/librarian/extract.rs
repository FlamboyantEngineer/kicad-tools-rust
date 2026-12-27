//! Taking symbols and footprints out of the open designs into libraries.

use std::path::Path;

use ecad_model::Diagnostic;
use serde_json::{Value as Json, json};

use crate::library::{
    ExtractOptions, Extracted, FootprintFolder, LibraryError, LibraryKind, Pick, extract_footprint,
    extract_symbol, put_extracted_symbol,
};
use crate::library_project::{ChangeSet, Disk, LibraryProjectError};

use super::super::super::{ApiError, Schematic};
use super::super::{Args, Effect, Entry, Scope, Toolbox, invalid, is_board};
use super::{Place, kind, options as edit_options};

pub(in super::super) const TOOLS: &[Entry] = &[Entry {
    name: "extract_library_items",
    description: "Take symbols out of the open schematic, or footprints out of the open board, into a library, also when the library they came from is lost or has changed. Takes them as they are in the open design, with unsaved changes. A footprint loses its place, side and nets; its reference becomes REF** and its value its name. The design keeps its links to the old library. Everything is backed up. Create a new library with manage_library first.",
    effect: Effect::Writes,
    scope: Scope::Libraries,
    properties: r#"
        "kind": {"enum": ["symbol", "footprint"]},
        "items": {"type": "array", "items": {"type": "object", "properties": {
            "reference": {"type": "string", "description": "The placed part, such as U3."},
            "id": {"type": "string", "description": "Instead of reference: the library id that the design has, such as Device:R."},
            "to": {"type": "string", "description": "The library, or the new id, such as Mine:QFN-16. The library has to be in the table."}
        }, "required": ["to"]}},
        "keep_fields": {"type": "boolean", "description": "Keep the value, part number and other fields of the placed part. Default false: the fields of the library symbol, and none on a footprint."},
        "replace": {"type": "boolean", "description": "Replace items of the same name in the library. Default false."},
        "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
        "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
    required: &["kind", "items"],
    run: extract,
}];

/// The text of an open design. A schematic has one for each file, the root sheet first.
fn open_texts(place: &Place, kind: LibraryKind) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::new();
    for (at, document) in place.documents.iter().enumerate() {
        match kind {
            LibraryKind::Footprint if is_board(document) => out.push(document.to_text()?),
            LibraryKind::Symbol if !is_board(document) => {
                let schematic = Schematic::new(document);
                let mut done = Vec::new();
                for open in place.open_sheets()?.iter().filter(|s| s.document == at) {
                    if !done.contains(&&open.file) {
                        done.push(&open.file);
                        out.push(schematic.on(&open.sheet).to_text()?);
                    }
                }
            }
            LibraryKind::Footprint | LibraryKind::Symbol => {}
        }
    }
    if out.is_empty() {
        let what = match kind {
            LibraryKind::Symbol => "schematic",
            LibraryKind::Footprint => "board",
        };
        return Err(ApiError::NotRunning(format!("no {what} is open")));
    }
    Ok(out)
}

/// The item from the first text that has it.
fn find(
    kind: LibraryKind,
    texts: &[String],
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted, ApiError> {
    let take = match kind {
        LibraryKind::Symbol => extract_symbol,
        LibraryKind::Footprint => extract_footprint,
    };
    for text in texts {
        match take(text, pick, options) {
            Err(LibraryError::Missing(_)) => {}
            done => return Ok(done?),
        }
    }
    let (Pick::Reference(name) | Pick::Id(name) | Pick::Name(name)) = pick;
    Err(invalid(format!("the open design has no {name}")))
}

/// Puts the item into the library at `path`. Returns what an older library cannot hold of it.
fn add(
    kind: LibraryKind,
    changes: &mut ChangeSet<'_>,
    path: &Path,
    item: &Extracted,
    replace: bool,
) -> Result<Vec<Diagnostic>, ApiError> {
    let mut left_out = Vec::new();
    let failed = |e: LibraryError| invalid(format!("{}: {e}", item.name));
    match kind {
        LibraryKind::Symbol => {
            if path.is_dir() {
                return Err(LibraryProjectError::FolderOfSymbols(path.to_owned()).into());
            }
            let into = changes.text(path)?;
            let into = into.ok_or_else(|| invalid(format!("{} is missing", path.display())))?;
            let new = put_extracted_symbol(Some(&into), item, replace).map_err(failed)?;
            changes.write(path, new.text);
            left_out = new.diagnostics;
        }
        LibraryKind::Footprint => {
            let there = path.read_dir().into_iter().flatten().flatten();
            let there = there.filter_map(|e| e.file_name().into_string().ok());
            let new = changes
                .paths()
                .filter(|p| p.parent() == Some(path) && changes.exists(p));
            let new = new.filter_map(|p| Some(p.file_name()?.to_str()?.to_owned()));
            let folder = FootprintFolder::new(there.chain(new).collect::<Vec<_>>());
            let change = folder.put_text(&item.text, replace).map_err(failed)?;
            for (file, text) in change.files {
                let file = path.join(file);
                // What is replaced must still be the same when it is written.
                changes.text(&file)?;
                match text {
                    Some(text) => changes.write(&file, text),
                    None => changes.delete(&file),
                }
            }
        }
    }
    Ok(left_out)
}

fn extract(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let kind = kind(args)?;
    let items = args.objects("items")?;
    if items.is_empty() {
        return Err(invalid("items is empty"));
    }
    let texts = open_texts(&place, kind)?;
    let project = place.documents.first().map(|d| d.project_name().to_owned());
    let replace = args.flag("replace")?.unwrap_or(false);
    let mut changes = ChangeSet::new(&Disk);
    let (mut rows, mut notes) = (Vec::new(), Vec::new());
    for item in &items {
        let pick = match (item.text("reference")?, item.text("id")?) {
            (Some(reference), None) => Pick::Reference(reference),
            (None, Some(id)) => Pick::Name(id),
            _ => return Err(invalid("an item needs either reference or id")),
        };
        let to = item.needs_text("to")?;
        let (library, name) = match to.split_once(':') {
            Some((library, name)) => (library, Some(name)),
            None => (to, None),
        };
        let options = ExtractOptions {
            name,
            keep_fields: args.flag("keep_fields")?.unwrap_or(false),
            project: project.as_deref().filter(|p| !p.is_empty()),
            root_sheet: texts.first().map(String::as_str),
            ..ExtractOptions::default()
        };
        let taken = find(kind, &texts, pick, &options)?;
        let id = format!("{library}:{}", taken.name);
        if rows.iter().any(|row: &Json| row["id"] == id.as_str()) {
            return Err(invalid(format!("two items would become {id}")));
        }
        let path = place.library(kind, library)?;
        for lost in add(kind, &mut changes, &path, &taken, replace)? {
            notes.push(format!(
                "{id}: the library is of an older format. {}",
                lost.message
            ));
        }
        let told = taken.diagnostics.iter();
        notes.extend(told.map(|d| format!("{id}: {}", d.message)));
        rows.push(json!({ "id": id, "reference": taken.reference }));
    }
    let out = json!({ "items": rows, "notes": notes });
    let edit = place.work.ready(changes, edit_options(args, false)?)?;
    place.finish(args, edit, "extract library items", out)
}
