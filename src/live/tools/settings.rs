//! Tools for the settings of the board, the schematic and the project.

use serde_json::{Map, Value as Json, json};

use super::super::proto::{Message, ProtoError};
use super::super::{ApiError, Document};
use super::items::layer_name;
use super::{Args, Effect, Entry, Toolbox, invalid};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_settings",
        description: "Settings of the open board, schematic and project, in the JSON form that update_settings takes: lengths in nanometres. rules: minimum sizes and clearances, predefined sizes, teardrops, severities. custom_rules: the .kicad_dru rules. layers: copper count and enabled layers.",
        effect: Effect::Reads,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"], "description": "For title_block, page and variants when both are open. Default pcb."},
            "sections": {"type": "array", "items": {"enum": ["rules", "custom_rules", "stackup", "layers", "text_defaults", "plot", "origins", "title_block", "page", "variants", "net_classes", "net_class_assignments", "text_variables"]}}"#,
        required: &["sections"],
        run: |kicad, args| {
            let mut out = Map::new();
            for section in args.texts("sections")? {
                out.insert(section.into(), read(kicad, args, section)?);
            }
            Ok(Json::Object(out))
        },
    },
    Entry {
        name: "update_settings",
        description: "Change one section of get_settings. values has only the members to change, as get_settings shows them; a list replaces the whole list. origins takes grid and drill as [x, y] in mm. layers takes copper (a count) and others (names). variants takes add, delete, rename {from, to} and show. Settings are not in KiCad's undo.",
        effect: Effect::Writes,
        properties: r#"
            "document": {"enum": ["pcb", "schematic"], "description": "For title_block, page and variants. Default pcb."},
            "section": {"enum": ["rules", "custom_rules", "stackup", "layers", "plot", "origins", "title_block", "page", "variants", "text_variables"]},
            "values": {"type": "object"}"#,
        required: &["section", "values"],
        run: write,
    },
    Entry {
        name: "update_net_classes",
        description: "Add net classes or change those that exist, and put nets in classes. Only the values given change. Not in KiCad's undo.",
        effect: Effect::Writes,
        properties: r#"
            "classes": {"type": "array", "items": {"type": "object", "properties": {
                "name": {"type": "string"}, "clearance": {"type": "number"}, "track_width": {"type": "number"},
                "via_diameter": {"type": "number"}, "via_drill": {"type": "number"},
                "diff_pair_width": {"type": "number"}, "diff_pair_gap": {"type": "number"}, "priority": {"type": "integer"},
                "delete": {"type": "boolean"}}, "required": ["name"]}, "description": "Lengths in mm."},
            "nets": {"type": "object", "description": "Net to its classes, such as {\"VBUS\": [\"Power\"]}. Replaces that net's classes."},
            "patterns": {"type": "object", "description": "Pattern of net names to a class, such as {\"USB_*\": \"USB\"}."}"#,
        required: &[],
        run: net_classes,
    },
];

#[allow(clippy::needless_pass_by_value)] // For `map_err`.
fn bad(e: ProtoError) -> ApiError {
    invalid(e.to_string())
}

fn list(items: &[Message]) -> Json {
    items.iter().map(Message::to_json).collect()
}

/// The document a section of either editor is of: the board unless the argument says otherwise.
fn either(kicad: &Toolbox, args: &Args) -> Result<Document, ApiError> {
    if args.text("document")?.is_some() {
        return kicad.document(args);
    }
    match kicad.board() {
        Ok(board) => Ok((*board).clone()),
        Err(_) => kicad.document(args),
    }
}

fn read(kicad: &Toolbox, args: &Args, section: &str) -> Result<Json, ApiError> {
    Ok(match section {
        "rules" => kicad.board()?.rules()?.to_json(),
        "custom_rules" => list(&kicad.board()?.custom_rules()?),
        "stackup" => kicad.board()?.stackup()?.to_json(),
        "layers" => {
            let board = kicad.board()?;
            let (copper, layers) = board.layers()?;
            let layers = layers.iter().map(|l| {
                let name = layer_name(l);
                let shown = board.layer_name(l)?;
                Ok(if shown == name {
                    json!({ "layer": name })
                } else {
                    json!({ "layer": name, "user_name": shown })
                })
            });
            let layers: Result<Vec<_>, ApiError> = layers.collect();
            json!({ "copper": copper, "layers": layers? })
        }
        "text_defaults" => list(&kicad.board()?.graphics_defaults()?),
        "plot" => kicad.board()?.plot_settings()?.to_json(),
        "origins" => {
            let board = kicad.board()?;
            json!({ "grid": board.origin(false)?, "drill": board.origin(true)? })
        }
        "title_block" => either(kicad, args)?.title_block()?.to_json(),
        "page" => either(kicad, args)?.page()?.to_json(),
        "variants" => {
            let document = either(kicad, args)?;
            let variants = document.variants()?.into_iter();
            let variants =
                variants.map(|(name, text)| json!({ "name": name, "description": text }));
            json!({ "variants": variants.collect::<Vec<_>>(), "shown": document.current_variant()? })
        }
        "net_classes" => list(&either(kicad, args)?.project().net_classes()?),
        "net_class_assignments" => either(kicad, args)?
            .project()
            .class_assignments()?
            .to_json(),
        "text_variables" => {
            let variables = either(kicad, args)?.project().text_variables()?.into_iter();
            Json::Object(variables.map(|(k, v)| (k, json!(v))).collect())
        }
        _ => return Err(invalid(format!("there is no section {section}"))),
    })
}

fn write(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let section = args.needs_text("section")?;
    let object = args.object("values")?;
    let object = object.ok_or_else(|| invalid("values is missing"))?;
    let values = Json::Object(object.0.clone());
    let changed = |mut message: Message| {
        message.merge_json(&values).map_err(bad)?;
        Ok::<_, ApiError>(message)
    };
    match section {
        "rules" => {
            let board = kicad.board()?;
            board.set_rules(&changed(board.rules()?)?)?;
        }
        "custom_rules" => {
            let rules = object.objects("rules")?;
            if object.get("rules").is_none() {
                return Err(invalid("values has the whole list as rules"));
            }
            let rules = rules
                .iter()
                .map(|r| Message::from_json("board.CustomRule", &Json::Object(r.0.clone())))
                .collect::<Result<Vec<_>, _>>();
            kicad.board()?.set_custom_rules(&rules.map_err(bad)?)?;
        }
        "stackup" => {
            let board = kicad.board()?;
            board.set_stackup(&changed(board.stackup()?)?)?;
        }
        "layers" => {
            let board = kicad.board()?;
            let (copper, now) = board.layers()?;
            let copper = object.number("copper")?.map_or(copper, |n| n as u32);
            let others = match object.get("others") {
                Some(_) => super::items::layers(&board, &object.texts("others")?)?,
                None => now,
            };
            let is_copper = |l: &String| l.ends_with("_Cu");
            let others: Vec<_> = others
                .iter()
                .filter(|l| !is_copper(l))
                .map(String::as_str)
                .collect();
            board.set_layers(copper, &others)?;
        }
        "plot" => {
            let board = kicad.board()?;
            board.set_plot_settings(&changed(board.plot_settings()?)?)?;
        }
        "origins" => {
            let board = kicad.board()?;
            for (key, drill) in [("grid", false), ("drill", true)] {
                if let Some([x, y]) = object.point(key)? {
                    board.set_origin(drill, x, y)?;
                }
            }
        }
        "title_block" => {
            let document = either(kicad, args)?;
            document.set_title_block(&changed(document.title_block()?)?)?;
        }
        "page" => {
            let document = either(kicad, args)?;
            document.set_page(&changed(document.page()?)?)?;
        }
        "variants" => {
            let document = either(kicad, args)?;
            for name in object.texts("add")? {
                document.add_variant(name, "")?;
            }
            for name in object.texts("delete")? {
                document.delete_variant(name)?;
            }
            if let Some(rename) = object.object("rename")? {
                document.rename_variant(rename.needs_text("from")?, rename.needs_text("to")?)?;
            }
            if let Some(name) = object.text("show")? {
                document.show_variant(Some(name).filter(|n| !n.is_empty()))?;
            }
        }
        "text_variables" => {
            let mut variables = Vec::new();
            for key in object.0.keys() {
                variables.push((key.as_str(), object.needs_text(key)?));
            }
            either(kicad, args)?
                .project()
                .set_text_variables(&variables, false)?;
        }
        _ => return Err(invalid(format!("{section} cannot be changed here"))),
    }
    Ok(json!({ "changed": section, "now": read(kicad, args, section)? }))
}

fn net_classes(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let project = either(kicad, args)?.project();
    let mut classes = project.net_classes()?;
    let changes = args.objects("classes")?;
    for change in &changes {
        let name = change.needs_text("name")?;
        if change.flag("delete")? == Some(true) {
            if name == "Default" {
                return Err(invalid("the class Default cannot be deleted"));
            }
            classes.retain(|c| c.text("name") != name);
            continue;
        }
        let at = classes.iter().position(|c| c.text("name") == name);
        let at = at.unwrap_or_else(|| {
            let new = Message::new("common.project.NetClass");
            classes.push(new.with("name", name).with("type", "NCT_EXPLICIT"));
            classes.len() - 1
        });
        let class = &mut classes[at];
        for (key, path) in [
            ("clearance", "board.clearance.value_nm"),
            ("track_width", "board.track_width.value_nm"),
            ("diff_pair_width", "board.diff_pair_track_width.value_nm"),
            ("diff_pair_gap", "board.diff_pair_gap.value_nm"),
        ] {
            if let Some(value) = change.number(key)? {
                class.set(path, super::super::nm(value));
            }
        }
        if let Some(priority) = change.number("priority")? {
            class.set("priority", priority as i64);
        }
        let (size, drill) = (change.number("via_diameter")?, change.number("via_drill")?);
        if size.is_some() || drill.is_some() {
            super::board::size_via(class, "board.via_stack", size, drill);
        }
    }
    if !changes.is_empty() {
        project.set_net_classes(&classes, true)?;
    }
    let pairs = args.object("nets")?;
    let mut nets = Vec::new();
    for net in pairs.iter().flat_map(|p| p.0.keys()) {
        let classes = pairs.as_ref().map(|p| p.texts(net)).transpose()?;
        nets.push((net.as_str(), classes.unwrap_or_default()));
    }
    let given = args.object("patterns")?;
    let mut patterns = Vec::new();
    for pattern in given.iter().flat_map(|p| p.0.keys()) {
        let class = given.as_ref().map(|p| p.needs_text(pattern)).transpose()?;
        patterns.push((pattern.as_str(), class.unwrap_or_default()));
    }
    let known = |c: &str| classes.iter().any(|k| k.text("name") == c);
    let used = nets
        .iter()
        .flat_map(|n| n.1.iter())
        .chain(patterns.iter().map(|p| &p.1));
    if let Some(wrong) = used.copied().find(|c| !known(c)) {
        return Err(invalid(format!("there is no net class {wrong}")));
    }
    if !nets.is_empty() || !patterns.is_empty() {
        project.assign_classes(&nets, &patterns, false)?;
    }
    let names: Vec<_> = project.net_classes()?;
    let names: Vec<_> = names.iter().map(|c| c.text("name")).collect();
    Ok(json!({ "classes": names, "assignments": project.class_assignments()?.to_json() }))
}
