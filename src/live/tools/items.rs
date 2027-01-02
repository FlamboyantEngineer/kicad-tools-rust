//! Tools for either editor: what is open, items of any kind, selection, checks, saving and exports.

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use super::super::export::Kind;
use super::super::ops::items::{depth, field_text, is_on, layer_codes, net_of, types, within};
use super::super::ops::symbols::{Placed, SYMBOL};
use super::super::proto::Message;
use super::super::{ApiError, Board, Document, DocumentKind, Schematic, geometry, item_id};
use super::board::wanted_nets;
use super::files::{inside, plain};
use super::{
    Args, Effect, Entry, Scope, Toolbox, at, bytes, created, edit_step, existing, expect_revision,
    fits, invalid, is_board, mm, on_own_sheets, page, revision, sheet, zones,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_session",
        description: "What is open in KiCad: each document with its project, unsaved changes and revision, and the sheets of the schematic. The revision changes with every edit; pass it to an edit to be sure nothing changed since you read.",
        effect: Effect::Reads,
        scope: Scope::Session,
        properties: "",
        required: &[],
        run: session,
    },
    Entry {
        name: "list_items",
        description: "List items of the open board or schematic, one short row each: id, kind, place, layer, net, text. Filters combine.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "kinds": {"type": "array", "items": {"type": "string"}, "description": "pcb: footprint pad track arc via zone text textbox shape dimension group table image barcode field marker point. schematic: symbol wire junction no_connect label global_label hierarchical_label directive_label sheet text textbox shape image table bus_entry group rule_area. All when left out."},
            "query": {"type": "string", "description": "Part of a reference, value, name or text, or a pattern with * and ?."},
            "nets": {"type": "array", "items": {"type": "string"}, "description": "Board only: names or patterns."},
            "layers": {"type": "array", "items": {"type": "string"}, "description": "Board only, such as F.Cu. A via is on every layer it goes through."},
            "sheet": {"type": "string", "description": "Schematic only: a sheet's name or path, / for the root."},
            "region": {"type": "array", "items": {"type": "number"}, "description": "[left, top, right, bottom] in mm: items placed in it, and zones, shapes, groups and dimensions whose box is partly in it. without_place counts those KiCad gives no box for."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &[],
        run: list,
    },
    Entry {
        name: "get_items",
        description: "Every property of items by id, in the JSON form that edit_items takes: lengths in nanometres. Embedded files and pictures are answered by their size (dataLeftOut); an update that repeats this keeps them.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "ids": {"type": "array", "items": {"type": "string"}}"#,
        required: &["ids"],
        run: get,
    },
    Entry {
        name: "get_item_schema",
        description: "The properties of a KiCad message such as board.types.Track, schematic.types.GlobalLabel or board.jobs.RunBoardJobExportGerbers, for edit_items, export_file and send_command. Without a name, the names that hold query.",
        effect: Effect::Reads,
        scope: Scope::Session,
        properties: r#"
            "name": {"type": "string"},
            "query": {"type": "string"},
            "depth": {"type": "integer", "description": "How many levels of nested messages to describe. Default 2."}"#,
        required: &[],
        run: schema,
    },
    Entry {
        name: "edit_items",
        description: "Create, change and delete items of any kind in one undo step. Use the narrower tools where they fit. create takes whole items with an @type; update takes an id and only the properties to change; both as get_items shows them.",
        effect: Effect::Edits,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "sheet": {"type": "string", "description": "Schematic: the sheet new items go to. Default the root."},
            "create": {"type": "array", "items": {"type": "object"}, "description": "Such as {\"@type\": \"board.types.Track\", \"start\": {\"xNm\": \"1000000\"}, ...}."},
            "update": {"type": "array", "items": {"type": "object"}, "description": "Such as {\"id\": \"...\", \"width\": {\"valueNm\": \"250000\"}}. A list replaces the whole list; null clears."},
            "delete": {"type": "array", "items": {"type": "string"}, "description": "Ids."}"#,
        required: &[],
        run: edit,
    },
    Entry {
        name: "get_selection",
        description: "The items the user has selected in KiCad's window, as short rows.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#""document": {"enum": ["pcb", "schematic"]}"#,
        required: &[],
        run: selection,
    },
    Entry {
        name: "select_items",
        description: "Select items in KiCad's window in place of what is selected, and bring them into view, to show them to the user. No ids clears the selection.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "ids": {"type": "array", "items": {"type": "string"}},
            "show": {"type": "boolean", "description": "Bring them into view. Default true."}"#,
        required: &["ids"],
        run: select,
    },
    Entry {
        name: "run_design_checks",
        description: "Run KiCad's DRC on the open board or ERC on the open schematic, unsaved changes included. counts has every code with its number; findings can be filtered.",
        effect: Effect::Reads,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "severity": {"enum": ["error", "warning"]},
            "codes": {"type": "array", "items": {"type": "string"}, "description": "Such as clearance or unconnected_items."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 50."}"#,
        required: &[],
        run: check,
    },
    Entry {
        name: "save_document",
        description: "Save the open board or schematic in KiCad.",
        effect: Effect::Writes,
        scope: Scope::Either,
        properties: r#""document": {"enum": ["pcb", "schematic"]}"#,
        required: &[],
        run: |kicad, args| {
            kicad.document(args)?.save()?;
            Ok(json!({ "saved": true }))
        },
    },
    Entry {
        name: "revert_document",
        description: "Load the open board or schematic again from disk. Unsaved changes and the undo history are lost.",
        effect: Effect::Writes,
        scope: Scope::Either,
        properties: r#""document": {"enum": ["pcb", "schematic"]}"#,
        required: &[],
        run: |kicad, args| {
            kicad.document(args)?.revert()?;
            Ok(json!({ "reverted": true }))
        },
    },
    Entry {
        name: "export_file",
        description: "Write an export of the open document, unsaved changes included.",
        effect: Effect::Writes,
        scope: Scope::Either,
        properties: r#"
            "kind": {"enum": ["gerbers", "drill", "position", "ipc2581", "odb", "ipcd356", "step", "glb", "stats", "pcb_pdf", "pcb_svg", "render", "schematic_pdf", "schematic_svg", "bom", "netlist", "spice"]},
            "output": {"type": "string", "description": "The file, or for gerbers and drill the folder, from the project's folder."},
            "layers": {"type": "array", "items": {"type": "string"}, "description": "For gerbers, pcb_pdf and pcb_svg. Default: gerbers all of the board's plot settings, the others F.Cu, F.SilkS and Edge.Cuts."},
            "options": {"type": "object", "description": "More properties of the export's message; get_item_schema with query jobs lists the messages."},
            "overwrite": {"type": "boolean", "description": "Default false: a file that exists, or a folder that is not empty, is an error."}"#,
        required: &["kind", "output"],
        run: export,
    },
    Entry {
        name: "send_command",
        description: "Send any command of KiCad's API, for what no other tool does. The open document is filled in. get_item_schema with query commands lists the commands. Changes made this way are not grouped into an undo step.",
        effect: Effect::Writes,
        scope: Scope::Either,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "command": {"type": "string", "description": "Such as common.commands.GetVersion."},
            "arguments": {"type": "object"}"#,
        required: &["command"],
        run: send,
    },
];

/// `BL_F_Cu` as `F.Cu`.
pub(super) fn layer_name(layer: &str) -> String {
    let name = layer.strip_prefix("BL_").unwrap_or(layer);
    name.replacen('_', ".", 1)
}

/// `F.Cu`, or a name the user gave a layer, as `BL_F_Cu`.
pub(super) fn layer(board: &Board, name: &str) -> Result<String, ApiError> {
    let canonical = format!("BL_{}", name.replacen('.', "_", 1));
    let known = json!({ "layer": canonical });
    // KiCad's names for no layer.
    let none = |l: &str| ["", "BL_UNKNOWN", "BL_UNDEFINED", "BL_UNSELECTED"].contains(&l);
    if !none(&canonical) && Message::from_json("board.types.Track", &known).is_ok() {
        return Ok(canonical);
    }
    let found = match board.layer_by_name(name) {
        Err(ApiError::Refused { status, .. }) if status == "AS_BAD_REQUEST" => String::new(),
        found => found?,
    };
    if none(&found) {
        return Err(ApiError::not_found("layer", name));
    }
    Ok(found)
}

/// [`layer`], for what has to be copper.
pub(super) fn copper_layer(board: &Board, name: &str) -> Result<String, ApiError> {
    let layer = layer(board, name)?;
    if depth(&layer).is_none() {
        return Err(invalid(format!("{name} is not a copper layer")));
    }
    Ok(layer)
}

pub(super) fn layers(board: &Board, names: &[&str]) -> Result<Vec<String>, ApiError> {
    names.iter().map(|n| layer(board, n)).collect()
}

/// What an item is called: its reference, name or text.
fn label(item: &Message) -> String {
    let reference = field_text(item, "reference_field");
    if !reference.is_empty() {
        return reference.to_owned();
    }
    for path in ["text.text", "textbox.text", "text", "name", "number"] {
        if item.has_field(path) && !item.text(path).is_empty() {
            return item.text(path).to_owned();
        }
    }
    let sheet = field_text(item, "name_field");
    if sheet.is_empty() && item.kind() == "Field" {
        return item.text("text.text.text").to_owned();
    }
    sheet.to_owned()
}

fn kind_of(item: &Message) -> String {
    let kind = item.kind();
    let kind = kind.strip_prefix("Board").unwrap_or(kind);
    let kind = kind.strip_prefix("Schematic").unwrap_or(kind);
    match kind {
        "FootprintInstance" => "footprint".into(),
        "SymbolInstance" => "symbol".into(),
        "Line" => "wire".into(),
        "GraphicShape" => "shape".into(),
        "LocalLabel" => "label".into(),
        "NoConnectMarker" => "no_connect".into(),
        "SheetSymbol" => "sheet".into(),
        kind => {
            let mut out = String::new();
            for c in kind.chars() {
                if c.is_uppercase() && !out.is_empty() {
                    out.push('_');
                }
                out.extend(c.to_lowercase());
            }
            out
        }
    }
}

/// An item in one short row.
pub(super) fn row(item: &Message) -> Json {
    let mut out = json!({ "id": item_id(item), "kind": kind_of(item) });
    let mut put = |key: &str, value: Json| out[key] = value;
    let name = label(item);
    if !name.is_empty() {
        put("name", json!(name));
    }
    for (key, field) in [("value", "value_field"), ("file", "filename_field")] {
        let text = field_text(item, field);
        if !text.is_empty() {
            put(key, json!(text));
        }
    }
    if let Some(place) = geometry::position(item) {
        put("at", at(place));
    }
    if item.has_field("end") && item.has("end") {
        put(
            "end",
            item.message("end")
                .map_or(Json::Null, |e| at(geometry::point(e))),
        );
    }
    let layers: Vec<_> = layer_codes(item).iter().map(|l| layer_name(l)).collect();
    match layers.as_slice() {
        [] => {}
        [one] => put("layer", json!(one)),
        _ => put("layers", json!(layers)),
    }
    let net = net_of(item);
    if !net.is_empty() {
        put("net", json!(net));
    }
    if item.has_field("width.value_nm") {
        put("width", mm(item.int("width.value_nm")));
    }
    if item.kind() == "Via" {
        let size = item.messages("pad_stack.copper_layers").next();
        put("diameter", mm(size.map_or(0, |s| s.int("size.x_nm"))));
        put("drill", mm(item.int("pad_stack.drill.diameter.x_nm")));
    }
    if item.has_field("orientation.value_degrees") {
        put("angle", json!(item.number("orientation.value_degrees")));
    }
    if item.has_field("transform") {
        let angle = item.enumeration("transform.orientation");
        let angle = angle.trim_start_matches("SSO_").parse().unwrap_or(0);
        put("angle", json!(angle));
        for axis in ["mirror_x", "mirror_y"] {
            if item.flag(&format!("transform.{axis}")) {
                put(axis, json!(true));
            }
        }
        if item.int("definition.unit_count") > 1 {
            put("unit", json!(item.int("unit.unit")));
        }
    }
    if item.has_field("locked") && item.enumeration("locked") == "LS_LOCKED" {
        put("locked", json!(true));
    }
    for dnp in ["attributes.do_not_populate", "dnp"] {
        if item.has_field(dnp) && item.flag(dnp) {
            put("dnp", json!(true));
        }
    }
    out
}

pub(super) fn rows(items: &[Message]) -> Json {
    items.iter().map(row).collect()
}

fn session(kicad: &Toolbox, _: &Args) -> Result<Json, ApiError> {
    let mut documents = Vec::new();
    for kind in ["DOCTYPE_PROJECT", "DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"] {
        for document in kicad.find(kind)? {
            let mut out = json!({
                "document": match kind {
                    "DOCTYPE_PCB" => "pcb",
                    "DOCTYPE_SCHEMATIC" => "schematic",
                    _ => "project",
                },
                "project": document.project_name(),
                "folder": document.folder(),
            });
            if kind == "DOCTYPE_PROJECT" {
                documents.push(out);
                continue;
            }
            if let Some(file) = document.path() {
                out["file"] = json!(file.file_name().map(|f| f.to_string_lossy()));
            }
            out["unsaved_changes"] = json!(document.is_modified()?);
            out["revision"] = json!(revision(&document)?);
            if kind == "DOCTYPE_SCHEMATIC" {
                let sheets = Schematic::new(&document).sheets()?;
                let sheets = sheets.iter().map(
                    |s| json!({ "sheet": s.names, "name": s.name, "file": s.file, "page": s.page }),
                );
                out["sheets"] = sheets.collect();
            }
            documents.push(out);
        }
    }
    let versions = kicad.each(super::super::Client::version)?;
    let versions: Vec<_> = versions.into_iter().map(|v| v.full).collect();
    Ok(json!({ "kicad": versions, "open": documents }))
}

fn list(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let document = kicad.document(args)?;
    let board = is_board(&document);
    let others: &[&str] = if board {
        &["sheet"]
    } else {
        &["nets", "layers"]
    };
    if let Some(wrong) = others.iter().find(|k| args.get(k).is_some()) {
        let (this, other) = if board {
            ("board", "schematic")
        } else {
            ("schematic", "board")
        };
        return Err(invalid(format!(
            "{wrong} is for a {other}, and this is a {this}"
        )));
    }
    let types = types(&args.filter("kinds")?, board)?;
    let nets = if board {
        wanted_nets(&Board::new(document.clone()), args)?
    } else {
        Vec::new()
    };
    let names = args.filter("layers")?;
    let layers = if board {
        layers(&Board::new(document.clone()), &names)?
    } else {
        Vec::new()
    };
    let items = match args.text("sheet")? {
        Some(name) => {
            let schematic = Schematic::new(&document);
            schematic.on(&sheet(&schematic, name)?).items(&types)?
        }
        None => document.items(&types)?,
    };
    let (query, region) = (args.text("query")?, args.region("region")?);
    let fitting = items.iter().filter(|item| {
        let texts = || {
            [
                label(item),
                field_text(item, "value_field").to_owned(),
                net_of(item).to_owned(),
            ]
        };
        query.is_none_or(|q| texts().iter().any(|t| fits(q, t)))
            && (nets.is_empty() || nets.iter().any(|n| same_net(n, net_of(item))))
            && (layers.is_empty() || is_on(item, &layers))
    });
    let Some(region) = region else {
        return page(args, "items", fitting.map(row).collect(), 100);
    };
    // Zones, shapes, groups and dimensions have no place of their own.
    let fitting: Vec<_> = fitting.collect();
    let placeless = fitting.iter().filter(|i| geometry::position(i).is_none());
    let placeless: Vec<_> = placeless.map(|i| item_id(i)).collect();
    let boxes = if placeless.is_empty() {
        Vec::new()
    } else {
        match document.bounds(&placeless, false) {
            Err(e) if e.is_unsupported() => Vec::new(),
            boxes => boxes?,
        }
    };
    let boxes: std::collections::BTreeMap<_, _> = boxes.into_iter().collect();
    let (mut rows, mut unknown) = (Vec::new(), 0);
    for item in fitting {
        if geometry::position(item).is_some() {
            if within(item, region) {
                rows.push(row(item));
            }
        } else if let Some(area) = boxes.get(item_id(item)) {
            if (0..2).all(|i| area[i] <= region[i + 2] && region[i] <= area[i + 2]) {
                let mut out = row(item);
                out["box"] = json!(area);
                rows.push(out);
            }
        } else {
            unknown += 1;
        }
    }
    let mut out = page(args, "items", rows, 100)?;
    if unknown > 0 {
        out["without_place"] = json!(unknown);
    }
    Ok(out)
}

/// Whether a net has this name or fits this pattern.
pub(super) fn same_net(wanted: &str, net: &str) -> bool {
    if wanted.contains(['*', '?']) {
        fits(wanted, net)
    } else {
        wanted == net
    }
}

fn get(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let ids = args.texts("ids")?;
    let document = kicad.document(args)?;
    let items = if ids.is_empty() {
        Vec::new()
    } else {
        document.items_by_id(&ids)?
    };
    let missing: Vec<_> = ids
        .iter()
        .filter(|i| !items.iter().any(|item| item_id(item) == **i))
        .collect();
    let mut out = json!({ "items": items.iter().map(|item| bytes::left_out(item.to_json())).collect::<Vec<_>>() });
    for (item, json) in items
        .iter()
        .zip(out["items"].as_array_mut().into_iter().flatten())
    {
        json["@type"] = json!(item.name());
    }
    if !missing.is_empty() {
        out["missing"] = json!(missing);
    }
    Ok(out)
}

fn schema(_: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    if let Some(name) = args.text("name")? {
        let depth = args.number("depth")?.unwrap_or(2.0).clamp(0.0, 6.0);
        let found = super::super::proto::describe(name, depth as usize);
        return found.ok_or_else(|| invalid(format!("there is no message {name}")));
    }
    let query = args.text("query")?.unwrap_or("");
    let names: Vec<_> = super::super::proto::names()
        .filter(|n| fits(query, n))
        .collect();
    Ok(json!({ "names": names }))
}

fn edit(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let document = kicad.document(args)?;
    expect_revision(&document, args)?;
    if is_board(&document) && args.get("sheet").is_some() {
        return Err(invalid("sheet is for a schematic, and this is a board"));
    }
    let mut create = Vec::new();
    for item in args.objects("create")? {
        let name = item.needs_text("@type")?;
        let name = name.rsplit('/').next().unwrap_or(name);
        let name = name.strip_prefix("kiapi.").unwrap_or(name);
        let mut members = item.0.clone();
        members.remove("@type");
        members.remove("id");
        let members = Json::Object(members);
        bytes::complete(&members)?;
        let item = Message::from_json(name, &members);
        create.push(item.map_err(|e| invalid(e.to_string()))?);
    }
    let mut update = Vec::new();
    for item in args.objects("update")? {
        let id = item
            .get("id")
            .and_then(|i| i.as_str().or(i["value"].as_str()));
        let id = id.ok_or_else(|| invalid("an item to update has no id"))?;
        let mut members = item.0.clone();
        members.remove("id");
        members.remove("@type");
        update.push((id, Json::Object(members)));
    }
    let delete = args.texts("delete")?;
    if create.is_empty() && update.is_empty() && delete.is_empty() {
        return Err(invalid("nothing to create, update or delete"));
    }
    if let Some((id, _)) = update.iter().find(|(id, _)| delete.contains(id)) {
        return Err(invalid(format!("{id} is to be updated and deleted")));
    }
    // Everything is looked at before anything is sent.
    existing(&document, &delete)?;
    bytes::restore(&document, &mut update)?;
    let mut updated = if update.is_empty() {
        Vec::new()
    } else {
        document.patched(&update)?
    };
    let target = target(&document, args)?;
    let notes = if is_board(&document) {
        zones::notes_on(&Board::new(document.clone()), &updated)?
    } else {
        Vec::new()
    };
    if updated.iter().any(|i| i.kind() == SYMBOL) {
        Placed::read(Schematic::new(&document))?.ready(&mut updated)?;
    }
    let updated = on_own_sheets(&document, updated)?;
    edit_step(&document, args, "Edit items", || {
        let mut out = json!({});
        if !notes.is_empty() {
            out["notes"] = json!(notes);
        }
        if !create.is_empty() {
            out["created"] = created(&target, args, &create)?;
        }
        if !delete.is_empty() {
            super::delete(&document, args, &delete)?;
            out["deleted"] = json!(delete.len());
        }
        // Last: see [`super::update`] on dropping one.
        let mut done = Vec::new();
        for (sheet, items) in updated {
            done.extend(super::update(&sheet, args, items)?);
        }
        if !done.is_empty() {
            out["updated"] = rows(&done);
        }
        Ok(out)
    })
}

/// The document, or the sheet of it that the argument `sheet` names; the root sheet without it.
pub(super) fn target(document: &Document, args: &Args) -> Result<Document, ApiError> {
    if is_board(document) {
        return Ok(document.clone());
    }
    let schematic = Schematic::new(document);
    let sheet = if let Some(name) = args.text("sheet")? {
        sheet(&schematic, name)?
    } else {
        let first = schematic.sheets()?.into_iter().next();
        first.ok_or_else(|| invalid("the schematic has no sheet"))?
    };
    Ok((*schematic.on(&sheet)).clone())
}

fn selection(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    Ok(json!({ "selected": rows(&kicad.document(args)?.selection(&[])?) }))
}

fn select(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let document = kicad.document(args)?;
    let ids = args.texts("ids")?;
    document.clear_selection()?;
    if ids.is_empty() {
        return Ok(json!({ "selected": [] }));
    }
    let selected = document.select(&ids)?;
    if args.flag("show")?.unwrap_or(true) {
        document.focus(&ids)?;
    }
    Ok(json!({ "selected": rows(&selected) }))
}

fn check(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    use ecad_model::Severity;
    let document = kicad.document(args)?;
    let (check, sheets) = if is_board(&document) {
        (Board::new(document).check()?, Vec::new())
    } else {
        let schematic = Schematic::new(&document);
        (schematic.check()?, schematic.sheets()?)
    };
    let name = |s: Severity| match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    };
    let mut counts = serde_json::Map::new();
    for f in &check.findings {
        let count = counts.entry(f.diagnostic.code.clone()).or_insert(json!(0));
        *count = json!(count.as_u64().unwrap_or(0) + 1);
    }
    let (severity, codes) = (args.text("severity")?, args.filter("codes")?);
    let findings: Vec<_> = check
        .findings
        .iter()
        .filter(|f| severity.is_none_or(|s| s == name(f.diagnostic.severity)))
        .filter(|f| codes.is_empty() || codes.contains(&f.diagnostic.code.as_str()))
        .map(|f| {
            let about = &f.diagnostic;
            let mut out = json!({
                "code": about.code,
                "severity": name(about.severity),
                "message": about.message,
                "at": about.at.map(|p| at([p.x, p.y.saturating_neg()])),
                "items": about.items,
            });
            if !f.sheet.is_empty() {
                let sheet = sheets.iter().find(|s| s.path == f.sheet);
                out["sheet"] = json!(sheet.map_or(&f.sheet, |s| &s.names));
            }
            out
        })
        .collect();
    let mut out = page(args, "findings", findings, 50)?;
    out["errors"] = json!(check.errors());
    out["excluded"] = json!(check.excluded);
    out["counts"] = Json::Object(counts);
    Ok(out)
}

/// A path the user gave, from the project's folder and inside it.
pub(super) fn project_path(document: &Document, given: &str) -> Result<PathBuf, ApiError> {
    use std::path::Component;
    let given = Path::new(given);
    let plain = given
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !plain || given.as_os_str().is_empty() {
        return Err(invalid(format!(
            "{} is not a path inside the project's folder",
            given.display()
        )));
    }
    Ok(document.folder().join(given))
}

/// Where an export may go: into the project's folder, or by a whole path into one the host allows.
fn output_path(kicad: &Toolbox, document: &Document, given: &str) -> Result<PathBuf, ApiError> {
    let path = Path::new(given);
    if path.is_absolute() && kicad.outputs.iter().any(|folder| inside(folder, path)) {
        return Ok(plain(path));
    }
    project_path(document, given)
}

fn export(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let kind = args.needs_text("kind")?;
    let kind =
        Kind::from_name(kind).ok_or_else(|| invalid(format!("there is no export {kind}")))?;
    let folder = kind.is_folder();
    let document: Document = if kind.document() == DocumentKind::Board {
        (*kicad.board()?).clone()
    } else {
        (*kicad.schematic()?).clone()
    };
    let output = output_path(kicad, &document, args.needs_text("output")?)?;
    let taken = if output.is_dir() {
        !folder || output.read_dir().is_ok_and(|mut d| d.next().is_some())
    } else {
        output.exists()
    };
    if taken && !args.flag("overwrite")?.unwrap_or(false) {
        return Err(ApiError::Exists(output));
    }
    let parent = if folder {
        Some(output.as_path())
    } else {
        output.parent()
    };
    if let Some(parent) = parent {
        let made = std::fs::create_dir_all(parent);
        made.map_err(|e| ApiError::io(parent, &e))?;
    }
    let bad = |e: super::super::proto::ProtoError| invalid(e.to_string());
    let mut job = kind.job();
    if job.has_field("plot_settings.layers") {
        let board = Board::new(document.clone());
        let layers = layers(&board, &args.filter("layers")?)?;
        if !layers.is_empty() {
            job = job.with_all("plot_settings.layers", layers);
        }
    }
    if let Some(options) = args.object("options")? {
        job.merge_json(&Json::Object(options.0.clone()))
            .map_err(bad)?;
    }
    let done = document.export_current(job, &output)?;
    let mut out = json!({ "files": done.files });
    if !done.warning.is_empty() {
        out["warning"] = json!(done.warning);
    }
    Ok(out)
}

/// Commands of KiCad's API that do no more than the tools that read or edit the open document: they ask, show, select
/// or change what is in that document. [`is_plain_command`] refuses every other one, so a command that is new in the
/// schema counts as more until it is listed here.
const PLAIN: &[&str] = &[
    "board.commands.AddEmbeddedFiles",
    "board.commands.CheckPadstackPresenceOnLayers",
    "board.commands.FlipItems",
    "board.commands.InjectDrcError",
    "board.commands.InteractiveMoveItems",
    "board.commands.PlaceFootprintFromLibrary",
    "board.commands.RefillZones",
    "board.commands.SetActiveLayer",
    "board.commands.SetBoardDesignRules",
    "board.commands.SetBoardEditorAppearanceSettings",
    "board.commands.SetBoardEnabledLayers",
    "board.commands.SetBoardOrigin",
    "board.commands.SetBoardPlotSettings",
    "board.commands.SetCustomDesignRules",
    "board.commands.SetEmbeddedFiles",
    "board.commands.SetVisibleLayers",
    "board.commands.UpdateBoardStackup",
    "board.tasks.StartDrcTask",
    "board.tasks.StartRefillZonesTask",
    "common.commands.AddToSelection",
    "common.commands.AddVariant",
    "common.commands.BeginCommit",
    "common.commands.ClearSelection",
    "common.commands.CopyVariant",
    "common.commands.CreateItems",
    "common.commands.CrossProbeAnnounce",
    "common.commands.DeleteItems",
    "common.commands.DeleteVariant",
    "common.commands.EndCommit",
    "common.commands.ExpandTextVariables",
    "common.commands.FocusOnItem",
    "common.commands.FocusOnItems",
    "common.commands.HighlightNets",
    "common.commands.HitTest",
    "common.commands.LoadAllLibraries",
    "common.commands.ParseAndCreateItemsFromString",
    "common.commands.Ping",
    "common.commands.RefreshEditor",
    "common.commands.RemoveFromSelection",
    "common.commands.RenameVariant",
    "common.commands.SaveDocumentToString",
    "common.commands.SaveSelectionToString",
    "common.commands.SearchLibraries",
    "common.commands.SetCurrentVariant",
    "common.commands.SetNetClassAssignments",
    "common.commands.SetNetClasses",
    "common.commands.SetPageSettings",
    "common.commands.SetTextVariables",
    "common.commands.SetTitleBlockInfo",
    "common.commands.SetVariantDescription",
    "common.commands.SyncSelection",
    "common.commands.UpdateItems",
    "schematic.commands.PlaceSymbolFromLibrary",
    "schematic.tasks.StartErcTask",
];

/// The full name of the message that `send_command` sends for `name`.
fn command_name(name: &str) -> &str {
    let name = name.strip_prefix("kiapi.").unwrap_or(name);
    // `SaveDocument` is enough for `common.commands.SaveDocument`.
    let short = |n: &&str| n.rsplit('.').next() == Some(name);
    super::super::proto::names().find(short).unwrap_or(name)
}

/// Whether the command that the tool `send_command` sends for `name` only asks, shows, selects or changes what is in the
/// open document. `false` for one that saves, closes, loads or exports a document, runs an action of the editor or
/// changes libraries, and for every name that is not known to be plain. A host that guards the tools for such work asks
/// this before it lets `send_command` through.
///
/// # Examples
///
/// ```
/// use kicad_tools::live::tools::is_plain_command;
///
/// assert!(is_plain_command("GetNets"));
/// assert!(is_plain_command("kiapi.common.commands.UpdateItems"));
/// assert!(!is_plain_command("RevertDocument"));
/// assert!(!is_plain_command("common.commands.DeleteLibraryTableEntry"));
/// ```
pub fn is_plain_command(name: &str) -> bool {
    let name = command_name(name);
    let last = name.rsplit('.').next().unwrap_or(name);
    PLAIN.contains(&name)
        || (last.starts_with("Get") && super::super::proto::names().any(|known| known == name))
}

/// The command of `send_command`, and whether it is for one document.
fn command(args: &Args) -> Result<(Message, bool), ApiError> {
    let name = command_name(args.needs_text("command")?);
    let arguments = args.object("arguments")?;
    let arguments = arguments.map_or_else(|| json!({}), |a| Json::Object(a.0.clone()));
    let command = Message::from_json(name, &arguments).map_err(|e| invalid(e.to_string()))?;
    let has = |field: &str| command.has_field(field);
    let of_a_document = ["document", "board", "schematic", "header"]
        .iter()
        .any(|f| has(f));
    Ok((command, of_a_document))
}

/// Whether the command of `send_command` changes a document, by its name.
pub(super) fn is_change(args: &Args) -> Result<bool, ApiError> {
    let (command, of_a_document) = command(args)?;
    Ok(of_a_document && !command.is_question())
}

fn send(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let (command, of_a_document) = command(args)?;
    let reply = if of_a_document {
        kicad.document(args)?.call(command)?
    } else {
        // To the first that still runs. A closed one was sent nothing.
        let mut reply = Err(ApiError::NotRunning("nothing is open".into()));
        for client in &kicad.clients {
            reply = client.call(&command);
            if !matches!(reply, Err(ApiError::NotRunning(_))) {
                break;
            }
        }
        reply?
    };
    Ok(bytes::left_out(reply.to_json()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::super::fake::{Answer, kicad, version};
    use super::*;

    /// KT-TOOLS-1.14
    #[test]
    fn only_listed_commands_are_plain() {
        let names: Vec<_> = super::super::super::proto::names().collect();
        for name in PLAIN {
            assert!(names.contains(name), "{name} is not in the schema");
        }
        for name in [
            "DeleteLibraryTableEntry",
            "common.commands.UpdateLibraryTableEntry",
            "kiapi.common.commands.AddLibraryTableEntry",
            "ReloadLibrary",
            "SaveDocument",
            "SaveCopyOfDocument",
            "RevertDocument",
            "OpenDocument",
            "CreateDocument",
            "CloseDocument",
            "CloseAllDocuments",
            "RunAction",
            "ImportNetlist",
            "RunBoardJobExport3D",
            "schematic.jobs.RunSchematicJobExportPdf",
            "GetRidOfTheBoard",
            "",
        ] {
            assert!(!is_plain_command(name), "{name}");
        }
        for name in names.iter().filter(|n| n.contains(".jobs.")) {
            assert!(!is_plain_command(name), "{name}");
        }
        for name in ["GetNets", "kiapi.common.commands.UpdateItems", "HitTest"] {
            assert!(is_plain_command(name), "{name}");
        }
    }

    fn open_board(request: &Message) -> Message {
        let board = Message::new("common.types.DocumentSpecifier").with("type", "DOCTYPE_PCB");
        let open = request.enumeration("type") == "DOCTYPE_PCB";
        Message::new("common.commands.GetOpenDocumentsResponse")
            .with_all("documents", open.then_some(board))
    }

    /// KT-TOOLS-1.4
    #[test]
    fn a_finding_is_where_kicads_editor_shows_it() {
        let (client, _seen, _file) = kicad(|c| {
            let reply = match c.kind() {
                "GetVersion" => return version(11),
                "GetOpenDocuments" => open_board(c),
                "StartDrcTask" => {
                    Message::new("common.tasks.StartTaskResponse").with("token.value", "t")
                }
                "GetTaskStatus" => {
                    Message::new("common.tasks.TaskStatusResponse").with("state", "TS_COMPLETED")
                }
                _ => {
                    let found = json!({"violations": [{"errorType": "DRCET_CLEARANCE", "severity": "RS_ERROR",
                        "description": "Too near", "position": {"xNm": "10000000", "yNm": "20500000"},
                        "items": [{"value": "a"}, {"value": "b"}]}]});
                    Message::from_json("board.tasks.DrcTaskResult", &found).unwrap()
                }
            };
            Answer::Reply("AS_OK", reply)
        });
        let kicad = Toolbox::new(vec![client.unwrap()]);
        let found = kicad.call("run_design_checks", &json!({})).unwrap();
        assert_eq!(
            found["findings"],
            json!([{"code": "clearance", "severity": "error", "message": "Too near",
                "at": [10.0, 20.5], "items": ["a", "b"]}])
        );
        assert_eq!(found["counts"], json!({"clearance": 1}));
    }

    /// KT-TOOLS-1.13
    #[test]
    fn an_edit_that_repeats_an_answer_keeps_the_embedded_model() {
        let model = "QUJD".repeat(50_000);
        let held = json!({"id": {"value": "a"}, "embeddedFiles": {"files": [
            {"name": "body.step", "data": model}]}});
        let stored = Message::from_json("board.types.FootprintInstance", &held).unwrap();
        let (client, seen, _file) = kicad(move |c| {
            let reply = match c.kind() {
                "GetVersion" => return version(11),
                "GetOpenDocuments" => open_board(c),
                "GetItemsById" => Message::new("common.commands.GetItemsResponse")
                    .with("status", "IRS_OK")
                    .with_all("items", vec![stored.clone()]),
                "BeginCommit" => {
                    Message::new("common.commands.BeginCommitResponse").with("id.value", "step")
                }
                _ => Message::new("google.protobuf.Empty"),
            };
            Answer::Reply("AS_OK", reply)
        });
        let kicad = Toolbox::new(vec![client.unwrap()]);
        let answer = kicad.call("get_items", &json!({"ids": ["a"]})).unwrap();
        assert!(answer.to_string().len() < 1_000, "{answer}");
        let item = &answer["items"][0];
        let file = &item["embeddedFiles"]["files"][0];
        assert_eq!(file["dataLeftOut"], 150_000);
        let update = json!({"update": [{"id": "a", "embeddedFiles": item["embeddedFiles"]}]});
        // What KiCad answers to the update does not matter here.
        let _ = kicad.call("edit_items", &update);
        let sent = seen.try_iter().find(|c| c.kind() == "UpdateItems");
        let sent = sent.expect("an update").to_json().to_string();
        assert!(sent.contains(&model));
    }
}
