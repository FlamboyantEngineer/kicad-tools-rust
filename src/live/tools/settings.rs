//! Tools for the settings of the board, the schematic and the project.

use std::collections::BTreeSet;

use serde_json::{Map, Value as Json, json};

use super::super::proto::{Message, ProtoError};
use super::super::{ApiError, Document, DocumentKind};
use super::items::layer_name;
use super::schematic::{integer, length};
use super::{Args, Effect, Entry, Scope, Toolbox, invalid, is_board};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "get_settings",
        description: "Settings of the open board, schematic and project, in the JSON form that update_settings takes: lengths in nanometres. rules: minimum sizes and clearances, predefined sizes, teardrops, severities. custom_rules: the .kicad_dru rules. layers: copper count and enabled layers.",
        effect: Effect::Reads,
        scope: Scope::Either,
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
        scope: Scope::Either,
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
        scope: Scope::Either,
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

#[expect(clippy::needless_pass_by_value, reason = "`map_err` gives it by value")]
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
        // Two boards, or one that does not answer, are no reason to change the schematic.
        Err(e) if e.is_not_open() => match kicad.schematic() {
            Ok(schematic) => Ok((*schematic).clone()),
            Err(e) if e.is_not_open() => Err(ApiError::NoDocument(DocumentKind::Any)),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// The document whose settings a call changes.
pub(super) fn document(kicad: &Toolbox, args: &Args) -> Result<Document, ApiError> {
    match args.text("section")? {
        Some("rules" | "custom_rules" | "stackup" | "layers" | "plot" | "origins") => {
            Ok((*kicad.board()?).clone())
        }
        _ => either(kicad, args),
    }
}

/// Refuses members that a section does not have, and a change without any.
fn only(values: &Args, section: &str, known: &[&str]) -> Result<(), ApiError> {
    if let Some(wrong) = values.0.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(invalid(format!(
            "{section} has no {wrong}; it has {}",
            known.join(", ")
        )));
    }
    Ok(())
}

/// The error of a change after others that are made.
fn after(done: &[String], e: ApiError) -> ApiError {
    if done.is_empty() || e.is_uncertain() {
        return e;
    }
    invalid(format!("{e}; done before that: {}", done.join(", ")))
}

/// The number of copper layers KiCad's boards can have.
const COPPER: std::ops::RangeInclusive<u32> = 1..=128;

/// Changes the variants: all names are checked before the first is sent.
fn change_variants(document: &Document, values: &Args) -> Result<(), ApiError> {
    only(values, "variants", &["add", "delete", "rename", "show"])?;
    let (add, delete) = (values.texts("add")?, values.texts("delete")?);
    let rename = values.object("rename")?;
    let rename = rename
        .map(|r| {
            only(&r, "rename", &["from", "to"])?;
            Ok::<_, ApiError>((r.needs_text("from")?, r.needs_text("to")?))
        })
        .transpose()?;
    let show = values.text("show")?;
    let now = document.variants()?;
    let mut names: BTreeSet<&str> = now.iter().map(|(name, _)| name.as_str()).collect();
    let none = |name: &str| invalid(format!("there is no variant {name}"));
    let fresh = |new: bool, name: &str| {
        if name.trim().is_empty() {
            return Err(invalid("a variant needs a name"));
        }
        new.then_some(())
            .ok_or_else(|| invalid(format!("there is a variant {name} already")))
    };
    for name in &add {
        fresh(names.insert(name), name)?;
    }
    for name in &delete {
        if !names.remove(name) {
            return Err(none(name));
        }
    }
    if let Some((from, to)) = rename {
        if !names.remove(from) {
            return Err(none(from));
        }
        fresh(names.insert(to), to)?;
    }
    if let Some(name) = show.filter(|n| !n.is_empty() && !names.contains(n)) {
        return Err(none(name));
    }

    let mut done = Vec::new();
    for name in add {
        document
            .add_variant(name, "")
            .map_err(|e| after(&done, e))?;
        done.push(format!("{name} added"));
    }
    for name in delete {
        document.delete_variant(name).map_err(|e| after(&done, e))?;
        done.push(format!("{name} deleted"));
    }
    if let Some((from, to)) = rename {
        document
            .rename_variant(from, to)
            .map_err(|e| after(&done, e))?;
        done.push(format!("{from} renamed to {to}"));
    }
    if let Some(name) = show {
        let name = Some(name).filter(|n| !n.is_empty());
        document.show_variant(name).map_err(|e| after(&done, e))?;
    }
    Ok(())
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
    if object.0.is_empty() {
        return Err(invalid("values has nothing to change"));
    }
    let mut of = None;
    let mut either = || {
        let document = either(kicad, args)?;
        of = Some(if is_board(&document) {
            "pcb"
        } else {
            "schematic"
        });
        Ok::<_, ApiError>(document)
    };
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
            only(&object, section, &["rules"])?;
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
            only(&object, section, &["copper", "others"])?;
            let given = integer(&object, "copper", COPPER)?;
            let board = kicad.board()?;
            let (copper, now) = board.layers()?;
            let copper = given.unwrap_or(copper);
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
            only(&object, section, &["grid", "drill"])?;
            let mut places = Vec::new();
            for (key, drill) in [("grid", false), ("drill", true)] {
                if let Some([x, y]) = object.point(key)? {
                    // As far as KiCad can hold it.
                    let both = [("x".to_owned(), json!(x)), ("y".to_owned(), json!(y))];
                    let both = Map::from_iter(both);
                    let [x, y] = super::schematic::place_of(&Args(&both), key)?;
                    places.push((key, drill, [x, y]));
                }
            }
            let board = kicad.board()?;
            let mut done = Vec::new();
            for (key, drill, [x, y]) in places {
                board.set_origin(drill, x, y).map_err(|e| after(&done, e))?;
                done.push(format!("{key} set"));
            }
        }
        "title_block" => {
            let document = either()?;
            document.set_title_block(&changed(document.title_block()?)?)?;
        }
        "page" => {
            let document = either()?;
            document.set_page(&changed(document.page()?)?)?;
        }
        "variants" => {
            change_variants(&either()?, &object)?;
        }
        "text_variables" => {
            let mut variables = Vec::new();
            for key in object.0.keys() {
                variables.push((key.as_str(), object.needs_text(key)?));
            }
            either()?.project().set_text_variables(&variables, false)?;
        }
        _ => return Err(invalid(format!("{section} cannot be changed here"))),
    }
    let mut out = json!({ "changed": section });
    if let Some(of) = of {
        out["document"] = json!(of);
    }
    match read(kicad, args, section) {
        Ok(now) => out["now"] = now,
        // It is changed all the same.
        Err(e) => out["warning"] = json!(format!("the settings could not be read again: {e}")),
    }
    Ok(out)
}

/// A length that is not below zero.
fn size(args: &Args, key: &str) -> Result<Option<f64>, ApiError> {
    let value = length(args, key)?;
    if value.is_some_and(|v| v < 0.0) {
        return Err(invalid(format!("{key} is below zero")));
    }
    Ok(value)
}

fn net_classes(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let changes = args.objects("classes")?;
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

    let project = either(kicad, args)?.project();
    let mut classes = project.net_classes()?;
    let mut deleted = BTreeSet::new();
    for change in &changes {
        let name = change.needs_text("name")?;
        if name.trim().is_empty() {
            return Err(invalid("a net class needs a name"));
        }
        let at = classes.iter().position(|c| c.text("name") == name);
        if change.flag("delete")? == Some(true) {
            if name == "Default" {
                return Err(invalid("the class Default cannot be deleted"));
            }
            let at = at.ok_or_else(|| invalid(format!("there is no net class {name}")))?;
            classes.remove(at);
            deleted.insert(name);
            continue;
        }
        deleted.remove(name);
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
            if let Some(value) = size(change, key)? {
                class.set(path, super::super::nm(value));
            }
        }
        if let Some(priority) = integer(change, "priority", 0..=i32::MAX as u32)? {
            class.set("priority", i64::from(priority));
        }
        let (diameter, drill) = (size(change, "via_diameter")?, size(change, "via_drill")?);
        if diameter.is_some() || drill.is_some() {
            super::board::size_via(class, "board.via_stack", diameter, drill);
        }
    }
    let known = |c: &str| classes.iter().any(|k| k.text("name") == c);
    let used = nets
        .iter()
        .flat_map(|n| n.1.iter())
        .chain(patterns.iter().map(|p| &p.1));
    if let Some(wrong) = used.copied().find(|c| !known(c)) {
        return Err(invalid(format!(
            "there is no net class {wrong}: nothing was changed"
        )));
    }

    let mut done = Vec::new();
    if !changes.is_empty() {
        project.set_net_classes(&classes, true)?;
        done.push("the classes are changed".to_owned());
    }
    if !nets.is_empty() || !patterns.is_empty() {
        project
            .assign_classes(&nets, &patterns, false)
            .map_err(|e| after(&done, e))?;
    }
    let names: Vec<_> = project.net_classes()?;
    let names: Vec<_> = names.iter().map(|c| c.text("name")).collect();
    let assignments = project.class_assignments()?;
    let mut out = json!({ "classes": names, "assignments": assignments.to_json() });
    let mut left: Vec<&str> = Vec::new();
    for net in assignments.messages("assignments") {
        if net.texts("netclasses").iter().any(|c| deleted.contains(c)) {
            left.push(net.text("net"));
        }
    }
    for pattern in assignments.messages("pattern_assignments") {
        if deleted.contains(pattern.text("netclass")) {
            left.push(pattern.text("pattern"));
        }
    }
    if !left.is_empty() {
        out["warning"] = json!("some nets are still assigned to a class that was deleted");
        out["still_assigned"] = json!(left);
    }
    Ok(out)
}
