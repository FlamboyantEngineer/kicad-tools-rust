//! Tools for the symbol and footprint libraries the running KiCad knows.

use serde_json::{Value as Json, json};

use super::super::proto::Message;
use super::super::{ApiError, Client, LibraryScope, LibraryType};
use super::items::row;
use super::{Args, Effect, Entry, Scope, Toolbox, fits, invalid, library_id, load_libraries, page};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "list_libraries",
        description: "The symbol or footprint libraries KiCad knows, with location and state.",
        effect: Effect::Reads,
        scope: Scope::Libraries,
        properties: r#"
            "kind": {"enum": ["symbol", "footprint"]},
            "query": {"type": "string"},
            "scope": {"enum": ["project", "global", "both"], "description": "Default both."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &["kind"],
        run: list,
    },
    Entry {
        name: "find_library_items",
        description: "Find symbols or footprints by name, in the libraries given or in all.",
        effect: Effect::Reads,
        scope: Scope::Libraries,
        properties: r#"
            "kind": {"enum": ["symbol", "footprint"]},
            "query": {"type": "string", "description": "Part of a name, or a pattern with * and ?."},
            "libraries": {"type": "array", "items": {"type": "string"}},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 50."}"#,
        required: &["kind"],
        run: find,
    },
    Entry {
        name: "get_library_item",
        description: "A library symbol with its pins, or a footprint with its pads. Places are in mm from its origin, Y down.",
        effect: Effect::Reads,
        scope: Scope::Libraries,
        properties: r#"
            "kind": {"enum": ["symbol", "footprint"]},
            "id": {"type": "string", "description": "Such as Device:R or Resistor_SMD:R_0603_1608Metric."}"#,
        required: &["kind", "id"],
        run: get,
    },
    Entry {
        name: "reload_libraries",
        description: "Have KiCad read libraries again after their files changed. Placed symbols and footprints stay as they are.",
        effect: Effect::Writes,
        scope: Scope::Libraries,
        properties: r#"
            "kind": {"enum": ["symbol", "footprint"]},
            "scope": {"enum": ["project", "global"]},
            "libraries": {"type": "array", "items": {"type": "string"}}"#,
        required: &["kind", "scope", "libraries"],
        run: |kicad, args| {
            let names = args.texts("libraries")?;
            let (kind, scope) = (kind(args)?, scope(args)?);
            // Each has read the files for itself.
            on_all(kicad, |c| c.reload_libraries(kind, scope, &names))?;
            Ok(json!({ "reloaded": names }))
        },
    },
    Entry {
        name: "open_footprint",
        description: "Show a library footprint in KiCad's footprint editor, which has to be open.",
        effect: Effect::Reads,
        scope: Scope::Libraries,
        properties: r#""id": {"type": "string", "description": "Such as Resistor_SMD:R_0603_1608Metric."}"#,
        required: &["id"],
        run: |kicad, args| {
            let (library, name) = library_id(args.needs_text("id")?)?;
            on_any(kicad, |c| c.open_library_footprint(library, name))?;
            Ok(json!({ "opened": true }))
        },
    },
];

fn kind(args: &Args) -> Result<LibraryType, ApiError> {
    match args.needs_text("kind")? {
        "symbol" => Ok(LibraryType::Symbol),
        "footprint" => Ok(LibraryType::Footprint),
        _ => Err(invalid("kind is symbol or footprint")),
    }
}

fn scope(args: &Args) -> Result<LibraryScope, ApiError> {
    match args.text("scope")?.unwrap_or("both") {
        "project" => Ok(LibraryScope::Project),
        "global" => Ok(LibraryScope::Global),
        "both" => Ok(LibraryScope::Both),
        _ => Err(invalid("scope is project, global or both")),
    }
}

/// Asks each instance until one has the command and the library: the board editor knows footprints,
/// the schematic editor symbols.
fn on_any<T>(kicad: &Toolbox, ask: impl Fn(&Client) -> Result<T, ApiError>) -> Result<T, ApiError> {
    let mut failed = Vec::new();
    for client in &kicad.clients {
        match ask(client) {
            Ok(done) => return Ok(done),
            Err(e) => failed.push(e),
        }
    }
    Err(reason(failed))
}

/// Asks every instance. One of them has to have the command and the library.
fn on_all(kicad: &Toolbox, ask: impl Fn(&Client) -> Result<(), ApiError>) -> Result<(), ApiError> {
    let answers: Vec<_> = kicad.clients.iter().map(ask).collect();
    if answers.iter().any(Result::is_ok) {
        return Ok(());
    }
    Err(reason(
        answers.into_iter().filter_map(Result::err).collect(),
    ))
}

/// The error to tell when every instance failed: the first of one that has the command, else the last.
fn reason(mut failed: Vec<ApiError>) -> ApiError {
    let told = failed
        .iter()
        .position(|e| !e.is_unsupported() && !e.is_not_open());
    match told {
        Some(told) => failed.swap_remove(told),
        None => failed
            .pop()
            .unwrap_or_else(|| ApiError::NotRunning("nothing is open".into())),
    }
}

fn list(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let (kind, scope, query) = (kind(args)?, scope(args)?, args.text("query")?);
    let libraries = on_any(kicad, |c| c.libraries(&[kind], scope))?;
    let rows = libraries.iter().filter(|l| {
        let name = l.text("entry.nickname");
        query.is_none_or(|q| fits(q, name) || fits(q, l.text("entry.description")))
    });
    let rows = rows.map(|l| {
        let mut out = json!({
            "library": l.text("entry.nickname"),
            "location": l.text("entry.uri"),
            "scope": l.enumeration("entry.scope").trim_start_matches("LTS_").to_lowercase(),
            "state": l.enumeration("status").trim_start_matches("LLS_").to_lowercase(),
        });
        for (key, field) in [
            ("description", "entry.description"),
            ("error", "error_message"),
        ] {
            if !l.text(field).is_empty() {
                out[key] = json!(l.text(field));
            }
        }
        out
    });
    page(args, "libraries", rows.collect(), 100)
}

fn find(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let (kind, names) = (kind(args)?, args.texts("libraries")?);
    let query = args.text("query")?.unwrap_or("*");
    let items = on_any(kicad, |c| {
        load_libraries(c, kind);
        c.library_items(kind, &names)
    })?;
    let items = items.iter().filter(|(_, name)| fits(query, name));
    let rows = items.map(|(library, name)| json!(format!("{library}:{name}")));
    page(args, "items", rows.collect(), 50)
}

fn get(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let kind = kind(args)?;
    let id = library_id(args.needs_text("id")?)?;
    // The open document brings the libraries of its project.
    let documents = if kind == LibraryType::Symbol {
        "DOCTYPE_SCHEMATIC"
    } else {
        "DOCTYPE_PCB"
    };
    let document = kicad.find(documents)?.into_iter().next();
    let found = on_any(kicad, |c| {
        c.library_definitions(kind, &[id], document.as_ref())
    })?;
    let item = &found[0];
    if kind == LibraryType::Footprint {
        let parts: Vec<_> = item.messages("items").filter_map(Message::unpack).collect();
        let pads = parts.iter().filter(|p| p.kind() == "Pad").map(|p| {
            let mut out = row(p);
            let size = p.messages("pad_stack.copper_layers").next();
            let size = size.and_then(|s| s.message("size"));
            out["size"] = size.map_or(Json::Null, |s| super::at(super::super::geometry::point(s)));
            out
        });
        let models = parts.iter().filter(|p| p.kind() == "Footprint3DModel");
        return Ok(json!({
            "id": args.needs_text("id")?,
            "description": item.text("attributes.description"),
            "keywords": item.text("attributes.keywords"),
            "pads": pads.collect::<Vec<_>>(),
            "models": models.map(|m| m.text("filename")).collect::<Vec<_>>(),
        }));
    }
    let children = item
        .messages("items")
        .filter_map(|c| Some((c.int("unit.unit"), c.message("item")?.unpack()?)));
    let pins = children
        .filter(|(_, i)| i.kind() == "SchematicPin")
        .map(|(unit, p)| {
            let kind = p.enumeration("electrical_type");
            let mut out = json!({
                "number": p.text("number"),
                "name": p.text("name"),
                "type": kind.trim_start_matches("EPT_").to_lowercase(),
                "at": p.message("position").map(|p| super::at(super::super::geometry::point(p))),
            });
            if item.int("unit_count") > 1 {
                out["unit"] = json!(unit);
            }
            out
        });
    let text = |field: &str| item.text(&format!("{field}.text.text"));
    Ok(json!({
        "id": args.needs_text("id")?,
        "reference": text("reference_field"),
        "value": text("value_field"),
        "description": text("description_field"),
        "footprint": text("footprint_field"),
        "datasheet": text("datasheet_field"),
        "units": item.int("unit_count").max(1),
        "power": item.enumeration("type") == "SST_GLOBAL_POWER",
        "pins": pins.collect::<Vec<_>>(),
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::super::fake::{Answer, kicad, version};
    use super::*;

    /// KT-TOOLS-1.5
    #[test]
    fn the_reason_of_the_kicad_that_has_the_command_is_told() {
        let one = |status: &'static str| {
            kicad(move |c| match c.kind() {
                "GetVersion" => version(11),
                "GetOpenDocuments" => Answer::Reply(
                    "AS_OK",
                    Message::new("common.commands.GetOpenDocumentsResponse"),
                ),
                _ => Answer::Reply(status, Message::new("google.protobuf.Empty")),
            })
        };
        let (board, _seen, _file) = one("AS_BAD_REQUEST");
        let (schematic, _seen, _other) = one("AS_UNHANDLED");
        let (board, schematic) = (board.unwrap(), schematic.unwrap());
        for clients in [[&board, &schematic], [&schematic, &board]] {
            let both = Toolbox::new(clients.map(Client::clone).into());
            for (tool, args) in [
                (
                    "get_library_item",
                    json!({"kind": "footprint", "id": "a:b"}),
                ),
                (
                    "reload_libraries",
                    json!({"kind": "footprint", "scope": "global", "libraries": ["a"]}),
                ),
            ] {
                let error = both.call(tool, &args).unwrap_err();
                assert!(
                    matches!(&error, ApiError::Refused { status, .. } if status == "AS_BAD_REQUEST"),
                    "{tool}: {error:?}"
                );
            }
        }
    }
}
