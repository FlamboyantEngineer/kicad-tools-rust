//! Tools for either editor: what is open, items of any kind, selection, checks, saving and exports.

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use super::super::proto::Message;
use super::super::{ApiError, Board, Document, Schematic, geometry, item_id};
use super::board::wanted_nets;
use super::pictures::Copy;
use super::{
    Args, Effect, Entry, Toolbox, at, created, edit_step, existing, fits, invalid, is_board, mm,
    page, revision, sheet, zones,
};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_session",
        description: "What is open in KiCad: each document with its project, unsaved changes and revision, and the sheets of the schematic. The revision changes with every edit; pass it to an edit to be sure nothing changed since you read.",
        effect: Effect::Reads,
        properties: "",
        required: &[],
        run: session,
    },
    Entry {
        name: "list_items",
        description: "List items of the open board or schematic, one short row each: id, kind, place, layer, net, text. Filters combine.",
        effect: Effect::Reads,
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
        description: "Every property of items by id, in the JSON form that edit_items takes: lengths in nanometres.",
        effect: Effect::Reads,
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
        properties: r#""document": {"enum": ["pcb", "schematic"]}"#,
        required: &[],
        run: selection,
    },
    Entry {
        name: "select_items",
        description: "Select items in KiCad's window in place of what is selected, and bring them into view, to show them to the user. No ids clears the selection.",
        effect: Effect::Reads,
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
        properties: r#"
            "document": {"enum": ["pcb", "schematic"]},
            "command": {"type": "string", "description": "Such as common.commands.GetVersion."},
            "arguments": {"type": "object"}"#,
        required: &["command"],
        run: send,
    },
];

/// The kinds of items by the names tools use: board, then schematic.
const KINDS: [(&str, &str); 38] = [
    ("footprint", "KOT_PCB_FOOTPRINT"),
    ("pad", "KOT_PCB_PAD"),
    ("track", "KOT_PCB_TRACE"),
    ("arc", "KOT_PCB_ARC"),
    ("via", "KOT_PCB_VIA"),
    ("zone", "KOT_PCB_ZONE"),
    ("text", "KOT_PCB_TEXT"),
    ("textbox", "KOT_PCB_TEXTBOX"),
    ("shape", "KOT_PCB_SHAPE"),
    ("dimension", "KOT_PCB_DIMENSION"),
    ("group", "KOT_PCB_GROUP"),
    ("table", "KOT_PCB_TABLE"),
    ("image", "KOT_PCB_REFERENCE_IMAGE"),
    ("barcode", "KOT_PCB_BARCODE"),
    ("field", "KOT_PCB_FIELD"),
    ("marker", "KOT_PCB_MARKER"),
    ("point", "KOT_PCB_POINT"),
    ("symbol", "KOT_SCH_SYMBOL"),
    ("wire", "KOT_SCH_LINE"),
    ("junction", "KOT_SCH_JUNCTION"),
    ("no_connect", "KOT_SCH_NO_CONNECT"),
    ("label", "KOT_SCH_LABEL"),
    ("global_label", "KOT_SCH_GLOBAL_LABEL"),
    ("hierarchical_label", "KOT_SCH_HIER_LABEL"),
    ("directive_label", "KOT_SCH_DIRECTIVE_LABEL"),
    ("sheet", "KOT_SCH_SHEET"),
    ("text", "KOT_SCH_TEXT"),
    ("textbox", "KOT_SCH_TEXTBOX"),
    ("shape", "KOT_SCH_SHAPE"),
    ("image", "KOT_SCH_BITMAP"),
    ("table", "KOT_SCH_TABLE"),
    ("bus_entry", "KOT_SCH_BUS_WIRE_ENTRY"),
    ("bus_entry", "KOT_SCH_BUS_BUS_ENTRY"),
    ("group", "KOT_SCH_GROUP"),
    ("rule_area", "KOT_SCH_RULE_AREA"),
    ("marker", "KOT_SCH_MARKER"),
    ("sheet_pin", "KOT_SCH_SHEET_PIN"),
    ("table_cell", "KOT_SCH_TABLECELL"),
];

/// Kinds that only come inside another item or are not part of the design.
const NOT_LISTED: [&str; 6] = ["pad", "field", "marker", "point", "sheet_pin", "table_cell"];

/// KiCad's names of the item types `kinds` asks for.
pub(super) fn types(kinds: &[&str], board: bool) -> Result<Vec<&'static str>, ApiError> {
    let prefix = if board { "KOT_PCB" } else { "KOT_SCH" };
    let here = || KINDS.iter().filter(|(_, t)| t.starts_with(prefix));
    if kinds.is_empty() {
        let usual = here().filter(|(k, _)| !NOT_LISTED.contains(k));
        return Ok(usual.map(|(_, t)| *t).collect());
    }
    if let Some(wrong) = kinds.iter().find(|k| !here().any(|(kind, _)| kind == *k)) {
        let all: Vec<_> = here().map(|(k, _)| *k).collect();
        return Err(invalid(format!(
            "there is no kind {wrong}; the kinds are {}",
            all.join(" ")
        )));
    }
    let wanted = here().filter(|(k, _)| kinds.contains(k));
    Ok(wanted.map(|(_, t)| *t).collect())
}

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
        return Err(invalid(format!("there is no layer {name}")));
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

/// Where a copper layer lies between the front, 0, and the back; `None` for another layer.
pub(super) fn depth(layer: &str) -> Option<u32> {
    match layer {
        "BL_F_Cu" => Some(0),
        "BL_B_Cu" => Some(u32::MAX),
        _ => layer
            .strip_prefix("BL_In")?
            .strip_suffix("_Cu")?
            .parse()
            .ok(),
    }
}

/// Whether an item is on one of these layers. A via is on every copper layer it goes through.
pub(super) fn is_on(item: &Message, layers: &[String]) -> bool {
    let own = layer_codes(item);
    if item.kind() == "Via" {
        let ends = own.iter().filter_map(|l| depth(l));
        let (first, last) = (ends.clone().min(), ends.max());
        let through = first.unwrap_or(0)..=last.unwrap_or(u32::MAX);
        let mut wanted = layers.iter().filter_map(|l| depth(l));
        return wanted.any(|d| through.contains(&d));
    }
    own.iter().any(|l| layers.contains(l))
}

pub(super) fn layers(board: &Board, names: &[&str]) -> Result<Vec<String>, ApiError> {
    names.iter().map(|n| layer(board, n)).collect()
}

/// The text of a field of a symbol, a sheet or a footprint.
pub(super) fn field_text<'a>(item: &'a Message, field: &str) -> &'a str {
    if !item.has_field(field) {
        return "";
    }
    let inner = if item.name().starts_with("board.") {
        "text.text.text"
    } else {
        "text.text"
    };
    item.message(field).map_or("", |f| f.text(inner))
}

/// The layers an item names, such as `BL_F_Cu`: for a via the first and the last.
fn layer_codes(item: &Message) -> Vec<String> {
    if item.kind().starts_with("Schematic") {
        return Vec::new();
    }
    let fields = ["layer", "layers", "pad_stack.layers"];
    let field = fields.into_iter().find(|f| item.has_field(f));
    field.map_or_else(Vec::new, |f| item.enums(f))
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

/// The net of a copper item.
pub(super) fn net_of(item: &Message) -> &str {
    let field = ["net.name", "copper_settings.net.name"]
        .into_iter()
        .find(|f| item.has_field(f));
    field.map_or("", |f| item.text(f))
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

/// Whether an item is placed in a region of millimetres: a track or an arc with its ends and its middle.
pub(super) fn within(item: &Message, [left, top, right, bottom]: [f64; 4]) -> bool {
    let inside = |p: [i64; 2]| {
        let [x, y] = p.map(super::super::to_mm);
        (left..=right).contains(&x) && (top..=bottom).contains(&y)
    };
    let others = ["mid", "end"].into_iter().filter(|f| item.has_field(f));
    let mut others = others.filter_map(|f| item.message(f)).map(geometry::point);
    geometry::position(item).is_some_and(inside) && others.all(inside)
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
    let mut out = json!({ "items": items.iter().map(Message::to_json).collect::<Vec<_>>() });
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
        let item = Message::from_json(name, &Json::Object(members));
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
    let updated = if update.is_empty() {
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
        if !updated.is_empty() {
            out["updated"] = rows(&super::update(&document, args, updated)?);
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
    use super::super::Severity;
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
        let count = counts.entry(f.code.clone()).or_insert(json!(0));
        *count = json!(count.as_u64().unwrap_or(0) + 1);
    }
    let (severity, codes) = (args.text("severity")?, args.filter("codes")?);
    let findings: Vec<_> = check
        .findings
        .iter()
        .filter(|f| severity.is_none_or(|s| s == name(f.severity)))
        .filter(|f| codes.is_empty() || codes.contains(&f.code.as_str()))
        .map(|f| {
            let mut out = json!({
                "code": f.code,
                "severity": name(f.severity),
                "message": f.message,
                "at": f.at,
                "items": f.items,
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

/// The message, its preset options as JSON, and whether it writes a folder.
pub(super) fn job(kind: &str) -> Option<(&'static str, Json, bool)> {
    let picture = json!({ "plotSettings": { "scale": 1.0, "drillMarks": "PDM_SMALL" },
        "pageMode": "BJPM_ALL_LAYERS_ONE_PAGE" });
    let model = |format: &str| {
        json!({ "format": format, "overwrite": true, "includeUnspecified": true,
            "exportBoardBody": true, "exportComponents": true, "substituteModels": true,
            "boardOutlinesChainingEpsilon": 0.01 })
    };
    // KiCad uses its message for places here too; the numbers are shares from 0 to 1. Without them
    // the picture is black.
    let light = |share: f64| json!({ "xNm": share, "yNm": share, "zNm": share });
    let pages = json!({ "plotSettings": { "plotAll": true, "plotDrawingSheet": true } });
    Some(match kind {
        "gerbers" => (
            "board.jobs.RunBoardJobExportGerbers",
            json!({ "useBoardPlotParams": true, "createGerberJobFile": true,
                "includeNetlistAttributes": true, "useX2Format": true, "precision": "GP_6" }),
            true,
        ),
        "drill" => (
            "board.jobs.RunBoardJobExportDrill",
            json!({ "format": "DF_EXCELLON", "units": "U_MM", "origin": "DO_ABSOLUTE",
                "zerosFormat": "DZF_DECIMAL" }),
            true,
        ),
        "position" => (
            "board.jobs.RunBoardJobExportPosition",
            json!({ "side": "PS_BOTH", "units": "U_MM", "format": "PF_CSV", "singleFile": true }),
            false,
        ),
        "ipc2581" => (
            "board.jobs.RunBoardJobExportIpc2581",
            json!({ "units": "U_MM", "version": "IPC2581V_C", "precision": 6 }),
            false,
        ),
        "odb" => (
            "board.jobs.RunBoardJobExportODB",
            json!({ "units": "U_MM", "precision": 2, "compression": "ODBC_ZIP" }),
            false,
        ),
        "ipcd356" => ("board.jobs.RunBoardJobExportIpcD356", json!({}), false),
        "step" => ("board.jobs.RunBoardJobExport3D", model("B3D_STEP"), false),
        "glb" => ("board.jobs.RunBoardJobExport3D", model("B3D_GLB"), false),
        "stats" => (
            "board.jobs.RunBoardJobExportStats",
            json!({ "format": "SOF_JSON", "units": "U_MM" }),
            false,
        ),
        "pcb_pdf" => ("board.jobs.RunBoardJobExportPdf", picture, false),
        "pcb_svg" => ("board.jobs.RunBoardJobExportSvg", picture, false),
        "render" => (
            "board.jobs.RunBoardJobExportRender",
            json!({ "format": "RF_PNG", "quality": "RQ_BASIC", "side": "RS_TOP", "width": 1600,
                "height": 900, "zoom": 1.0, "appearancePreset": "follow_plot_settings", "antiAlias": true,
                "lightTopIntensity": light(0.3), "lightBottomIntensity": light(0.1),
                "lightSideIntensity": light(0.2), "lightCameraIntensity": light(0.2),
                "lightSideElevation": 60 }),
            false,
        ),
        "schematic_pdf" => ("schematic.jobs.RunSchematicJobExportPdf", pages, false),
        "schematic_svg" => ("schematic.jobs.RunSchematicJobExportSvg", pages, true),
        "bom" => (
            "schematic.jobs.RunSchematicJobExportBOM",
            json!({ "groupSymbols": true,
                "format": { "fieldDelimiter": ",", "stringDelimiter": "\"", "refDelimiter": "," },
                "fields": { "sortField": "Reference", "sortDirection": "BSD_ASCENDING", "fields": [
                    { "name": "Reference", "label": "Reference" },
                    { "name": "Value", "label": "Value", "groupBy": true },
                    { "name": "Footprint", "label": "Footprint", "groupBy": true },
                    { "name": "${QUANTITY}", "label": "Qty" },
                    { "name": "${DNP}", "label": "DNP", "groupBy": true },
                ] } }),
            false,
        ),
        "netlist" => (
            "schematic.jobs.RunSchematicJobExportNetlist",
            json!({ "format": "SNF_KICAD_SEXPR" }),
            false,
        ),
        "spice" => (
            "schematic.jobs.RunSchematicJobExportNetlist",
            json!({ "format": "SNF_SPICE" }),
            false,
        ),
        _ => return None,
    })
}

fn export(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let kind = args.needs_text("kind")?;
    let (name, preset, folder) =
        job(kind).ok_or_else(|| invalid(format!("there is no export {kind}")))?;
    let document: Document = if name.starts_with("board.") {
        (*kicad.board()?).clone()
    } else {
        (*kicad.schematic()?).clone()
    };
    let output = project_path(&document, args.needs_text("output")?)?;
    let taken = if output.is_dir() {
        !folder || output.read_dir().is_ok_and(|mut d| d.next().is_some())
    } else {
        output.exists()
    };
    if taken && !args.flag("overwrite")?.unwrap_or(false) {
        return Err(invalid(format!("{} exists already", output.display())));
    }
    let parent = if folder {
        Some(output.as_path())
    } else {
        output.parent()
    };
    if let Some(parent) = parent {
        let made = std::fs::create_dir_all(parent);
        made.map_err(|e| invalid(format!("{}: {e}", parent.display())))?;
    }
    let bad = |e: super::super::proto::ProtoError| invalid(e.to_string());
    let mut job = Message::from_json(name, &preset).map_err(bad)?;
    if job.has_field("plot_settings.layers") {
        let board = Board::new(document.clone());
        let mut layers = layers(&board, &args.filter("layers")?)?;
        if layers.is_empty() && kind != "gerbers" {
            layers = ["BL_F_Cu", "BL_F_SilkS", "BL_Edge_Cuts"]
                .map(String::from)
                .into();
        }
        if !layers.is_empty() {
            job = job.with_all("plot_settings.layers", layers);
        }
    }
    if let Some(options) = args.object("options")? {
        job.merge_json(&Json::Object(options.0.clone()))
            .map_err(bad)?;
    }
    let copy = Copy::to_export(kicad, &document)?;
    let source = copy.as_ref().map_or(&document, |c| &c.document);
    let done = source.export(job, &output)?;
    let mut out = json!({ "files": done.files });
    if !done.warning.is_empty() {
        out["warning"] = json!(done.warning);
    }
    Ok(out)
}

fn send(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let name = args.needs_text("command")?;
    let name = name.strip_prefix("kiapi.").unwrap_or(name);
    // `SaveDocument` is enough for `common.commands.SaveDocument`.
    let short = |n: &&str| n.rsplit('.').next() == Some(name);
    let name = super::super::proto::names().find(short).unwrap_or(name);
    let arguments = args.object("arguments")?;
    let arguments = arguments.map_or_else(|| json!({}), |a| Json::Object(a.0.clone()));
    let command = Message::from_json(name, &arguments).map_err(|e| invalid(e.to_string()))?;
    let has = |field: &str| command.has_field(field);
    let of_a_document = ["document", "board", "schematic", "header"]
        .iter()
        .any(|f| has(f));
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
    Ok(reply.to_json())
}
