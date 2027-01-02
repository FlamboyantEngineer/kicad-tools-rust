//! The schematic, sheet and settings tools against a stand-in for KiCad that keeps items per sheet. It
//! undoes a dropped step and lists new sheets; it is no KiCad, so what KiCad makes of an edit is not
//! tested here.
#![cfg(all(unix, feature = "live-tools"))]

mod live_server;
mod scratch;

use live_server::Answer;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kicad_tools::edit::{TextChange, TextConflict};
use kicad_tools::live::ops::{
    self, Connections, CopyOptions, Direction, LabelKind, LayoutOptions, LayoutProblem,
    LayoutProblemKind, NetMark, NetStyle, NewSheet, NewSymbol, PinName, PinNet, Step, WireEnd,
};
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
fn label(kind: &str, id: &str, text: &str, at: [f64; 2]) -> Message {
    m(&format!("schematic.types.{kind}"))
        .with("id.value", id)
        .with("position", v(at[0], at[1]))
        .with("text.text", text)
        .with("spin_style", "SLSS_RIGHT")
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
    version: &'static str,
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
    refuse_drop: bool,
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
        "SchematicText" => "KOT_SCH_TEXT",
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
        "GetVersion" => m("common.commands.GetVersionResponse")
            .with("version.major", 11)
            .with("version.full_version", w.version),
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
            if w.refuse_drop && c.enumeration("action") == "CMA_DROP" {
                return Err("AS_BUSY");
            }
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

struct Running {
    tools: Toolbox,
    _root: scratch::Project,
}

impl std::ops::Deref for Running {
    type Target = Toolbox;

    fn deref(&self) -> &Toolbox {
        &self.tools
    }
}

fn kicad(mut world: World) -> (Running, W) {
    if world.docs.is_empty() {
        world.docs.push(
            m("common.types.DocumentSpecifier")
                .with("type", "DOCTYPE_SCHEMATIC")
                .with("project.name", "p")
                .with("project.path", world.folder.as_str()),
        );
    }
    let root = scratch::Project::new("schematic");
    let path = root.join("api");
    let w = Arc::new(Mutex::new(world));
    let shared = w.clone();
    live_server::start(&path, move |_, command| {
        match answer(&mut shared.lock().unwrap(), command) {
            Ok(reply) => Answer::Give(reply),
            Err(status) => Answer::Status(status, Some(format!("stand-in: {}", command.kind()))),
        }
    });
    let options = Options {
        timeout: Duration::from_secs(5),
        busy_wait: Duration::from_millis(50),
        ..Options::default()
    };
    let tools = Toolbox::new(vec![Client::open(&path, options).unwrap()]);
    (Running { tools, _root: root }, w)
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

// ---- the same from a program

/// KT-OPS-3.1 to 3.4
#[test]
fn a_program_edits_the_schematic_without_tools() {
    let mut world = beside(part("U1", "u1", 50.8, 50.8), vec![]);
    let resistor = part("R?", "lib", 0.0, 0.0);
    world.lib.insert("Device:R".into(), resistor);
    let (k, w) = kicad(world);
    let schematic = k.schematic().unwrap();
    let step = Step {
        title: Some("Mine"),
        dry_run: false,
    };
    let mm = |x: i64, y: i64| [x * 1_270_000, y * 1_270_000];

    let mut resistor = NewSymbol::new("Device:R", mm(100, 40));
    resistor.fields.push(("Value", "1k"));
    resistor.connect.push(("1", "VCC"));
    let done = ops::place_symbols(&schematic, &[resistor], &NetStyle::default(), &step).unwrap();
    assert_eq!((done.applied, done.created), (true, 2));
    assert_eq!(done.placed[0].reference, "R3");
    let first = &done.placed[0].pins[0];
    assert_eq!((&*first.number, first.away), ("1", Direction::Left));

    let pin = |reference, pin| PinName { reference, pin };
    let net = PinNet::Net {
        name: "OUT",
        mark: Some(NetMark::Label(LabelKind::Global)),
    };
    let connections = Connections {
        pins: vec![(pin("R3", "2"), net)],
        wires: vec![[WireEnd::Pin(pin("R1", "2")), WireEnd::At(mm(80, 60))]],
        ..Connections::default()
    };
    let done = ops::connect_pins(&schematic, &connections, &step).unwrap();
    let kinds: Vec<_> = done.created.iter().map(Message::kind).collect();
    assert_eq!(kinds, ["GlobalLabel", "SchematicLine", "SchematicLine"]);

    let new = |name, file| NewSheet {
        name,
        file,
        at: mm(100, 100),
    };
    let look = Step {
        dry_run: true,
        ..step
    };
    let one = new("One", "one.kicad_sch");
    let plan = ops::move_to_sheet(&schematic, &["U1"], &one, &look).unwrap();
    assert!(!plan.applied && plan.sheet.is_none());
    let moved = ops::move_to_sheet(&schematic, &["U1"], &one, &step).unwrap();
    assert!(moved.applied && moved.not_compared.is_none());
    assert_eq!(
        (plan.items, &plan.sheet_pins),
        (moved.items, &moved.sheet_pins)
    );

    let options = CopyOptions {
        reference_offset: Some(100),
        ..CopyOptions::default()
    };
    let two = new("Two", "two.kicad_sch");
    let copied = ops::copy_sheet(&schematic, "One", &two, &options, &step).unwrap();
    assert_eq!(copied.references["U1"], "U101");
    assert_eq!(copied.items, moved.items);
    let titles = |w: &W| -> Vec<_> {
        let w = w.lock().unwrap();
        let ends = w.log.iter().filter(|c| c.kind() == "EndCommit");
        ends.map(|c| c.text("message").to_owned()).collect()
    };
    assert_eq!(titles(&w).iter().filter(|t| *t == "Mine").count(), 4);
}

// ---- check_schematic_layout

/// KT-TOOLS-4.8, KT-OPS-3.6
#[test]
fn every_layout_problem_has_a_code() {
    let world = || {
        let boxed = |reference: &str, id: &str, at: [f64; 2]| {
            let line = m("schematic.types.SchematicGraphicShape")
                .with("shape.rectangle.top_left", v(-2.54, -2.54))
                .with("shape.rectangle.bottom_right", v(2.54, 2.54));
            let child = m("schematic.types.SchematicSymbolChild").with("item", line.pack());
            let mut symbol = part(reference, id, at[0], at[1]);
            symbol.push("definition.items", child);
            symbol
        };
        let text = |id: &str, at: [f64; 2]| {
            label("LocalLabel", id, "NET", at).with("text.attributes.size", v(1.27, 1.27))
        };
        let items = vec![
            boxed("R1", "r1", [50.8, 50.8]),
            boxed("R2", "r2", [52.07, 50.8]),
            boxed("R3", "r3", [101.6, 50.8]),
            wire("w", [91.44, 50.8], [111.76, 50.8]),
            text("l1", [101.6, 49.53]),
            text("l2", [152.4, 50.8]),
            text("l3", [152.4, 50.8]),
            text("l4", [177.9, 50.8]),
        ];
        one_sheet(items, vec![])
    };
    let expected = [
        ("symbol-on-symbol", "symbols or sheets lie on each other"),
        ("wire-through-symbol", "a wire goes through a symbol"),
        ("label-on-symbol", "a label lies on a symbol or sheet"),
        ("label-on-label", "labels lie on each other"),
        ("off-grid", "off the grid"),
    ];
    let (k, _) = kicad(world());
    let done = k.call("check_schematic_layout", &json!({})).unwrap();
    let rows = done["problems"].as_array().unwrap();
    let rows = rows
        .iter()
        .map(|p| (p["code"].as_str(), p["problem"].as_str()));
    let rows: Vec<_> = rows.map(|(c, p)| (c.unwrap(), p.unwrap())).collect();
    assert_eq!(rows, expected);

    let schematic = k.schematic().unwrap();
    let options = LayoutOptions {
        grid: 100_000,
        ..LayoutOptions::default()
    };
    let found = ops::layout_problems(&schematic, &options).unwrap();
    let off = |p: &&LayoutProblem| p.kind == LayoutProblemKind::OffGrid;
    assert_eq!(found.iter().filter(off).count(), 3);
    assert_eq!(found[0].sheet, "/");
}

/// KT-TOOLS-4.8, KT-OPS-3.6
#[test]
fn labels_of_every_kind_are_looked_over() {
    use LayoutProblemKind::{LabelOnLabel, LabelOnSymbol, OffGrid};
    let part = |id: &str, at: [f64; 2]| {
        let line = m("schematic.types.SchematicGraphicShape")
            .with("shape.rectangle.top_left", v(-2.54, -2.54))
            .with("shape.rectangle.bottom_right", v(2.54, 2.54));
        let child = m("schematic.types.SchematicSymbolChild").with("item", line.pack());
        let mut symbol = part("R1", id, at[0], at[1]);
        symbol.push("definition.items", child);
        symbol
    };
    let size = |label: Message| label.with("text.attributes.size", v(1.27, 1.27));
    for kind in ["LocalLabel", "GlobalLabel", "HierarchicalLabel"] {
        let new = |id: &str, at| size(label(kind, id, "NET", at));
        let items = vec![
            part("r1", [50.8, 50.8]),
            new("on-part", [50.8, 50.8]),
            // On pins beside each other.
            new("first", [101.6, 50.8]),
            new("second", [101.6, 53.34]),
            new("below", [152.4, 50.8]),
            size(label("LocalLabel", "above", "OTHER", [152.4, 50.8])),
            new("loose", [177.9, 50.8]),
            // It goes away from the part at its right.
            new("left", [45.72, 50.8]).with("spin_style", "SLSS_LEFT"),
        ];
        let (k, _) = kicad(one_sheet(items, vec![]));
        let schematic = k.schematic().unwrap();
        let mut found: Vec<_> = ops::layout_problems(&schematic, &LayoutOptions::default())
            .unwrap()
            .into_iter()
            .map(|p| {
                let ids = p.items.iter().map(|i| i.text("id.value").to_owned());
                let mut ids: Vec<_> = ids.collect();
                ids.sort();
                (p.kind.code(), ids.join(" "))
            })
            .collect();
        found.sort();
        let expected = [
            (LabelOnLabel, "above below"),
            (LabelOnSymbol, "on-part r1"),
            (OffGrid, "loose"),
        ];
        let expected = expected.map(|(kind, ids)| (kind.code(), ids.to_owned()));
        assert_eq!(found, expected, "{kind}");
    }
}

// ---- move_to_sheet

fn move_it(w: World, reference: &str) -> (Json, Vec<String>) {
    let (k, w) = kicad(w);
    let args = json!({"references": [reference], "name": "New", "file": "new.kicad_sch", "x": 100, "y": 100});
    let out = k.call("move_to_sheet", &args).unwrap();
    (out, show(&created(&w)))
}
/// Two parts at the right of one that moves, each on a net without a name.
fn beside(moving: Message, more: Vec<Message>) -> World {
    let mut items = vec![
        moving,
        part("R1", "r1", 76.2, 50.8),
        part("R2", "r2", 76.2, 55.88),
        wire("w1", [55.88, 50.8], [71.12, 50.8]),
        wire("w2", [55.88, 55.88], [71.12, 55.88]),
    ];
    items.extend(more);
    one_sheet(items, vec![])
}

/// KT-TOOLS-4.8
#[test]
fn nets_without_a_name_get_one_each() {
    let two = |a: &str, b: &str| {
        symbol(
            "U1",
            "X",
            "u1",
            [50.8, 50.8],
            &[
                ("5", a, 5.08, 0.0, "SPO_LEFT"),
                ("3", b, 5.08, 5.08, "SPO_LEFT"),
            ],
        )
    };
    for (a, b, names) in [
        ("Q", "~{Q}", ["U1_Q", "U1_Q_N"]),
        ("OUT", "OUT", ["U1_3", "U1_OUT"]),
        ("A<B", "AB", ["U1_3", "U1_AB"]),
    ] {
        let (out, made) = move_it(beside(two(a, b), vec![]), "U1");
        assert_eq!(out["plan"]["sheet_pins"], json!(names), "{a} {b}");
        for name in names {
            for kind in ["LocalLabel", "HierarchicalLabel"] {
                assert!(
                    made.iter()
                        .any(|s| s.starts_with(&format!("{kind} {name} "))),
                    "{kind} {name}: {made:?}"
                );
            }
        }
    }
}
/// KT-TOOLS-2.3
#[test]
fn a_plan_for_an_outdated_schematic_is_refused() {
    let (k, _) = kicad(beside(part("U1", "u1", 50.8, 50.8), vec![]));
    let mut args = json!({"references": ["U1"], "name": "New", "file": "new.kicad_sch",
        "x": 100, "y": 100, "dry_run": true});
    k.call("move_to_sheet", &args).unwrap();
    args["expected_revision"] = json!("0");
    let refused = text(&k.call("move_to_sheet", &args));
    assert!(refused.contains("changed since revision 0"), "{refused}");
}
/// KT-TOOLS-4.8
#[test]
fn a_made_up_name_is_not_one_in_use() {
    let u = || {
        symbol(
            "U1",
            "X",
            "u1",
            [50.8, 50.8],
            &[("2", "~", 5.08, 0.0, "SPO_LEFT")],
        )
    };
    for kind in ["LocalLabel", "GlobalLabel", "HierarchicalLabel"] {
        let more = vec![
            part("R3", "r3", 76.2, 80.01),
            label(kind, "l1", "U1_2", [71.12, 80.01]),
        ];
        let (out, _) = move_it(beside(u(), more), "U1");
        assert_eq!(out["plan"]["sheet_pins"], json!(["U1_2_2"]), "{kind}");
    }
}
fn local_power(reference: &str, id: &str, at: [f64; 2]) -> Message {
    symbol(reference, "VDDA", id, at, &[("1", "~", 0.0, 0.0, "SPO_UP")])
        .with("definition.type", "SST_LOCAL_POWER")
}
/// KT-TOOLS-4.8: a local power symbol names a net of its sheet only.
#[test]
fn a_net_of_local_power_symbols_goes_on() {
    let r3 = || part("R3", "r3", 76.2, 80.01);
    for (moving, staying) in [
        (
            local_power("#PWR01", "p1", [45.72, 50.8]),
            local_power("#PWR02", "p2", [71.12, 80.01]),
        ),
        (
            label("LocalLabel", "p1", "VDDA", [45.72, 50.8]),
            local_power("#PWR02", "p2", [71.12, 80.01]),
        ),
        (
            local_power("#PWR01", "p1", [45.72, 50.8]),
            label("LocalLabel", "p2", "VDDA", [71.12, 80.01]),
        ),
    ] {
        let (out, made) = move_it(
            one_sheet(
                vec![part("R1", "r1", 50.8, 50.8), moving, r3(), staying],
                vec![],
            ),
            "R1",
        );
        assert_eq!(out["plan"]["sheet_pins"], json!(["VDDA"]), "{out}");
        assert!(
            made.iter()
                .any(|s| s == "HierarchicalLabel VDDA (45.72, 50.8)"),
            "{made:?}"
        );
        assert!(
            made.iter().any(|s| s.starts_with("LocalLabel VDDA (100")),
            "{made:?}"
        );
    }
    // Nothing of that name stays, so nothing has to go on.
    let alone = one_sheet(
        vec![
            part("R1", "r1", 50.8, 50.8),
            local_power("#PWR01", "p1", [45.72, 50.8]),
        ],
        vec![],
    );
    assert_eq!(move_it(alone, "R1").0["plan"]["sheet_pins"], json!([]));
}

// ---- New sheets

struct Dir(scratch::Project);
impl Dir {
    fn new(n: &str) -> Self {
        let d = scratch::Project::new(n);
        std::fs::create_dir(d.join("sub")).unwrap();
        Self(d)
    }
    fn put(&self, n: &str, t: &str) {
        std::fs::write(self.0.join(n), t).unwrap();
    }
    fn get(&self, n: &str) -> String {
        std::fs::read_to_string(self.0.join(n)).unwrap()
    }
}

/// KT-TOOLS-4.6
#[test]
fn a_new_sheets_file_is_looked_for_where_kicad_looks() {
    let d = Dir::new("below");
    d.put("sub/amp.kicad_sch", "someone's work");
    d.put("top.kicad_sch", "someone's work");
    std::os::unix::fs::symlink("nowhere", d.0.join("sub/link.kicad_sch")).unwrap();
    std::os::unix::fs::symlink("/tmp", d.0.join("far")).unwrap();
    let mut w = one_sheet(vec![], vec![]);
    w.top = vec![root(vec![
        sheet("/r/s", "/Sub/", "sub/s.kicad_sch", "2")
            .with("children", sheet("/r/s/t", "/Sub/T/", "t.kicad_sch", "3")),
    ])];
    w.folder = d.0.to_str().unwrap().into();
    let add = |file: &str| {
        let (k, w) = kicad(w.clone());
        let one = json!({"name": "Amp", "file": file, "parent": "/Sub/", "x": 10, "y": 10});
        k.call("add_sheets", &json!({"sheets": [one]}))
            .map(|_| created(&w)[0].text("filename_field.text.text").to_owned())
    };
    for taken in [
        "amp.kicad_sch",
        "sub/amp.kicad_sch",
        "top.kicad_sch",
        "sub/t.kicad_sch",
        "sub/./T.kicad_sch",
        "sub/link.kicad_sch",
        "p.kicad_sch",
        "far/new.kicad_sch",
        "../new.kicad_sch",
        "sub/new.txt",
    ] {
        assert!(add(taken).is_err(), "{taken}");
    }
    assert_eq!(add("sub/other.kicad_sch").unwrap(), "other.kicad_sch");
    assert_eq!(
        add("sub/more/other.kicad_sch").unwrap(),
        "more/other.kicad_sch"
    );
    assert_eq!(add("other.kicad_sch").unwrap(), "../other.kicad_sch");
}
/// KT-TOOLS-4.6: no file on disk yet.
#[test]
fn a_file_in_use_is_known_by_other_spellings() {
    let mut w = one_sheet(vec![], vec![]);
    w.top = vec![root(vec![sheet(
        "/r/s",
        "/Amp/",
        "${KIPRJMOD}/amp.kicad_sch",
        "2",
    )])];
    let add = |files: &[&str]| {
        let sheets: Vec<_> = files
            .iter()
            .enumerate()
            .map(|(n, f)| json!({"name": format!("N{n}"), "file": f, "x": 10, "y": 10}))
            .collect();
        kicad(w.clone())
            .0
            .call("add_sheets", &json!({"sheets": sheets}))
    };
    for taken in [
        &["amp.kicad_sch"][..],
        &["./amp.kicad_sch"],
        &["AMP.kicad_sch"],
        &["b.kicad_sch", "./b.kicad_sch"],
        &["b.kicad_sch", "B.kicad_sch"],
    ] {
        assert!(add(taken).is_err(), "{taken:?}");
    }
    add(&["x/./amp.kicad_sch", "b.kicad_sch"]).unwrap();
}
/// KT-TOOLS-4.11
#[test]
fn sheet_names_are_checked() {
    let mut w = one_sheet(vec![part("R1", "r1", 50.8, 50.8)], vec![]);
    w.top = vec![root(vec![sheet("/r/s", "/Amp/", "amp.kicad_sch", "2")])];
    w.items
        .get_mut("/r")
        .unwrap()
        .push(m("schematic.types.SheetSymbol").with("id.value", "s"));
    for (name, fine) in [
        ("Amp", false),
        ("", false),
        (" ", false),
        ("A/B", false),
        ("Amp 2", true),
    ] {
        for (tool, args) in [
            (
                "add_sheets",
                json!({"sheets": [{"name": name, "file": "b.kicad_sch", "x": 10, "y": 10}]}),
            ),
            (
                "copy_sheet",
                json!({"source": "Amp", "name": name, "file": "c.kicad_sch", "x": 10, "y": 10}),
            ),
            (
                "move_to_sheet",
                json!({"references": ["R1"], "name": name, "file": "d.kicad_sch", "x": 10, "y": 10}),
            ),
        ] {
            let r = kicad(w.clone()).0.call(tool, &args);
            assert_eq!(r.is_ok(), fine, "{tool} {name:?}: {}", text(&r));
        }
    }
    let twice = json!({"sheets": [{"name": "B", "file": "b.kicad_sch", "x": 10, "y": 10}, {"name": "B", "file": "c.kicad_sch", "x": 50, "y": 10}]});
    assert!(kicad(w).0.call("add_sheets", &twice).is_err());
}
/// KT-TOOLS-4.7
#[test]
fn renamed_nets_of_a_copied_sheet_keep_their_pins() {
    let mut w = one_sheet(vec![], vec![]);
    w.top = vec![root(vec![sheet("/r/s", "/Amp/", "amp.kicad_sch", "2")])];
    let pin = m("schematic.types.SheetPin")
        .with("id.value", "sp")
        .with("position", v(10.0, 12.54))
        .with("text.text", "OUT");
    w.items.insert(
        "/r".into(),
        vec![
            m("schematic.types.SheetSymbol")
                .with("id.value", "s")
                .with("position", v(10.0, 10.0))
                .with("size", v(20.0, 20.0))
                .with("pins", pin),
        ],
    );
    w.items.insert(
        "/r/s".into(),
        vec![
            part("R1", "r1", 50.8, 50.8),
            label("HierarchicalLabel", "h", "OUT", [55.88, 50.8]),
        ],
    );
    let copy = |rename: Json| {
        let (k, w) = kicad(w.clone());
        let r = k.call("copy_sheet", &json!({"source": "Amp", "name": "Amp2", "file": "c.kicad_sch", "x": 50, "y": 10, "rename_nets": rename}));
        (r, show(&created(&w)))
    };
    let (r, made) = copy(json!({"OUT": "OUT2"}));
    r.unwrap();
    assert!(
        made.iter().any(|s| s.contains("pins [\"OUT2\"]"))
            && made.iter().any(|s| s.starts_with("HierarchicalLabel OUT2")),
        "{made:?}"
    );
    for wrong in [json!({"OUT": "OUT2", "TYPO": "X"}), json!({"OUT": ""})] {
        let (r, made) = copy(wrong);
        assert!(r.is_err() && made.is_empty(), "{made:?}");
    }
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
/// KT-TOOLS-4.5: a repeated unit number is not another unit of the same part.
#[test]
fn a_repeated_numbered_reference_needs_ids() {
    let (k, w) = kicad(one_sheet(
        vec![part("R1", "a", 50.8, 50.8), part("R1", "b", 50.8, 60.96)],
        vec![],
    ));
    let edit = |changes: Json| k.call("edit_symbols", &json!({"changes": changes}));
    for changes in [
        json!([{"reference": "R1", "value": "1k"}]),
        json!([{"references": ["a", "b"], "new_reference": "R2"}]),
        json!([{"reference": "a", "new_reference": "R2"}, {"reference": "b", "new_reference": "R2"}]),
    ] {
        assert!(edit(changes).is_err());
        assert_eq!(updated(&w), [] as [Message; 0]);
    }
    edit(json!([{"reference": "a", "value": "1k"}])).unwrap();
    let sent = updated(&w);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].text("id.value"), "a");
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
/// KT-TOOLS-4.13: `R?` is what KiCad calls a new part, and no pattern while there is one.
#[test]
fn a_part_without_a_number_is_named_by_its_reference() {
    let world = || {
        let parts = [
            ("R1", "r1", 50.8),
            ("R2", "r2", 60.96),
            ("R?", "new", 71.12),
        ];
        let parts = parts.map(|(reference, id, y)| part(reference, id, 50.8, y));
        one_sheet(parts.into(), vec![])
    };
    let (k, w) = kicad(world());
    let change = json!({"changes": [{"reference": "R?", "value": "1k"}]});
    k.call("edit_symbols", &change).unwrap();
    let ids: Vec<_> = updated(&w)
        .iter()
        .map(|s| s.text("id.value").to_owned())
        .collect();
    assert_eq!(ids, ["new"]);

    let to = |name: &str| json!({"connections": [{"reference": name, "pin": "1", "net": "VCC"}]});
    let (done, made) = connect(world(), &to("R?"));
    done.unwrap();
    assert_eq!(made, ["LocalLabel VCC (45.72, 71.12)"]);
    let (done, made) = connect(world(), &to("R*"));
    assert!(text(&done).contains("3 symbols are called R*"), "{done:?}");
    assert!(made.is_empty(), "{made:?}");

    let mut two = world();
    let more = part("R?", "newer", 50.8, 81.28);
    two.items.get_mut("/r").unwrap().push(more);
    let (k, w) = kicad(two);
    let refused = text(&k.call("edit_symbols", &change));
    assert!(refused.contains("give an id: new, newer"), "{refused}");
    let both = json!({"changes": [{"references": ["R?"], "value": "1k"}]});
    k.call("edit_symbols", &both).unwrap();
    assert_eq!(updated(&w).len(), 2);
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
        (
            "add_sheets",
            json!({"sheets": [{"name": "A", "file": "a.kicad_sch", "x": 1, "y": 3000}]}),
        ),
        (
            "update_net_classes",
            json!({"classes": [{"name": "A", "priority": 5e9}]}),
        ),
        (
            "update_net_classes",
            json!({"classes": [{"name": "A", "clearance": 1e300}]}),
        ),
        (
            "update_settings",
            json!({"section": "origins", "values": {"grid": [1e300, 0]}}),
        ),
        (
            "update_settings",
            json!({"section": "layers", "values": {"copper": -2}}),
        ),
    ] {
        let mut w = library();
        w.docs = docs(if tool == "update_settings" {
            &["DOCTYPE_PCB"]
        } else {
            &["DOCTYPE_SCHEMATIC"]
        });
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
/// KT-TOOLS-5.2
#[test]
fn settings_go_to_the_document_that_is_meant() {
    let title = json!({"section": "title_block", "values": {"title": "Board"}});
    let set = |kinds: &[&str], busy: bool| {
        let mut w = one_sheet(vec![], vec![]);
        w.docs = docs(kinds);
        w.board_busy = busy;
        let (k, w) = kicad(w);
        let r = k.call("update_settings", &title);
        (
            r.map(|r| r["document"].clone()).ok(),
            has(&w, "SetTitleBlockInfo"),
        )
    };
    assert_eq!(
        set(&["DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"], true),
        (None, false)
    );
    assert_eq!(
        set(&["DOCTYPE_PCB", "DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"], false),
        (None, false)
    );
    assert_eq!(
        set(&["DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"], false),
        (Some(json!("pcb")), true)
    );
    assert_eq!(
        set(&["DOCTYPE_SCHEMATIC"], false),
        (Some(json!("schematic")), true)
    );
}
/// KT-TOOLS-5.4
#[test]
fn net_classes_change_together_or_not_at_all() {
    let class = |n: &str| m("common.project.NetClass").with("name", n);
    let mut w = one_sheet(vec![], vec![]);
    w.classes = vec![class("Default"), class("USB")];
    let change = |args: Json| {
        let (k, w) = kicad(w.clone());
        let r = k.call("update_net_classes", &args);
        let now: Vec<_> = w
            .lock()
            .unwrap()
            .classes
            .iter()
            .map(|c| c.text("name").to_owned())
            .collect();
        (r, now)
    };
    let usb = json!({"name": "USB", "delete": true});
    for wrong in [
        json!({"classes": [usb, {"name": "Power"}], "nets": {"VBUS": ["Pwoer"]}}),
        json!({"classes": [usb], "patterns": {"USB*": "USB"}}),
        json!({"classes": [usb], "patterns": {"USB*": 5}}),
        json!({"classes": [usb, {"name": "Power", "clearance": -1}]}),
        json!({"classes": [usb, {"name": "Defualt", "delete": true}]}),
        json!({"classes": [usb, {"name": ""}]}),
    ] {
        let (r, now) = change(wrong.clone());
        assert!(r.is_err() && now == ["Default", "USB"], "{wrong}: {now:?}");
    }
    let (r, now) = change(
        json!({"classes": [usb, {"name": "Power", "clearance": 0.3}], "nets": {"VBUS": ["Power"]}}),
    );
    assert_eq!(
        (r.unwrap()["still_assigned"].clone(), now),
        (
            json!(["D+"]),
            vec!["Default".to_owned(), "Power".to_owned()]
        )
    );
}
/// KT-TOOLS-5.2
#[test]
fn members_a_section_does_not_have_are_errors() {
    let change = |section: &str, values: Json| {
        let mut w = one_sheet(vec![], vec![]);
        w.docs = docs(&["DOCTYPE_PCB"]);
        let (k, w) = kicad(w);
        let r = k.call(
            "update_settings",
            &json!({"section": section, "values": values}),
        );
        let sent = w
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|c| {
                ["Add", "Delete", "Rename", "Set"]
                    .iter()
                    .any(|s| c.kind().starts_with(s))
            })
            .count();
        (r, sent)
    };
    for (section, values) in [
        ("origins", json!({"gird": [1, 2]})),
        ("origins", json!({"grid": [1, 2], "drill": "x"})),
        ("layers", json!({"coper": 4})),
        ("custom_rules", json!({"rules": [], "rule": 1})),
        ("title_block", json!({"titel": "x"})),
        ("title_block", json!({})),
        ("variants", json!({"remove": ["A"]})),
        ("variants", json!({"add": ["B"], "delete": ["none"]})),
        ("variants", json!({"add": ["A"]})),
        (
            "variants",
            json!({"add": ["B"], "rename": {"from": "A", "to": "B"}}),
        ),
        ("variants", json!({"delete": ["A"], "show": "A"})),
    ] {
        let (r, sent) = change(section, values.clone());
        assert!(
            r.is_err() && sent == 0,
            "{section} {values}: {sent} {}",
            text(&r)
        );
    }
    let (r, sent) = change(
        "variants",
        json!({"add": ["B"], "delete": ["A"], "rename": {"from": "B", "to": "C"}, "show": "C"}),
    );
    assert!(r.is_ok() && sent == 4, "{sent} {}", text(&r));
}

// ---- reuse_sheet

fn sch(items: &str) -> String {
    format!(
        "(kicad_sch\n\t(version 20260101)\n\t(generator \"eeschema\")\n\t(uuid \"r\")\n{items}\t(sheet_instances\n\t\t(path \"/\"\n\t\t\t(page \"1\")\n\t\t)\n\t)\n)\n"
    )
}
fn sheet_text(id: &str, name: &str, file: &str, more: &str) -> String {
    format!(
        "\t(sheet\n\t\t(at 100 50)\n\t\t(size 20 20)\n\t\t(uuid \"{id}\")\n\t\t(property \"Sheetname\" \"{name}\"\n\t\t\t(at 100 49 0)\n\t\t)\n\t\t(property \"Sheetfile\" \"{file}\"\n\t\t\t(at 100 71 0)\n\t\t)\n{more}\t\t(instances\n\t\t\t(project \"p\"\n\t\t\t\t(path \"/r\"\n\t\t\t\t\t(page \"2\")\n\t\t\t\t)\n\t\t\t)\n\t\t)\n\t)\n"
    )
}
fn sym_text(path: &str, reference: &str) -> String {
    format!(
        "\t(symbol\n\t\t(lib_id \"Device:R\")\n\t\t(at 50.8 50.8 0)\n\t\t(uuid \"x\")\n\t\t(property \"Reference\" \"{reference}\"\n\t\t\t(at 0 0 0)\n\t\t)\n\t\t(instances\n\t\t\t(project \"p\"\n\t\t\t\t(path \"{path}\"\n\t\t\t\t\t(reference \"{reference}\")\n\t\t\t\t\t(unit 1)\n\t\t\t\t)\n\t\t\t)\n\t\t)\n\t)\n"
    )
}
/// A project: root with sheet A in `file`, which may hold B. The stand-in lists the new sheet after the revert,
/// found by the uuid in the written file.
fn reuse(d: &Dir, a_name: &str, a_file: &str, b_file: Option<&str>) -> World {
    let mut a = sheet("/r/a", &format!("/{a_name}/"), a_file, "2");
    if let Some(b) = b_file {
        a.push(
            "children",
            sheet("/r/a/b", &format!("/{a_name}/B/"), b, "3"),
        );
    }
    let mut w = one_sheet(vec![], vec![]);
    w.top = vec![root(vec![a])];
    w.folder = d.0.to_str().unwrap().into();
    w.items
        .insert("/r/a".into(), vec![part("R1", "r1", 50.8, 50.8)]);
    if b_file.is_some() {
        w.items
            .insert("/r/a/b".into(), vec![part("R2", "r2", 50.8, 50.8)]);
    }
    w
}
/// Runs the tool; the stand-in reads the new sheet from the file at the revert.
fn run_reuse(mut w: World, d: &Dir) -> (Result<Json, String>, W) {
    w.main = Some(d.0.join("p.kicad_sch"));
    let (k, w) = kicad(w);
    let r = k
        .call(
            "reuse_sheet",
            &json!({"source": "A", "name": "New", "x": 150, "y": 50}),
        )
        .map_err(|e| e.to_string());
    (r, w)
}
/// The backups in the project's folder.
fn backups(d: &Dir) -> usize {
    std::fs::read_dir(d.0.join("library-backups")).map_or(0, Iterator::count)
}
fn simple(d: &Dir, name: &str, more: &str) -> (String, String) {
    let (p, a) = (
        sch(&sheet_text("a", name, "a.kicad_sch", more)),
        sch(&sym_text("/r/a", "R1")),
    );
    d.put("p.kicad_sch", &p);
    d.put("a.kicad_sch", &a);
    (p, a)
}
/// KT-TOOLS-4.9
#[test]
fn reuse_backs_up_what_it_changes() {
    use std::os::unix::fs::MetadataExt;
    let d = Dir::new("reuse1");
    let (p, a) = simple(&d, "A", "");
    let inode = || std::fs::metadata(d.0.join("p.kicad_sch")).unwrap().ino();
    let before = inode();
    let out = run_reuse(reuse(&d, "A", "a.kicad_sch", None), &d)
        .0
        .unwrap();
    assert_eq!(out["references"], json!({"R1": "R101"}));
    assert_ne!(
        before,
        inode(),
        "written in place: a crash would leave half a file"
    );
    let backup =
        d.0.join("library-backups")
            .join(out["backup"].as_str().unwrap());
    let kept: Vec<_> = ["0", "1"]
        .iter()
        .map(|n| std::fs::read_to_string(backup.join(n)).unwrap())
        .collect();
    assert_eq!(kept, [a, p]);
    // A name that is taken now.
    assert!(
        run_reuse(reuse(&d, "New", "a.kicad_sch", None), &d)
            .0
            .is_err()
    );
}
/// KT-TOOLS-4.9
#[test]
fn reuse_finds_sheets_in_folders() {
    for name in ["b.kicad_sch", "${KIPRJMOD}/sub/b.kicad_sch"] {
        for other in [false, true] {
            let d = Dir::new("reuse2");
            d.put(
                "p.kicad_sch",
                &sch(&sheet_text("a", "A", "sub/a.kicad_sch", "")),
            );
            d.put(
                "sub/a.kicad_sch",
                &sch(&(sym_text("/r/a", "R1")
                    + &sheet_text("b", "B", name, "").replace("(path \"/r\"", "(path \"/r/a\""))),
            );
            d.put("sub/b.kicad_sch", &sch(&sym_text("/r/a/b", "R2")));
            let elsewhere = sch(&sym_text("/other", "C5"));
            if other {
                d.put("b.kicad_sch", &elsewhere);
            }
            let out = run_reuse(reuse(&d, "A", "sub/a.kicad_sch", Some(name)), &d)
                .0
                .unwrap();
            assert_eq!(out["references"], json!({"R1": "R101", "R2": "R102"}));
            assert!(d.get("sub/b.kicad_sch").contains("R102"));
            assert!(!other || d.get("b.kicad_sch") == elsewhere);
        }
    }
}
/// KT-TOOLS-4.9
#[test]
fn reuse_stops_before_symbols_lose_their_references() {
    let d = Dir::new("reuse3");
    let (p, _) = simple(&d, "A", "");
    d.put("a.kicad_sch", &sch("\t(symbol (lib_id \"Device:R\") (at 50 50 0) (uuid \"x\")\n\t\t(property \"Reference\" \"R1\" (at 0 0 0))\n\t)\n"));
    let r = run_reuse(reuse(&d, "A", "a.kicad_sch", None), &d).0;
    assert!(
        r.as_ref().is_err_and(|e| e.contains("0 of the 1 symbols")),
        "{r:?}"
    );
    assert_eq!((d.get("p.kicad_sch"), backups(&d)), (p, 0));
}
/// KT-TOOLS-4.9
#[test]
fn reuse_leaves_files_outside_the_project() {
    let d = Dir::new("reuse4");
    let far = Dir::new("reuse4-far");
    let (_, a) = simple(&d, "A", "");
    far.put("a.kicad_sch", &a);
    std::fs::remove_file(d.0.join("a.kicad_sch")).unwrap();
    std::os::unix::fs::symlink(far.0.join("a.kicad_sch"), d.0.join("a.kicad_sch")).unwrap();
    for name in [
        "a.kicad_sch".to_owned(),
        format!("{}/a.kicad_sch", far.0.display()),
    ] {
        assert!(
            run_reuse(reuse(&d, "A", &name, None), &d)
                .0
                .is_err_and(|e| e.contains("outside")),
            "{name}"
        );
    }
    assert_eq!(far.get("a.kicad_sch"), a);
}
/// KT-TOOLS-4.9
#[test]
fn reuse_leaves_quoted_text_alone() {
    let note =
        |text: &str| format!("\t\t(property \"Note\" \"{text}\"\n\t\t\t(at 100 49 0)\n\t\t)\n");
    for (name, text) in [
        ("Amp \\\"L\\\"", "x"),
        ("A", "mount (at 25)"),
        ("A", "mount (at 25 C)"),
        ("A", "see (page \\\"7\\\")"),
    ] {
        for ends in ["\n", "\r\n"] {
            let d = Dir::new("reuse5");
            let (p, _) = simple(&d, name, &note(text));
            d.put("p.kicad_sch", &p.replace('\n', ends));
            run_reuse(reuse(&d, "A", "a.kicad_sch", None), &d)
                .0
                .unwrap();
            let now = d.get("p.kicad_sch");
            let copy = &now[now.match_indices("\t(sheet").nth(1).unwrap().0..];
            for part in [
                "\"Sheetname\" \"New\"",
                &format!("\"{text}\""),
                "(at 150 50)",
                "(page \"3\")",
            ] {
                assert!(copy.contains(part), "{name} {text} {part}: {copy}");
            }
            assert_eq!(now.replace("\r\n", "").contains('\n'), ends == "\n");
            kicad_tools::read_schematic(&d.0.join("p.kicad_sch")).unwrap();
        }
    }
}
/// KT-TOOLS-4.9
#[test]
fn reuse_puts_the_files_back() {
    let d = Dir::new("reuse6");
    let (p, a) = simple(&d, "A", "");
    let mut w = reuse(&d, "A", "a.kicad_sch", None);
    w.refuse_revert = true;
    let (r, w) = run_reuse(w, &d);
    assert!(r.is_err());
    assert_eq!(
        (d.get("p.kicad_sch"), d.get("a.kicad_sch")),
        (p.clone(), a.clone())
    );
    assert_eq!(
        w.lock()
            .unwrap()
            .log
            .iter()
            .filter(|c| c.kind() == "RevertDocument")
            .count(),
        2
    );
    // A file that cannot be written stops it before the first one.
    let mut rights = std::fs::metadata(d.0.join("p.kicad_sch"))
        .unwrap()
        .permissions();
    rights.set_readonly(true);
    std::fs::set_permissions(d.0.join("p.kicad_sch"), rights).unwrap();
    assert!(
        run_reuse(reuse(&d, "A", "a.kicad_sch", None), &d)
            .0
            .is_err()
    );
    assert_eq!((d.get("p.kicad_sch"), d.get("a.kicad_sch")), (p, a));
}

/// KT-TOOLS-2.2, KT-LIVE-4.2: a symbol is placed to look at it first. When KiCad keeps it, nothing more is
/// placed, and the call says that it is there.
#[test]
fn a_symbol_that_stays_after_a_look_is_told() {
    let mut world = library();
    world.refuse_drop = true;
    let (tools, _) = kicad(world);
    let one = json!({"library_id": "Device:R", "x": 10.16, "y": 10.16});
    let error = tools
        .call("place_symbols", &json!({"symbols": [one]}))
        .unwrap_err();
    assert!(
        matches!(error, kicad_tools::live::ApiError::StepOpen { .. }),
        "{error}"
    );
    assert!(error.is_uncertain());
}

#[test]
fn units_that_can_crash_kicad_are_refused_before_anything_is_sent() {
    // KT-LIVE-4.4: also when only one of them is to change, since another may have been changed before.
    let world = |version| {
        let mut second = part("U1", "b", 50.8, 0.0);
        second.set("unit.unit", 2);
        let items = vec![
            part("U1", "a", 0.0, 0.0),
            second,
            part("R1", "r", 0.0, 50.8),
        ];
        World {
            version,
            ..one_sheet(items, Vec::new())
        }
    };
    let locked =
        |id: &str| json!({"document": "schematic", "update": [{"id": id, "locked": "LS_LOCKED"}]});
    let moved = |reference: &str| json!({"changes": [{"reference": reference, "dx": 2.54}]});
    let calls = |named: &str, id: &str| {
        [
            (
                "edit_symbols",
                json!({"changes": [{"reference": named, "value": "new"}]}),
            ),
            ("edit_symbols", moved(id)),
            ("edit_items", locked(id)),
        ]
    };
    let (session, w) = kicad(world("11.0.0-rc1"));
    for (tool, args) in calls("U1", "b") {
        let error = text(&session.tools.call(tool, &args));
        assert!(error.contains("U1 has several units"), "{tool}: {error}");
        assert!(error.contains("Save and close"), "{tool}: {error}");
    }
    assert!(!has(&w, "BeginCommit") && !has(&w, "UpdateItems"));
    for (tool, args) in calls("R1", "r") {
        session.tools.call(tool, &args).unwrap();
    }
    // A newer KiCad is tried again.
    let (session, w) = kicad(world("11.0.0"));
    session
        .tools
        .call("edit_symbols", &calls("U1", "b")[0].1)
        .unwrap();
    assert_eq!(updated(&w).len(), 2);
}

/// KT-OPS-3.8: texts change on the sheet that has them, and a new directive goes above the drawing of the named sheet.
#[test]
fn directives_change_in_the_open_schematic() {
    let text = |id: &str, says: &str| {
        m("schematic.types.SchematicText")
            .with("id.value", id)
            .with("text.text", says)
            .with("text.position", v(50.8, 50.8))
    };
    let mut world = one_sheet(vec![text("t1", ".tran 1u 10m"), text("t2", ".op")], vec![]);
    world.top.push(sheet("/r/s", "/sub/", "s.kicad_sch", "2"));
    world
        .items
        .insert("/r/s".into(), vec![text("t3", ".param a=1")]);
    let (tools, w) = kicad(world);
    let schematic = tools.schematic().unwrap();
    let change = |id: Option<&str>, text: Option<&str>| TextChange {
        id: id.map(str::to_owned),
        text: text.map(str::to_owned),
        ..TextChange::default()
    };
    let changes = [
        change(Some("t1"), Some(".tran 1u 20m")),
        change(Some("t2"), None),
        change(Some("t3"), Some(".param a=2")),
        change(Some("t4"), None),
        change(None, Some(".save all")),
    ];
    let look = Step {
        dry_run: true,
        ..Step::default()
    };
    let plan = ops::change_texts(&schematic, Some("/sub/"), &changes, &look).unwrap();
    assert_eq!(
        (plan.applied, &plan.changed[..]),
        (false, &[0, 1, 2, 4][..])
    );
    assert!(updated(&w).is_empty() && created(&w).is_empty());
    let done = ops::change_texts(&schematic, Some("/sub/"), &changes, &Step::default()).unwrap();
    assert_eq!(done.conflicts, [(3, TextConflict::NoText)]);
    assert_eq!(done.added, [(4, "new-1".to_owned())]);
    let said: Vec<String> = updated(&w)
        .iter()
        .map(|i| i.text("text.text").into())
        .collect();
    assert_eq!(said, [".tran 1u 20m", ".param a=2"]);
    let sheets = ops::sheet_texts(&schematic).unwrap();
    let on = |i: usize| {
        sheets[i]
            .1
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
    };
    // The stand-in answers with the changed items and keeps the old ones.
    assert_eq!(
        (on(0), on(1)),
        (vec![".tran 1u 10m"], vec![".param a=1", ".save all"])
    );
    let place = created(&w)[0].message("text.position").unwrap().int("y_nm");
    assert!(place < 50_800_000);
}
