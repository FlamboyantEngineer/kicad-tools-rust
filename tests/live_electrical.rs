//! Electrical properties in the open schematic, against a stand-in for KiCad (KT-EM-2.4, KT-EM-3.2). `tests/live.rs` has the
//! same with KiCad itself.
#![cfg(all(feature = "live-tools", unix))]

mod live_server;
mod scratch;

use std::sync::{Arc, Mutex};

use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{ApiError, Client, Options};
use live_server::Answer;
use serde_json::{Value as Json, json};

const MAIN: &str = include_str!("fixtures/electrical/main.kicad_sch");
const LABEL: &str = "00000000-0000-4000-8000-000000000101";
const SECOND: &str = "00000000-0000-4000-8000-000000000105";
const SHEET_PIN: &str = "00000000-0000-4000-8000-000000000411";

/// The ids of the units of U1, without their last figure.
const UNIT: &str = "00000000-0000-4000-8000-00000000030";

/// What is different in a KiCad.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Plain,
    /// Says yes to every change and keeps no properties.
    Forgets,
    /// Replies to the first update twice instead of acknowledging the second.
    Repeats,
    /// Has only the first unit of the part, with a copy of the library symbol for itself.
    OwnCopy,
}

/// A KiCad that has the label and the part of the fixture.
struct Fake {
    tools: Toolbox,
    changes: Arc<Mutex<Vec<String>>>,
    /// The items of all updates.
    sent: Arc<Mutex<Vec<Message>>>,
    _root: scratch::Project,
}

/// One definition for every unit, with only the output of the first unit.
fn unit_of_buffer(unit: i64) -> Message {
    let pin = Message::new("schematic.types.SchematicPin").with("number", "2");
    let child = Message::new("schematic.types.SchematicSymbolChild")
        .with("unit.unit", 1)
        .with("item", pin.pack());
    Message::new("schematic.types.SchematicSymbolInstance")
        .with("id.value", format!("{UNIT}{unit}"))
        .with("unit.unit", unit)
        .with("reference_field.text.text", "U1")
        .with("definition.items", child)
}

fn reply(command: &Message, kicad: Kind) -> Message {
    let path = Message::new("common.types.SheetPath").with(
        "path",
        Message::new("common.types.KIID").with("value", "root"),
    );
    match command.kind() {
        "GetVersion" => Message::new("common.commands.GetVersionResponse")
            .with("version.major", 11)
            .with("version.full_version", "11.0.0-rc1"),
        "GetOpenDocuments" => {
            let mut reply = Message::new("common.commands.GetOpenDocumentsResponse");
            if command.enumeration("type") == "DOCTYPE_SCHEMATIC" {
                let document = Message::new("common.types.DocumentSpecifier")
                    .with("type", "DOCTYPE_SCHEMATIC")
                    .with("project.name", "main");
                reply.push("documents", document);
            }
            reply
        }
        "GetSchematicHierarchy" => {
            let sheet = Message::new("schematic.types.SheetInstance")
                .with("path", path)
                .with("filename", "main.kicad_sch");
            Message::new("schematic.commands.SchematicHierarchyResponse")
                .with("top_level_sheets", sheet)
        }
        "SaveDocumentToString" => {
            Message::new("common.commands.SavedDocumentResponse").with("contents", MAIN)
        }
        "GetSchematicNetlist" => Message::new("schematic.commands.SchematicNetlistResponse"),
        "GetItems" | "GetItemsById" if kicad == Kind::OwnCopy => {
            // 11.0.0-rc1 gives the name of the copy and no library.
            let copy = unit_of_buffer(1)
                .with("lib_id.entry_name", "BUF2_1")
                .with("definition.id.entry_name", "BUF2_1");
            Message::new("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with("items", copy.pack())
        }
        "GetItems" => {
            let old = Message::new("common.types.CustomProperty")
                .with("key", "em.v1.allowable_noise_v")
                .with("value", "0.2");
            let label = Message::new("schematic.types.LocalLabel")
                .with("id.value", LABEL)
                .with("text.text", "CLK")
                .with("custom_properties", old);
            let other = Message::new("schematic.types.LocalLabel").with("id.value", SECOND);
            let labels = command.enums("types").iter().any(|t| t == "KOT_SCH_LABEL");
            let units = (1..=3).map(|unit| unit_of_buffer(unit).pack());
            Message::new("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all(
                    "items",
                    if labels {
                        units.chain([label.pack(), other.pack()]).collect()
                    } else {
                        units.collect::<Vec<_>>()
                    },
                )
        }
        "BeginCommit" => {
            Message::new("common.commands.BeginCommitResponse").with("id.value", "step")
        }
        "EndCommit" => Message::new("common.commands.EndCommitResponse"),
        "UpdateItems" => {
            let first = command.messages("items").next().unwrap();
            let results = command.messages("items").map(|item| {
                let item = if kicad == Kind::Repeats { first } else { item };
                let mut item = item.unpack().unwrap();
                if kicad == Kind::Forgets {
                    item.clear("custom_properties");
                }
                Message::new("common.commands.ItemUpdateResult")
                    .with("status.code", "ISC_OK")
                    .with("item", item.pack())
            });
            Message::new("common.commands.UpdateItemsResponse")
                .with("status", "IRS_OK")
                .with_all("updated_items", results)
        }
        other => panic!("not expected: {other}"),
    }
}

impl Fake {
    fn new(kicad: Kind) -> Self {
        let root = scratch::Project::new("live-electrical");
        let path = root.join("api");
        let changes = Arc::new(Mutex::new(Vec::new()));
        let seen = changes.clone();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let items = sent.clone();
        live_server::start(&path, move |_, command| {
            let kind = command.kind();
            if !kind.starts_with("Get") && kind != "SaveDocumentToString" {
                let action = command
                    .has_field("action")
                    .then(|| command.enumeration("action"));
                let what = [kind.to_owned(), action.unwrap_or_default()].join(" ");
                seen.lock().unwrap().push(what.trim_end().to_owned());
            }
            if kind == "UpdateItems" {
                let updated = command.messages("items").map(|i| i.unpack().unwrap());
                items.lock().unwrap().extend(updated);
            }
            Answer::Give(reply(command, kicad))
        });
        let client = Client::open(&path, Options::default()).unwrap();
        Self {
            tools: Toolbox::new(vec![client]),
            changes,
            sent,
            _root: root,
        }
    }

    fn edit(&self, more: &Json) -> Result<Json, ApiError> {
        let mut args = json!({"changes": [
            {"label": LABEL, "property": "allowable_noise_v", "value": 0.15, "was": "0.2"}]});
        let args_now = args.as_object_mut().unwrap();
        args_now.extend(more.as_object().unwrap().clone());
        self.tools.call("edit_electrical_properties", &args)
    }

    fn changes(&self) -> Vec<String> {
        self.changes.lock().unwrap().clone()
    }
}

#[test]
fn a_change_is_one_step_and_a_dry_run_is_none() {
    let kicad = Fake::new(Kind::Plain);
    let planned = kicad.edit(&json!({"dry_run": true})).unwrap();
    assert_eq!(kicad.changes(), Vec::<String>::new());
    let volts = &planned["objects"][0]["effective"]["allowable_noise_v"]["value"]["value"];
    assert_eq!(*volts, json!(0.15));
    let made = kicad.edit(&json!({})).unwrap();
    assert_eq!(made["applied"], json!(true));
    assert_eq!(made["objects"], planned["objects"]);
    assert_eq!(
        kicad.changes(),
        ["BeginCommit", "UpdateItems", "EndCommit CMA_COMMIT"]
    );
}

#[test]
fn what_kicad_does_not_keep_is_an_error_and_drops_the_step() {
    let changes = [LABEL, SECOND].map(|label| {
        json!({
            "label": label, "property": "allowable_noise_v", "value": 0.15
        })
    });
    for (kind, args) in [
        (Kind::Forgets, json!({})),
        (Kind::Repeats, json!({"changes": changes})),
    ] {
        let kicad = Fake::new(kind);
        let error = kicad.edit(&args).unwrap_err().to_string();
        assert!(error.contains("did not keep"), "{error}");
        assert_eq!(
            kicad.changes(),
            ["BeginCommit", "UpdateItems", "EndCommit CMA_DROP"]
        );
    }
}

#[test]
fn what_does_not_fit_is_refused_before_anything_is_sent() {
    let kicad = Fake::new(Kind::Plain);
    let one = |change: Json| kicad.edit(&json!({"changes": [change]}));
    let label =
        |property: &str, value: Json| json!({"label": LABEL, "property": property, "value": value});
    for (change, says) in [
        (label("allowable_noise_v", json!(-1)), "allowable_noise_v"),
        (label("rise_time_s", json!(1e-9)), "not to a whole net"),
        (
            json!({"label": LABEL, "property": "routing_priority"}),
            "either a value or reset",
        ),
        (
            json!({"pin": "1", "property": "role", "reset": true}),
            "needs the reference",
        ),
        (
            json!({"label": SHEET_PIN, "property": "routing_priority", "value": 1}),
            "pin of a sheet",
        ),
    ] {
        let error = one(change.clone()).unwrap_err().to_string();
        assert!(error.contains(says), "{change}: {error}");
    }
    let stale = kicad.edit(&json!({"expected_revision": "another"}));
    assert!(matches!(stale, Err(ApiError::Changed { .. })), "{stale:?}");

    // Those that do not hold any more are told, and there is no empty step.
    let stale = json!({"label": LABEL, "property": "allowable_noise_v", "reset": true, "was": "7"});
    let left = one(stale).unwrap();
    assert_eq!(left["applied"], json!(false));
    assert_eq!(left["conflicts"][0]["change"], json!(0));
    assert_eq!(
        left["conflicts"][0]["why"],
        json!("it was changed meanwhile to 0.2")
    );
    assert_eq!(kicad.changes(), Vec::<String>::new());
}

#[test]
fn a_part_with_several_units_is_refused_before_anything_is_sent() {
    // KT-LIVE-4.4: 11.0.0-rc1 can crash, and what the user did not save would be lost.
    let kicad = Fake::new(Kind::Plain);
    let part = format!("{UNIT}1");
    for change in [
        json!({"reference": part, "property": "supply_rails_v", "value": {"VDD": 1.8}}),
        json!({"reference": part, "pin": "2", "property": "rise_time_s", "value": 1e-9}),
    ] {
        for dry_run in [false, true] {
            let label = json!({"label": LABEL, "property": "routing_priority", "value": 2});
            let args = json!({"dry_run": dry_run, "changes": [label, change]});
            let error = kicad.edit(&args).unwrap_err().to_string();
            assert!(error.contains("U1 has several units"), "{error}");
        }
    }
    assert_eq!(kicad.changes(), Vec::<String>::new());
}

#[test]
fn a_missing_pin_in_the_live_definition_stops_the_whole_change() {
    let kicad = Fake::new(Kind::OwnCopy);
    let changes = ["2", "1"].map(|pin| {
        json!({
            "reference": format!("{UNIT}1"), "pin": pin, "property": "voltage_swing_v", "value": 0.5
        })
    });
    for dry_run in [true, false] {
        let error = kicad
            .edit(&json!({"changes": changes, "dry_run": dry_run}))
            .unwrap_err();
        assert!(error.to_string().contains("pin 1"), "{error}");
    }
    assert_eq!(kicad.changes(), [""; 0]);
}

#[test]
fn a_part_with_its_own_copy_keeps_its_library() {
    // KT-LIVE-4.4: 11.0.0-rc1 would write the name of the copy as the library link.
    let kicad = Fake::new(Kind::OwnCopy);
    let id = format!("{UNIT}1");
    let electrical = |more: Json| {
        let mut change = json!({"reference": id});
        let fields = change.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        json!({ "changes": [change] })
    };
    let last = |tool: &str, args: Json| {
        kicad.tools.call(tool, &args).unwrap();
        kicad.sent.lock().unwrap().pop().unwrap()
    };
    // What does not change the library symbol goes without it.
    for (tool, args) in [
        (
            "edit_symbols",
            json!({"changes": [{"reference": "U1", "value": "new"}]}),
        ),
        (
            "edit_items",
            json!({"document": "schematic", "update": [{"id": id, "locked": "LS_LOCKED"}]}),
        ),
        (
            "edit_electrical_properties",
            electrical(json!({"property": "operating_mode", "value": "fast"})),
        ),
    ] {
        assert!(last(tool, args).message("definition").is_none(), "{tool}");
    }
    let pin = json!({"pin": "2", "property": "rise_time_s", "value": 1e-9});
    let sent = last("edit_electrical_properties", electrical(pin));
    for link in ["definition.id", "lib_id"] {
        assert_eq!(sent.text(&format!("{link}.library_nickname")), "demo");
        assert_eq!(sent.text(&format!("{link}.entry_name")), "BUF2");
    }
}
