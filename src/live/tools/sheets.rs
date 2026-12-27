//! Tools that change the hierarchy of the open schematic.

use serde_json::{Value as Json, json};

use super::super::ops::sheets::MAX_OFFSET;
use super::super::ops::{self, ChangedNet, NewSheet, ReuseOptions};
use super::super::{ApiError, nm};
use super::items::row;
use super::schematic::{integer, place_of, to_edit};
use super::{Args, Effect, Entry, Scope, Toolbox, step_of};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "move_to_sheet",
        description: "Move parts, and the wiring that only serves them, from a sheet to a new sheet with its own new file. Where a net goes on to parts that stay, the new sheet gets a hierarchical label and a sheet pin; nets with a power symbol or global label go on through one. References and places stay. Two undo steps. The reply lists every connection that is not as before; there should be none, and a warning says when there are.",
        effect: Effect::Edits,
        scope: Scope::Schematic,
        properties: r#"
            "references": {"type": "array", "items": {"type": "string"}, "description": "References, patterns with * and ?, or ids. All on one sheet, with all their units there."},
            "name": {"type": "string"}, "file": {"type": "string", "description": "A new .kicad_sch file, from the project's folder."},
            "x": {"type": "number"}, "y": {"type": "number"}"#,
        required: &["references", "name", "file", "x", "y"],
        run: move_to_sheet,
    },
    Entry {
        name: "reuse_sheet",
        description: "Add another sheet that uses the same file as an existing one, such as for the next channel: later edits of the drawing show in both. References are numbered on by reference_offset. KiCad has no command for this, so the tool changes the saved files and has KiCad read them again: the schematic has to be saved, and its undo history is lost. restore_library_backup with the backup in the reply brings the old files back. copy_sheet makes an independent copy.",
        effect: Effect::Writes,
        scope: Scope::Schematic,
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

fn move_to_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let references = args.texts("references")?;
    let new = new_sheet(args)?;
    let schematic = to_edit(kicad, args)?;
    let report = ops::move_to_sheet(&schematic, &references, &new, &step_of(args)?)?;
    let mut out = json!({
        "applied": report.applied,
        "plan": { "items": report.items, "sheet_pins": report.sheet_pins },
    });
    let Some(sheet) = &report.sheet else {
        return Ok(out);
    };
    out["sheet"] = row(sheet);
    if let Some(e) = report.not_compared {
        out["warning"] = json!(format!("the connections were not compared: {e}"));
        return Ok(out);
    }
    if !report.changed.is_empty() {
        out["warning"] = json!("connections changed: undo both steps, or correct them");
    }
    let changed = report.changed.iter().map(|net| match net {
        ChangedNet::Was(pins) => json!({ "was": pins }),
        ChangedNet::Is(pins) => json!({ "is": pins }),
    });
    out["changed_connections"] = changed.collect();
    Ok(out)
}

/// The new sheet of a tool that makes one.
pub(super) fn new_sheet<'a>(args: &Args<'a>) -> Result<NewSheet<'a>, ApiError> {
    Ok(NewSheet {
        name: args.needs_text("name")?,
        file: args.needs_text("file")?,
        at: place_of(args, "the new sheet")?.map(nm),
    })
}

fn reuse_sheet(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let options = ReuseOptions {
        name: args.needs_text("name")?,
        at: place_of(args, "the new sheet")?.map(nm),
        reference_offset: integer(args, "reference_offset", 0..=MAX_OFFSET)?,
        dry_run: args.flag("dry_run")? == Some(true),
    };
    let source = args.needs_text("source")?;
    let report = ops::reuse_sheet(&kicad.schematic()?, source, &options)?;
    let files = report.files.iter().map(|f| f.to_string_lossy());
    let mut out = json!({ "applied": report.applied, "references": report.references,
        "files": files.collect::<Vec<_>>() });
    if let Some(backup) = report.backup {
        out["sheet"] = json!(report.sheet);
        out["backup"] = json!(backup);
    }
    Ok(out)
}
