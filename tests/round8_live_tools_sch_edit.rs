//! The schematic, sheet and settings tools against a stand-in for KiCad that keeps items per sheet. It
//! undoes a dropped step and lists new sheets; it is no KiCad, so what KiCad makes of an edit is not
//! tested here.
#![cfg(all(unix, feature = "live"))]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{Client, Options};
use serde_json::{Value as Json, json};

fn m(name: &str) -> Message {
    Message::new(name)
}
fn v(x: f64, y: f64) -> Message {
    m("common.types.Vector2")
        .with("x_nm", (x * 1e6).round() as i64)
        .with("y_nm", (y * 1e6).round() as i64)
}
fn path_text(p: &Message) -> String {
    p.messages("path")
        .flat_map(|i| ["/", i.text("value")])
        .collect()
}
fn sheet_path(path: &str, names: &str) -> Message {
    let ids = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|i| m("common.types.KIID").with("value", i));
    m("common.types.SheetPath")
        .with_all("path", ids)
        .with("path_human_readable", names)
}
fn sheet(path: &str, names: &str, file: &str, page: &str) -> Message {
    let name = names
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    m("schematic.types.SheetInstance")
        .with("path", sheet_path(path, names))
        .with("name", name)
        .with("filename", file)
        .with("page_number", page)
}
/// number, name, x, y (library, Y down), way from end to body
type P<'a> = (&'a str, &'a str, f64, f64, &'a str);
fn symbol(reference: &str, value: &str, id: &str, at: [f64; 2], pins: &[P]) -> Message {
    let kids = pins.iter().map(|(n, name, x, y, way)| {
        let pin = m("schematic.types.SchematicPin")
            .with("id.value", format!("{id}-p{n}"))
            .with("number", *n)
            .with("name", *name)
            .with("position", v(*x, *y))
            .with("orientation", *way)
            .with("electrical_type", "EPT_PASSIVE");
        m("schematic.types.SchematicSymbolChild").with("item", pin.pack())
    });
    let field = |name: &str, text: &str| {
        m("schematic.types.SchematicField")
            .with("name", name)
            .with("text.text", text)
            .with("text.position", v(at[0], at[1]))
    };
    m("schematic.types.SchematicSymbolInstance")
        .with("id.value", id)
        .with("position", v(at[0], at[1]))
        .with("transform.orientation", "SSO_0")
        .with("unit.unit", 1)
        .with(
            "definition.type",
            if reference.starts_with('#') {
                "SST_GLOBAL_POWER"
            } else {
                "SST_NORMAL"
            },
        )
        .with("definition.unit_count", 1)
        .with_all("definition.items", kids)
        .with("reference_field", field("Reference", reference))
        .with("value_field", field("Value", value))
        .with("footprint_field", field("Footprint", ""))
        .with("datasheet_field", field("Datasheet", ""))
        .with("description_field", field("Description", ""))
}
/// A two-pin part: pin 1 at the left end, pin 2 at the right one, 5.08 mm from the middle.
fn part(reference: &str, id: &str, x: f64, y: f64) -> Message {
    symbol(
        reference,
        "10k",
        id,
        [x, y],
        &[
            ("1", "~", -5.08, 0.0, "SPO_RIGHT"),
            ("2", "~", 5.08, 0.0, "SPO_LEFT"),
        ],
    )
}
fn wire(id: &str, a: [f64; 2], b: [f64; 2]) -> Message {
    m("schematic.types.SchematicLine")
        .with("id.value", id)
        .with("start", v(a[0], a[1]))
        .with("end", v(b[0], b[1]))
        .with("type", "SLT_WIRE")
}
fn net(name: &str, path: &str, ids: &[&str]) -> Message {
    let ids = ids.iter().map(|i| m("common.types.KIID").with("value", *i));
    let c = m("schematic.types.SchematicNetSheetContents")
        .with("path", sheet_path(path, ""))
        .with_all("items", ids);
    m("schematic.types.SchematicNet")
        .with("name", name)
        .with("sheets", c)
}

#[derive(Clone, Default)]
struct World {
    docs: Vec<Message>,
    top: Vec<Message>,
    items: BTreeMap<String, Vec<Message>>,
    nets: Vec<Message>,
    lib: BTreeMap<String, Message>,
    classes: Vec<Message>,
    folder: String,
    count: usize,
    /// Reads the sheets again after a revert.
    main: Option<PathBuf>,
    refuse_revert: bool,
    log: Vec<Message>,
    before: Option<Box<World>>,
    board_busy: bool,
}
type W = Arc<Mutex<World>>;

fn kot(i: &Message) -> &'static str {
    match i.kind() {
        "SchematicSymbolInstance" => "KOT_SCH_SYMBOL",
        "SchematicLine" => "KOT_SCH_LINE",
        "Junction" => "KOT_SCH_JUNCTION",
        "NoConnectMarker" => "KOT_SCH_NO_CONNECT",
        "LocalLabel" => "KOT_SCH_LABEL",
        "GlobalLabel" => "KOT_SCH_GLOBAL_LABEL",
        "HierarchicalLabel" => "KOT_SCH_HIER_LABEL",
        "SheetSymbol" => "KOT_SCH_SHEET",
        _ => "?",
    }
}
fn add_child(tree: &mut [Message], parent: &str, new: &Message) -> bool {
    for s in tree {
        if path_text(s.message("path").unwrap()) == parent {
            s.push("children", new.clone());
            return true;
        }
        let mut kids: Vec<_> = s.messages("children").cloned().collect();
        if add_child(&mut kids, parent, new) {
            s.clear("children");
            for k in kids {
                s.push("children", k);
            }
            return true;
        }
    }
    false
}
fn answer(w: &mut World, c: &Message) -> Result<Message, &'static str> {
    w.log.push(c.clone());
    let on = c
        .has_field("header")
        .then(|| c.message("header.document.sheet_path").map(path_text))
        .flatten()
        .unwrap_or_default();
    Ok(match c.kind() {
        "GetVersion" => m("common.commands.GetVersionResponse").with("version.major", 11),
        "GetOpenDocuments" => {
            let kind = c.enumeration("type");
            if w.board_busy && kind == "DOCTYPE_PCB" {
                return Err("AS_BAD_REQUEST");
            }
            m("common.commands.GetOpenDocumentsResponse").with_all(
                "documents",
                w.docs
                    .iter()
                    .filter(|d| d.enumeration("type") == kind)
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        }
        "GetSchematicHierarchy" => m("schematic.commands.SchematicHierarchyResponse")
            .with_all("top_level_sheets", w.top.clone()),
        "GetSchematicNetlist" => {
            m("schematic.commands.SchematicNetlistResponse").with_all("nets", w.nets.clone())
        }
        "GetItems" => {
            let types = c.enums("types");
            let all = w
                .items
                .iter()
                .filter(|(p, _)| on.is_empty() || **p == on)
                .flat_map(|(_, i)| i);
            m("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all(
                    "items",
                    all.filter(|i| types.is_empty() || types.iter().any(|t| t == kot(i)))
                        .map(Message::pack)
                        .collect::<Vec<_>>(),
                )
        }
        "GetItemsById" => {
            let ids: Vec<_> = c
                .messages("items")
                .map(|i| i.text("value").to_owned())
                .collect();
            m("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all(
                    "items",
                    w.items
                        .values()
                        .flatten()
                        .filter(|i| ids.iter().any(|d| d == i.text("id.value")))
                        .map(Message::pack)
                        .collect::<Vec<_>>(),
                )
        }
        "CreateItems" => {
            let mut out = vec![];
            for i in c.messages("items") {
                let mut i = i.unpack().unwrap();
                if i.text("id.value").is_empty() {
                    w.count += 1;
                    i.set("id.value", format!("new-{}", w.count));
                }
                if i.kind() == "SheetSymbol" {
                    let s = sheet(
                        &format!("{on}/{}", i.text("id.value")),
                        &format!("/{}/", i.text("name_field.text.text")),
                        i.text("filename_field.text.text"),
                        "9",
                    );
                    add_child(&mut w.top, &on, &s);
                }
                w.items.entry(on.clone()).or_default().push(i.clone());
                out.push(
                    m("common.commands.ItemCreationResult")
                        .with("status.code", "ISC_OK")
                        .with("item", i.pack()),
                );
            }
            m("common.commands.CreateItemsResponse")
                .with("status", "IRS_OK")
                .with_all("created_items", out)
        }
        "UpdateItems" => {
            let out: Vec<_> = c
                .messages("items")
                .map(|i| {
                    m("common.commands.ItemUpdateResult")
                        .with("status.code", "ISC_OK")
                        .with("item", i.clone())
                })
                .collect();
            m("common.commands.UpdateItemsResponse")
                .with("status", "IRS_OK")
                .with_all("updated_items", out)
        }
        "DeleteItems" => {
            let ids: Vec<_> = c
                .messages("item_ids")
                .map(|i| i.text("value").to_owned())
                .collect();
            for l in w.items.values_mut() {
                l.retain(|i| !ids.iter().any(|d| d == i.text("id.value")));
            }
            m("common.commands.DeleteItemsResponse")
                .with("status", "IRS_OK")
                .with_all(
                    "deleted_items",
                    ids.iter()
                        .map(|i| {
                            m("common.commands.ItemDeletionResult")
                                .with("status", "IDS_OK")
                                .with("id.value", i.as_str())
                        })
                        .collect::<Vec<_>>(),
                )
        }
        "PlaceSymbolFromLibrary" => {
            let id = format!(
                "{}:{}",
                c.text("lib_id.library_nickname"),
                c.text("lib_id.entry_name")
            );
            let Some(s) = w.lib.get(&id) else {
                return Err("AS_BAD_REQUEST");
            };
            let mut s = s.clone();
            s.set("position", c.message("position").unwrap().clone())
                .set("transform.orientation", c.enumeration("orientation"))
                .set("unit.unit", c.int("unit.unit"));
            m("common.commands.ItemCreationResult")
                .with("status.code", "ISC_OK")
                .with("item", s.pack())
        }
        "GetLibraryItems" => {
            let lib = c
                .texts("nickname")
                .first()
                .map(ToString::to_string)
                .unwrap_or_default();
            m("common.commands.LibraryItemsResponse").with_all(
                "items",
                w.lib
                    .keys()
                    .filter_map(|k| k.strip_prefix(&format!("{lib}:")))
                    .map(|n| {
                        m("common.types.LibraryIdentifier")
                            .with("library_nickname", lib.as_str())
                            .with("entry_name", n)
                    })
                    .collect::<Vec<_>>(),
            )
        }
        "BeginCommit" => {
            let b = Box::new(World {
                before: None,
                log: vec![],
                ..w.clone()
            });
            w.before = Some(b);
            m("common.commands.BeginCommitResponse").with("id.value", "step")
        }
        "EndCommit" => {
            if c.enumeration("action") == "CMA_DROP"
                && let Some(b) = w.before.take()
            {
                w.top = b.top;
                w.items = b.items;
            }
            m("common.commands.EndCommitResponse")
        }
        "GetDocumentModifiedState" => {
            m("common.commands.GetDocumentModifiedStateResponse").with("state", "DMS_UNMODIFIED")
        }
        "RevertDocument" => {
            if w.refuse_revert {
                return Err("AS_BAD_REQUEST");
            }
            if let Some(main) = &w.main {
                let now = std::fs::read_to_string(main).unwrap().replace("\r\n", "\n");
                if let Some(i) = now.match_indices("(sheet\n").nth(1).map(|x| x.0)
                    && let Some(u) = now[i..]
                        .split("(uuid \"")
                        .nth(1)
                        .and_then(|t| t.split('"').next())
                {
                    let new = sheet(&format!("/r/{u}"), "/New/", "x", "9");
                    add_child(&mut w.top, "/r", &new);
                }
            }
            m("google.protobuf.Empty")
        }
        "GetNetClasses" => {
            m("common.commands.NetClassesResponse").with_all("net_classes", w.classes.clone())
        }
        "SetNetClasses" => {
            w.classes = c.messages("net_classes").cloned().collect();
            m("google.protobuf.Empty")
        }
        "GetNetClassAssignments" => m("common.commands.NetClassAssignmentsResponse").with(
            "assignments",
            m("common.project.NetClassAssignment")
                .with("net", "D+")
                .with("netclasses", "USB"),
        ),
        "GetTitleBlockInfo" => m("common.types.TitleBlockInfo"),
        "GetPageSettings" => m("common.types.PageSettings"),
        "GetVariants" => m("common.commands.VariantsResponse").with(
            "variants",
            m("common.types.DesignVariant").with("name", "A"),
        ),
        "GetCurrentVariant" => m("common.commands.CurrentVariantResponse"),
        "GetBoardDesignRules" => m("board.commands.BoardDesignRulesResponse"),
        "GetBoardOrigin" => v(0.0, 0.0),
        "LoadAllLibraries" => return Err("AS_UNIMPLEMENTED"),
        _ => m("google.protobuf.Empty"),
    })
}
fn serve(mut s: UnixStream, w: &W) {
    let mut hello = [0; 8];
    if s.read_exact(&mut hello).is_err() {
        return;
    }
    s.write_all(b"\0SP\0\0\x31\0\0").unwrap();
    let mut head = [0; 9];
    while s.read_exact(&mut head).is_ok() {
        let mut body = vec![0; u64::from_be_bytes(head[1..].try_into().unwrap()) as usize];
        s.read_exact(&mut body).unwrap();
        let request = Message::decode("common.ApiRequest", &body[4..]).unwrap();
        let command = request
            .message("message")
            .and_then(Message::unpack)
            .unwrap();
        let mut reply = m("common.ApiResponse").with("header.kicad_token", "token");
        match answer(&mut w.lock().unwrap(), &command) {
            Ok(a) => {
                reply.set("status.status", "AS_OK").set("message", a.pack());
            }
            Err(e) => {
                reply.set("status.status", e).set(
                    "status.error_message",
                    format!("stand-in: {}", command.kind()),
                );
            }
        }
        let reply = reply.encode();
        let mut out = vec![1];
        out.extend_from_slice(&(reply.len() as u64 + 4).to_be_bytes());
        out.extend_from_slice(&body[..4]);
        out.extend_from_slice(&reply);
        let _ = s.write_all(&out);
    }
}
fn kicad(mut world: World) -> (Toolbox, W) {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    if world.docs.is_empty() {
        world.docs.push(
            m("common.types.DocumentSpecifier")
                .with("type", "DOCTYPE_SCHEMATIC")
                .with("project.name", "p")
                .with("project.path", world.folder.as_str()),
        );
    }
    let path = std::env::temp_dir().join(format!(
        "round8-lts-{}-{}.sock",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let w = Arc::new(Mutex::new(world));
    let l = w.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let l = l.clone();
            std::thread::spawn(move || serve(s.unwrap(), &l));
        }
    });
    let options = Options {
        timeout: Duration::from_secs(5),
        busy_wait: Duration::from_millis(50),
        ..Options::default()
    };
    (Toolbox::new(vec![Client::open(&path, options).unwrap()]), w)
}
fn one_sheet(items: Vec<Message>, nets: Vec<Message>) -> World {
    World {
        top: vec![sheet("/r", "/", "p.kicad_sch", "1")],
        items: BTreeMap::from([("/r".to_owned(), items)]),
        nets,
        folder: "/nonexistent/p".into(),
        ..World::default()
    }
}
fn created(w: &W) -> Vec<Message> {
    let w = w.lock().unwrap();
    w.log
        .iter()
        .filter(|c| c.kind() == "CreateItems")
        .flat_map(|c| {
            c.messages("items")
                .map(|i| i.unpack().unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}
fn updated(w: &W) -> Vec<Message> {
    let w = w.lock().unwrap();
    w.log
        .iter()
        .filter(|c| c.kind() == "UpdateItems")
        .flat_map(|c| {
            c.messages("items")
                .map(|i| i.unpack().unwrap())
                .collect::<Vec<_>>()
        })
        .collect()
}
fn show(items: &[Message]) -> Vec<String> {
    items
        .iter()
        .map(|i| {
            let p = |f: &str| {
                i.message(f)
                    .map(|p| (p.int("x_nm") as f64 / 1e6, p.int("y_nm") as f64 / 1e6))
                    .unwrap_or_default()
            };
            match i.kind() {
                "SchematicLine" => format!("wire {:?} {:?}", p("start"), p("end")),
                "SchematicSymbolInstance" => format!(
                    "symbol {} {:?} {}",
                    i.text("reference_field.text.text"),
                    p("position"),
                    i.enumeration("transform.orientation")
                ),
                "SheetSymbol" => format!(
                    "sheet {:?} {:?} pins {:?}",
                    i.text("name_field.text.text"),
                    i.text("filename_field.text.text"),
                    i.messages("pins")
                        .map(|p| p.text("text.text").to_owned())
                        .collect::<Vec<_>>()
                ),
                k if i.has_field("text.text") => {
                    format!("{k} {} {:?}", i.text("text.text"), p("position"))
                }
                k => format!("{k} {:?}", p("position")),
            }
        })
        .collect()
}
/// Whether a command was sent.
fn has(w: &W, kind: &str) -> bool {
    w.lock().unwrap().log.iter().any(|c| c.kind() == kind)
}

fn text(r: &Result<Json, kicad_tools::live::ApiError>) -> String {
    r.as_ref().map_or_else(ToString::to_string, Json::to_string)
}
fn root(children: Vec<Message>) -> Message {
    sheet("/r", "/", "p.kicad_sch", "1").with_all("children", children)
}

// ---- edit_symbols and place_symbols

fn library() -> World {
    let mut w = one_sheet(
        vec![
            part("R1", "r1", 50.8, 50.8),
            part("R2", "r2", 50.8, 60.96),
            part("R3", "r3", 50.8, 70.0),
        ],
        vec![],
    );
    w.lib.insert("Device:R".into(), part("R?", "lib", 0.0, 0.0));
    w.lib.insert(
        "X:U".into(),
        symbol(
            "U?",
            "U",
            "lib",
            [0.0, 0.0],
            &[
                ("1", "A", -5.08, 0.0, "SPO_RIGHT"),
                ("2", "B", -5.08, 0.0, "SPO_RIGHT"),
            ],
        ),
    );
    w
}
/// KT-TOOLS-4.2, KT-TOOLS-4.5
#[test]
fn no_reference_is_given_twice() {
    let edit = |changes: Json| {
        let (k, w) = kicad(library());
        let r = k.call("edit_symbols", &json!({"changes": changes}));
        (
            r,
            updated(&w)
                .iter()
                .map(|s| s.text("reference_field.text.text").to_owned())
                .collect::<Vec<_>>(),
        )
    };
    for wrong in [
        json!([{"reference": "R1", "new_reference": "R9"}, {"reference": "R2", "new_reference": "R9"}]),
        json!([{"reference": "R1", "new_reference": "R3"}]),
        json!([{"reference": "R1", "fields": {"Reference": "R9"}}]),
        json!([{"reference": "R1", "new_reference": ""}]),
        json!([{"reference": "R1", "new_reference": "R 9"}]),
        json!([{"reference": "R1", "Value": "4k7"}]),
    ] {
        let (r, sent) = edit(wrong.clone());
        assert!(r.is_err() && sent.is_empty(), "{wrong}: {}", text(&r));
    }
    let (r, sent) = edit(
        json!([{"reference": "R1", "new_reference": "R2"}, {"reference": "R2", "new_reference": "R1"}]),
    );
    assert!(r.is_ok() && sent == ["R2", "R1"], "{} {sent:?}", text(&r));

    let place = |symbols: Json| {
        kicad(library())
            .0
            .call("place_symbols", &json!({"symbols": symbols}))
    };
    let one = |more: Json| {
        let mut one = json!({"library_id": "Device:R", "x": 10.16, "y": 10.16});
        one.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        one
    };
    assert!(place(json!([one(json!({"fields": {"Reference": "R1"}}))])).is_err());
    let out = place(json!([one(json!({})), one(json!({"reference": "R4"}))])).unwrap();
    assert_eq!(
        (
            &out["placed"][0]["reference"],
            &out["placed"][1]["reference"]
        ),
        (&json!("R5"), &json!("R4"))
    );
}
/// KT-TOOLS-4.5: parts without a number are not one part.
#[test]
fn parts_without_a_number_are_changed_one_by_one() {
    let (k, w) = kicad(one_sheet(
        vec![part("R?", "a", 50.8, 50.8), part("R?", "b", 50.8, 60.96)],
        vec![],
    ));
    k.call(
        "edit_symbols",
        &json!({"changes": [{"reference": "a", "new_reference": "R1", "value": "1k"}]}),
    )
    .unwrap();
    let sent = updated(&w);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (
            sent[0].text("id.value"),
            sent[0].text("reference_field.text.text")
        ),
        ("a", "R1")
    );
}
/// KT-TOOLS-4.5: a sheet file used twice has one drawing.
#[test]
fn a_symbol_on_a_sheet_used_twice_moves_once() {
    let mut w = one_sheet(vec![], vec![]);
    w.top = vec![root(vec![
        sheet("/r/a", "/A/", "ch.kicad_sch", "2"),
        sheet("/r/b", "/B/", "ch.kicad_sch", "3"),
    ])];
    let one = |r: &str, id: &str, unit: i32| {
        symbol(
            r,
            "LM358",
            id,
            [50.8, 50.8 * f64::from(unit)],
            &[("1", "~", 0.0, 0.0, "SPO_LEFT")],
        )
        .with("unit.unit", unit)
    };
    let two = |r: &str| vec![one(r, "u-a", 1), one(r, "u-b", 2)];
    w.items = BTreeMap::from([
        ("/r/a".to_owned(), two("U1")),
        ("/r/b".to_owned(), two("U101")),
    ]);
    let edit = |change: Json| {
        let (k, w) = kicad(w.clone());
        let r = k.call("edit_symbols", &json!({"changes": [change]}));
        let place = |s: &Message| {
            (
                s.text("id.value").to_owned(),
                s.int("position.x_nm"),
                s.text("value_field.text.text").to_owned(),
            )
        };
        (r, updated(&w).iter().map(place).collect::<Vec<_>>())
    };
    assert!(
        edit(json!({"reference": "U1", "x": 60.96})).0.is_err(),
        "two units"
    );
    let (r, sent) = edit(json!({"reference": "u-a", "x": 60.96}));
    assert_eq!(sent, [("u-a".to_owned(), 60_960_000, "LM358".to_owned())]);
    assert_eq!(r.unwrap()["moved_on_sheets_too"], json!(["/B/"]));
    // What goes out for the other place does not move it back.
    let (_, sent) = edit(json!({"reference": "u-a", "x": 60.96, "value": "TL072"}));
    assert!(
        sent.len() == 4
            && sent
                .iter()
                .all(|s| (s.0 == "u-a") == (s.1 == 60_960_000) && s.2 == "TL072"),
        "{sent:?}"
    );
}
/// KT-TOOLS-4.5
#[test]
fn a_symbol_turns_by_quarters_with_its_fields() {
    let place = |s: &Message| {
        (
            s.int("reference_field.text.position.x_nm"),
            s.int("reference_field.text.position.y_nm"),
        )
    };
    let edit = |mirror: bool, change: Json| {
        let mut w = library();
        let r1 = &mut w.items.get_mut("/r").unwrap()[0];
        r1.set("reference_field.text.position", v(53.34, 50.8))
            .set("transform.mirror_x", mirror);
        let (k, w) = kicad(w);
        k.call("edit_symbols", &json!({"changes": [change]}))
            .map(|_| updated(&w)[0].clone())
    };
    let up = edit(false, json!({"reference": "R1", "angle": 90})).unwrap();
    assert_eq!(
        (up.enumeration("transform.orientation").as_str(), place(&up)),
        ("SSO_90", (50_800_000, 48_260_000))
    );
    let down = edit(true, json!({"reference": "R1", "angle": 90, "dx": 2.54})).unwrap();
    assert_eq!(place(&down), (53_340_000, 53_340_000));
    for angle in [json!(90.9), json!(-1e9), json!(45)] {
        assert!(
            edit(false, json!({"reference": "R1", "angle": angle})).is_err(),
            "{angle}"
        );
        let one = json!({"library_id": "Device:R", "x": 10.16, "y": 10.16, "angle": angle});
        assert!(
            kicad(library())
                .0
                .call("place_symbols", &json!({"symbols": [one]}))
                .is_err(),
            "{angle}"
        );
    }
}
/// KT-LIMIT-1.3
#[test]
fn numbers_out_of_range_are_errors() {
    for (tool, args) in [
        (
            "edit_symbols",
            json!({"changes": [{"reference": "R1", "x": 1e300}]}),
        ),
        (
            "edit_symbols",
            json!({"changes": [{"reference": "R1", "dx": 2140}]}),
        ),
        (
            "place_symbols",
            json!({"symbols": [{"library_id": "Device:R", "x": 1e300, "y": 0}]}),
        ),
        (
            "place_symbols",
            json!({"symbols": [{"library_id": "Device:R", "x": 1, "y": 0, "unit": 5e9}]}),
        ),
        (
            "place_symbols",
            json!({"symbols": [{"library_id": "Device:R", "x": 1, "y": 0, "unit": 1.9}]}),
        ),
        (
            "connect_pins",
            json!({"connections": [{"reference": "R1", "pin": "1", "net": "A"}], "stub": 1e300}),
        ),
        (
            "connect_pins",
            json!({"wires": [{"from": {"x": -1e300, "y": 0}, "to": {"x": 1e300, "y": 0}}]}),
        ),
    ] {
        let mut w = library();
        w.docs = docs(&["DOCTYPE_SCHEMATIC"]);
        let (k, w) = kicad(w);
        let r = catch_unwind(AssertUnwindSafe(|| k.call(tool, &args)));
        assert!(matches!(r, Ok(Err(_))), "{tool} {args}");
        assert!(
            created(&w).is_empty() && updated(&w).is_empty() && !has(&w, "SetNetClasses"),
            "{tool}"
        );
    }
}

// ---- connect_pins

fn connect(w: World, args: &Json) -> (Result<Json, kicad_tools::live::ApiError>, Vec<String>) {
    let (k, w) = kicad(w);
    let r = k.call("connect_pins", args);
    (r, show(&created(&w)))
}
/// KT-TOOLS-4.4
#[test]
fn one_call_does_not_join_two_nets() {
    let w = || {
        one_sheet(
            vec![
                part("R1", "r1", 50.8, 50.8),
                part("R2", "r2", 71.12, 50.8),
                wire("w", [55.88, 50.8], [66.04, 50.8]),
            ],
            vec![net("Net-(R1-Pad2)", "/r", &["r1-p2", "r2-p1"])],
        )
    };
    let on = |part: &str, pin: &str, net: &str| json!({"reference": part, "pin": pin, "net": net});
    for wrong in [
        json!({"connections": [on("R1", "1", "A"), on("R1", "1", "B")]}),
        json!({"connections": [on("R1", "1", "A"), {"reference": "R1", "pin": "1", "no_connect": true}]}),
        json!({"connections": [on("R1", "2", "A"), on("R2", "1", "B")]}),
        json!({"connections": [on("R1", "1", "A"), on("R2", "2", "B")], "wires": [{"from": {"reference": "R1", "pin": "1"}, "to": {"reference": "R2", "pin": "2"}}]}),
        json!({"connections": [on("R1", "1", " ")]}),
        json!({"connections": [{"reference": "R1", "pin": "1", "net": "A", "kind": "Global"}]}),
        json!({"wires": [{"from": {"reference": "R1", "pin": "2"}, "to": {"x": 55.88, "y": 50.8}}]}),
        json!({}),
        json!({"connections": []}),
    ] {
        let (r, made) = connect(w(), &wrong);
        assert!(
            r.is_err() && made.is_empty(),
            "{wrong}: {} {made:?}",
            text(&r)
        );
    }
    let (r, made) = connect(
        w(),
        &json!({"connections": [on("R1", "2", "A"), on("R2", "1", "A")]}),
    );
    assert_eq!(
        (r.unwrap()["already_connected"].clone(), made.len()),
        (json!(["R2.1"]), 1),
        "{made:?}"
    );
}
/// KT-TOOLS-4.3
#[test]
fn pins_on_each_other_get_one_net() {
    let place = |more: Json| {
        let mut one = json!({"library_id": "X:U", "x": 50.8, "y": 50.8});
        one.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let (k, w) = kicad(library());
        let r = k.call("place_symbols", &json!({"symbols": [one]}));
        (r, created(&w).len())
    };
    assert!(
        place(json!({"connect": {"1": "GND", "2": "VCC"}}))
            .0
            .is_err()
    );
    assert!(
        place(json!({"connect": {"1": "GND"}, "no_connect": ["2"]}))
            .0
            .is_err()
    );
    let (r, made) = place(json!({"connect": {"1": "GND", "2": "GND"}}));
    assert_eq!((r.is_ok(), made), (true, 2));
}
/// KT-TOOLS-4.4
#[test]
fn a_local_net_is_not_the_global_one() {
    let w = |name: &str| {
        let mut w = one_sheet(vec![], vec![net(name, "/r/s", &["r1-p2", "r2-p1"])]);
        w.top = vec![root(vec![sheet("/r/s", "/Sub/", "s.kicad_sch", "2")])];
        w.items.insert(
            "/r/s".into(),
            vec![part("R1", "r1", 50.8, 50.8), part("R2", "r2", 71.12, 50.8)],
        );
        w
    };
    let ask = |now: &str, kind: Option<&str>| {
        let mut one = json!({"reference": "R1", "pin": "2", "net": "VBUS"});
        if let Some(kind) = kind {
            one["kind"] = json!(kind);
        }
        let (r, made) = connect(w(now), &json!({"connections": [one]}));
        assert!(made.is_empty(), "{made:?}");
        r.is_ok_and(|r| r["already_connected"] == json!(["R1.2"]))
    };
    // The net the pin is on, the kind of label, and whether that is the net.
    for (now, kind, same) in [
        ("/Sub/VBUS", Some("local"), true),
        ("/Sub/VBUS", None, true),
        ("/VBUS", Some("hierarchical"), true),
        ("VBUS", Some("global"), true),
        ("/Sub/VBUS", Some("global"), false),
        ("/Sub/VBUS", Some("power"), false),
        ("/Other/VBUS", Some("local"), false),
        ("/Sub/USB_VBUS", None, false),
    ] {
        assert_eq!(ask(now, kind), same, "{now} {kind:?}");
    }
    let mut powered = w("/Sub/VBUS");
    powered.lib.insert(
        "power:VBUS".into(),
        symbol(
            "#PWR?",
            "VBUS",
            "lib",
            [0.0, 0.0],
            &[("1", "~", 0.0, 0.0, "SPO_UP")],
        ),
    );
    let (r, _) = connect(
        powered,
        &json!({"connections": [{"reference": "R1", "pin": "2", "net": "VBUS"}]}),
    );
    assert!(r.is_err(), "the power symbol's net is global");
}
/// KT-TOOLS-4.4
#[test]
fn a_wire_over_a_pin_is_said() {
    let w = one_sheet(
        vec![
            part("R1", "r1", 50.8, 50.8),
            symbol(
                "TP1",
                "TP",
                "tp",
                [60.96, 50.8],
                &[("1", "~", 0.0, 0.0, "SPO_DOWN")],
            ),
        ],
        vec![],
    );
    let to = |x: f64| json!({"wires": [{"from": {"reference": "R1", "pin": "2"}, "to": {"x": x, "y": 50.8}}]});
    assert_eq!(
        connect(w.clone(), &to(71.12)).0.unwrap()["wires_over_pins"],
        json!(["TP1.1"])
    );
    assert_eq!(
        connect(w, &to(60.96)).0.unwrap()["wires_over_pins"],
        Json::Null
    );
}
#[test]
fn nets_of_parts_without_numbers() {
    let count = |a: &str, b: &str| {
        let w = one_sheet(
            vec![part(a, "r1", 50.8, 50.8), part(b, "r2", 71.12, 50.8)],
            vec![net("/A", "/r", &["r1-p1", "r2-p1"])],
        );
        kicad(w)
            .0
            .call("list_schematic_nets", &json!({"max_pins": 1}))
            .unwrap()["total"]
            .clone()
    };
    assert_eq!(count("R?", "R?"), 0);
    // Two units with the pin they share.
    assert_eq!(count("U1", "U1"), 1);
}
/// KT-TOOLS-4.12
#[test]
fn what_is_switched_off_leaves_the_other_defaults() {
    let update = |args: Json| {
        let mut w = one_sheet(vec![], vec![]);
        w.docs = docs(&["DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"]);
        let (k, w) = kicad(w);
        // The stand-in does not answer with a report.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            k.call("update_schematic_from_pcb", &args)
        }));
        let w = w.lock().unwrap();
        let sent = w
            .log
            .iter()
            .find(|c| c.kind() == "UpdateSchematicFromBoard");
        sent.map(|c| {
            (
                c.enumeration("settings.reference_mode") == "BARM_UPDATE_REFERENCES",
                c.flag("settings.update_values"),
                c.flag("settings.update_net_names"),
            )
        })
    };
    assert_eq!(update(json!({})), Some((true, true, false)));
    assert_eq!(
        update(json!({"references": false})),
        Some((false, true, false))
    );
    assert_eq!(
        update(json!({"net_names": true})),
        Some((false, false, true))
    );
    let none =
        json!({"references": false, "values": false, "footprints": false, "attributes": false});
    assert_eq!(update(none), None);
}

// ---- Settings

fn docs(kinds: &[&str]) -> Vec<Message> {
    kinds
        .iter()
        .enumerate()
        .map(|(i, k)| {
            m("common.types.DocumentSpecifier")
                .with("type", *k)
                .with("project.name", "p")
                .with("project.path", "/nonexistent/p")
                .with(
                    "board_filename",
                    if *k == "DOCTYPE_PCB" {
                        format!("b{i}.kicad_pcb")
                    } else {
                        String::new()
                    },
                )
        })
        .collect()
}
