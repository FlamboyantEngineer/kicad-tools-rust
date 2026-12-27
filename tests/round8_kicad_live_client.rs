//! The commands of `live` against a stand-in for KiCad on a Unix socket. No KiCad has seen them.
#![cfg(all(feature = "live", unix))]

mod fixture;

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use kicad_tools::live::proto::Message;
use kicad_tools::live::{ApiError, Client, ImportOptions, LibraryType, Options, Server, vector};

/// What the stand-in does with a command.
enum Answer {
    Give(Message),
    /// `AS_OK` without a message.
    Bare,
    Status(&'static str),
    Late(Duration, Message),
    Hang,
    /// The head of an answer of this length.
    Head(u64),
}
use Answer::{Bare, Give, Hang, Head, Late, Status};

/// The client's name and the command.
type Log = Arc<Mutex<Vec<(String, Message)>>>;

fn serve(mut stream: UnixStream, answer: &impl Fn(&Message) -> Answer, log: &Log) {
    let mut hello = [0; 8];
    if stream.read_exact(&mut hello).is_err() {
        return;
    }
    let _ = stream.write_all(b"\0SP\0\0\x31\0\0");
    let mut head = [0; 9];
    while stream.read_exact(&mut head).is_ok() {
        let len = u64::from_be_bytes(head[1..].try_into().unwrap());
        let mut body = vec![0; usize::try_from(len).unwrap()];
        stream.read_exact(&mut body).unwrap();
        let request = Message::decode("common.ApiRequest", &body[4..]).unwrap();
        let command = request.message("message").and_then(Message::unpack);
        let command = command.unwrap();
        let name = request.text("header.client_name").to_owned();
        log.lock().unwrap().push((name, command.clone()));
        let reply = m("common.ApiResponse").with("header.kicad_token", "token");
        let ok = reply.clone().with("status.status", "AS_OK");
        let reply = match answer(&command) {
            Give(message) => ok.with("message", message.pack()),
            Bare => ok,
            Status(status) => reply.with("status.status", status),
            Late(wait, message) => {
                // anti-slop: allow(sleep-in-test) -- the answer is late on purpose
                std::thread::sleep(wait);
                ok.with("message", message.pack())
            }
            Hang => continue,
            Head(len) => {
                let mut out = vec![1];
                out.extend_from_slice(&len.to_be_bytes());
                let _ = stream.write_all(&out);
                continue;
            }
        };
        let reply = reply.encode();
        let mut out = vec![1];
        out.extend_from_slice(&(reply.len() as u64 + 4).to_be_bytes());
        out.extend_from_slice(&body[..4]);
        out.extend_from_slice(&reply);
        let _ = stream.write_all(&out);
    }
}

/// A stand-in for KiCad. Its socket goes with this value.
struct Fake {
    path: PathBuf,
    log: Log,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Fake {
    fn new(answer: impl Fn(&Message) -> Answer + Send + Sync + 'static) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("kt-r8-{}-{count}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let log = Log::default();
        let (answer, seen) = (Arc::new(answer), log.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (answer, seen) = (answer.clone(), seen.clone());
                std::thread::spawn(move || serve(stream.unwrap(), &*answer, &seen));
            }
        });
        Self { path, log }
    }

    /// Patient, since the tests may share a busy machine.
    fn client(&self) -> Client {
        self.client_with(Duration::from_secs(60))
    }

    fn client_with(&self, timeout: Duration) -> Client {
        let options = Options {
            timeout,
            busy_wait: Duration::from_millis(1),
            ..Options::default()
        };
        // The first answer may be late on a busy machine.
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            match Client::open(&self.path, options.clone()) {
                Err(ApiError::NoAnswer(_) | ApiError::NotRunning(_)) if Instant::now() < end => {}
                client => return client.unwrap(),
            }
        }
    }

    /// The commands since the last call; an `EndCommit` as its action.
    fn sent(&self) -> Vec<String> {
        let sent = std::mem::take(&mut *self.log.lock().unwrap());
        let kind = |c: &Message| match c.kind() {
            "EndCommit" => c.enumeration("action"),
            kind => kind.to_owned(),
        };
        sent.iter().map(|(_, c)| kind(c)).collect()
    }

    fn last(&self, kind: &str) -> Message {
        let log = self.log.lock().unwrap();
        let found = log.iter().rev().find(|(_, c)| c.kind() == kind);
        found.unwrap().1.clone()
    }
}

fn m(name: &str) -> Message {
    Message::new(name)
}

fn version() -> Answer {
    Give(m("common.commands.GetVersionResponse").with("version.major", 11))
}

fn documents(spec: Message) -> Answer {
    Give(m("common.commands.GetOpenDocumentsResponse").with_all("documents", [spec]))
}

fn board_spec() -> Message {
    m("common.types.DocumentSpecifier")
        .with("type", "DOCTYPE_PCB")
        .with("board_filename", "a.kicad_pcb")
}

fn begun() -> Message {
    m("common.commands.BeginCommitResponse").with("id.value", "step")
}

fn basic(command: &Message) -> Answer {
    match command.kind() {
        "GetVersion" => version(),
        "GetOpenDocuments" => documents(board_spec()),
        "BeginCommit" => Give(begun()),
        _ => Give(m("google.protobuf.Empty")),
    }
}

/// A board with one track, `aa-1`, and one footprint, `ff-1`, at (10, 20).
fn items(command: &Message) -> Answer {
    let track = m("board.types.Track")
        .with("id.value", "aa-1")
        .with("width.value_nm", 100)
        .with("layer", "BL_F_Cu");
    let footprint = m("board.types.FootprintInstance")
        .with("id.value", "ff-1")
        .with("position", vector(10.0, 20.0))
        .with("reference_field.text.text.position", vector(11.0, 20.0));
    match command.kind() {
        "GetItemsById" | "GetItems" => Give(
            m("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all("items", [track, footprint]),
        ),
        "UpdateItems" => {
            let results = command.messages("items").map(|item| {
                m("common.commands.ItemUpdateResult")
                    .with("status.code", "ISC_OK")
                    .with("item", item.clone())
            });
            Give(
                m("common.commands.UpdateItemsResponse")
                    .with("status", "IRS_OK")
                    .with_all("updated_items", results),
            )
        }
        "DeleteItems" => {
            let done = command.messages("item_ids").map(|id| {
                m("common.commands.ItemDeletionResult")
                    .with("status", "IDS_OK")
                    .with("id.value", id.text("value").to_lowercase())
            });
            Give(
                m("common.commands.DeleteItemsResponse")
                    .with("status", "IRS_OK")
                    .with_all("deleted_items", done),
            )
        }
        _ => basic(command),
    }
}

fn updated(kicad: &Fake) -> Vec<Message> {
    let sent = kicad.last("UpdateItems");
    let items = sent.messages("items").filter_map(Message::unpack);
    items.collect()
}

/// KT-LIVE-4.3
#[test]
fn several_changes_of_one_item_add_up() {
    let kicad = Fake::new(items);
    let board = kicad.client().board().unwrap();
    let back = board
        .patch(&[
            ("aa-1", json!({"width": {"valueNm": "500"}})),
            ("ff-1", json!({"locked": "LS_LOCKED"})),
            ("AA-1", json!({"layer": "BL_B_Cu"})),
        ])
        .unwrap();
    let sent = updated(&kicad);
    assert_eq!(sent.len(), 2);
    assert_eq!(back, sent);
    assert_eq!(sent[0].int("width.value_nm"), 500);
    assert_eq!(sent[0].enumeration("layer"), "BL_B_Cu");
    assert_eq!(sent[1].enumeration("locked"), "LS_LOCKED");
    // A wrong one keeps all of them back.
    kicad.sent();
    for wrong in [
        ("bb-1", json!({})),
        ("aa-1", json!({"widht": 1})),
        ("aa-1", json!({"id": {"value": "bb-1"}})),
    ] {
        let wrong_id = wrong.0 == "bb-1";
        let first = ("aa-1", json!({"width": {"valueNm": "500"}}));
        let e = board.patch(&[first, wrong]).unwrap_err();
        let code = if wrong_id { "not_found" } else { "invalid" };
        assert_eq!(e.code(), code, "{e:?}");
    }
    assert!(!kicad.sent().contains(&"UpdateItems".to_owned()));
}

/// KT-LIVE-5.5
#[test]
fn several_moves_of_one_footprint_add_up() {
    let kicad = Fake::new(items);
    let board = kicad.client().board().unwrap();
    let moves = [
        ("ff-1", [30.0, 20.0], Some(90.0)),
        ("FF-1", [40.0, 50.0], None),
    ];
    let back = board.move_footprints(&moves).unwrap();
    let sent = updated(&kicad);
    assert_eq!((sent.len(), back.len()), (1, 1));
    let angle = sent[0].number("orientation.value_degrees");
    assert!((angle - 90.0).abs() < f64::EPSILON);
    let at = |path: &str| sent[0].message(path).unwrap().clone();
    assert_eq!(at("position"), vector(40.0, 50.0));
    assert_eq!(at("reference_field.text.text.position"), vector(40.0, 49.0));
    // A track is no footprint.
    let e = board.move_footprints(&[("aa-1", [0.0, 0.0], None)]);
    assert_eq!(e.unwrap_err(), missing("footprint", "aa-1"));
}

fn missing(what: &'static str, name: &str) -> ApiError {
    let (name, known) = (name.to_owned(), Vec::new());
    ApiError::NotFound { what, name, known }
}

/// KT-LIVE-5.3
#[test]
fn a_locked_footprint_is_named_and_stays() {
    let kicad = Fake::new(|command| {
        let mut answer = items(command);
        if let Give(message) = &mut answer
            && command.kind() == "GetItems"
        {
            let all: Vec<_> = message
                .messages("items")
                .filter_map(Message::unpack)
                .collect();
            let locked = all.into_iter().map(|item| match item.kind() {
                "FootprintInstance" => item.with("locked", "LS_LOCKED"),
                _ => item,
            });
            let locked: Vec<_> = locked.collect();
            message.clear("items");
            for item in locked {
                message.push("items", item);
            }
        }
        answer
    });
    let board = kicad.client().board().unwrap();
    let e = board
        .move_footprints(&[("ff-1", [0.0, 0.0], None)])
        .unwrap_err();
    let (what, name) = ("footprint", "ff-1".to_owned());
    assert_eq!(e, ApiError::Locked { what, name });
    assert!(!kicad.sent().contains(&"UpdateItems".to_owned()));
}

/// KT-LIVE-2.7
#[test]
fn library_items_that_are_not_there_are_named() {
    let kicad = Fake::new(|command| match command.kind() {
        "GetItemsFromLibrary" => Give(
            m("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all(
                    "items",
                    [m("schematic.types.SchematicSymbol")
                        .with("id.library_nickname", "Device")
                        .with("id.entry_name", "R")],
                ),
        ),
        _ => basic(command),
    });
    let wanted = [("Device", "R"), ("Device", "Q"), ("Other", "R")];
    let client = kicad.client();
    let e = client.library_definitions(LibraryType::Symbol, &wanted, None);
    assert_eq!(e.unwrap_err(), missing("library item", "Device:Q, Other:R"));
}

/// KT-LIVE-5.6
#[test]
fn numbers_that_are_no_places_are_not_sent() {
    let kicad = Fake::new(items);
    let board = kicad.client().board().unwrap();
    let schematic = kicad.client().schematic().unwrap();
    kicad.sent();
    let nan = f64::NAN;
    for wrong in [nan, f64::INFINITY, f64::NEG_INFINITY, 3000.0, -2_147.483_7] {
        let at = [wrong, 5.0];
        let errors = [
            board.move_footprints(&[("ff-1", at, None)]).map(drop),
            board.place("L", "N", at, 0.0, false).map(drop),
            schematic.place("L", "N", at, 0, 1, None).map(drop),
            board.set_origin(true, 5.0, wrong),
            board.mark("DRS_WARNING", "", at, &[]).map(drop),
            board.hit("aa-1", 5.0, wrong, 0.0).map(drop),
            board.hit("aa-1", 5.0, 5.0, wrong).map(drop),
        ];
        for (i, e) in errors.into_iter().enumerate() {
            assert!(matches!(e, Err(ApiError::Invalid(_))), "{i} {wrong}: {e:?}");
        }
    }
    let turn = board.move_footprints(&[("ff-1", [1.0, 1.0], Some(nan))]);
    assert!(matches!(turn, Err(ApiError::Invalid(_))), "{turn:?}");
    assert!(board.place("L", "N", [1.0, 1.0], nan, false).is_err());
    let sent = kicad.sent();
    assert!(sent.iter().all(|c| c == "GetItems"), "{sent:?}");
    // The ends of the range are places.
    let end = 2_147.483_637;
    board
        .move_footprints(&[("ff-1", [end, -end], None)])
        .unwrap();
    assert_eq!(updated(&kicad)[0].int("position.x_nm"), 2_147_483_637);
}

/// KT-LIVE-4.2: KiCad gets to the command after the client has given up.
#[test]
fn a_step_begun_too_late_is_dropped() {
    let kicad = Fake::new(|command| match command.kind() {
        "BeginCommit" => Late(Duration::from_secs(3), begun()),
        _ => basic(command),
    });
    let board = kicad.client_with(Duration::from_secs(1)).board().unwrap();
    kicad.sent();
    let e = board.commit("x", |_| Ok(())).unwrap_err();
    assert!(e.is_uncertain(), "{e:?}");
    assert_eq!(kicad.sent(), ["BeginCommit", "CMA_DROP"]);

    // KiCad says that there is no step: the first error is all there is to tell.
    let kicad = Fake::new(|command| match command.kind() {
        "BeginCommit" => Hang,
        "EndCommit" => Status("AS_BAD_REQUEST"),
        _ => basic(command),
    });
    let board = kicad.client_with(Duration::from_secs(1)).board().unwrap();
    let e = board.commit("x", |_| Ok(())).unwrap_err();
    assert!(matches!(e, ApiError::NoAnswer(_)), "{e:?}");
}

/// KT-LIVE-4.2
#[test]
fn a_step_that_stays_open_is_told() {
    let mine = || ApiError::Invalid("mine".into());
    let kicad = Fake::new(|command| match command.kind() {
        "EndCommit" => Status("AS_BUSY"),
        _ => basic(command),
    });
    let board = kicad.client().board().unwrap();
    let e = board.commit("x", |_| Err::<(), _>(mine())).unwrap_err();
    let ApiError::StepOpen { cause, drop } = &e else {
        panic!("{e:?}")
    };
    assert_eq!(**cause, mine());
    assert!(drop.is_busy() && e.is_uncertain() && !e.is_busy());
    assert!(e.to_string().starts_with("mine"), "{e}");
    // Refused at the end, too.
    let e = board.commit("x", |_| Ok(())).unwrap_err();
    assert!(matches!(e, ApiError::StepOpen { .. }), "{e:?}");

    let kicad = Fake::new(basic);
    let board = kicad.client().board().unwrap();
    kicad.sent();
    let e = board.commit("x", |_| Err::<(), _>(mine())).unwrap_err();
    assert_eq!(e, mine());
    assert_eq!(kicad.sent(), ["BeginCommit", "CMA_DROP"]);
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        board.commit("x", |_| -> Result<(), ApiError> { panic!("on purpose") })
    }));
    assert!(panicked.is_err());
    assert_eq!(kicad.sent(), ["BeginCommit", "CMA_DROP"]);
}

/// KT-LIMIT-1.3
#[test]
fn an_answer_of_another_kind_is_an_error() {
    for bare in [true, false] {
        let kicad = Fake::new(move |command| match command.kind() {
            "GetVersion" | "GetOpenDocuments" => basic(command),
            _ if bare => Bare,
            _ => Give(m("common.commands.Ping")),
        });
        let client = kicad.client();
        let board = client.board().unwrap();
        let schematic = client.schematic().unwrap();
        let project = board.project();
        let ids = &["aa-1"][..];
        let track = &[m("board.types.Track")][..];
        let options = ImportOptions::default();
        let calls: Vec<Result<(), ApiError>> = vec![
            board.items(&[]).map(drop),
            board.items_by_id(ids).map(drop),
            board.create(track).map(drop),
            board.update(track).map(drop),
            board.delete(ids),
            board.commit("x", |_| Ok(())),
            board.paste("x").map(drop),
            board.bounds(ids, true).map(drop),
            board.hit("aa-1", 0.0, 0.0, 0.0).map(drop),
            board.selection(&[]).map(drop),
            board.select(ids).map(drop),
            board.deselect(ids).map(drop),
            board.to_text().map(drop),
            board.is_modified().map(drop),
            board.title_block().map(drop),
            board.page().map(drop),
            board.variants().map(drop),
            board.current_variant().map(drop),
            board.expand(&["x"]).map(drop),
            board
                .export(
                    m("board.jobs.RunBoardJobExportGerbers"),
                    Path::new("/tmp/x"),
                )
                .map(drop),
            board.design().map(drop),
            schematic
                .update_from_board(&board, &m("common.commands.BackAnnotationSettings"))
                .map(drop),
            board.nets(&[]).map(drop),
            board.items_by_net(&[], &[]).map(drop),
            board.items_by_class(&[], &[]).map(drop),
            board.connected(ids, &[]).map(drop),
            board.classes_of(&[]).map(drop),
            board.refill_zones(&[]),
            board.pad_outlines(ids, "BL_F_Cu").map(drop),
            board.pads_on_layers(ids, &[]).map(drop),
            board.stackup().map(drop),
            board.layers().map(drop),
            board.set_layers(2, &[]).map(drop),
            board.layer_name("BL_F_Cu").map(drop),
            board.layer_by_name("F.Cu").map(drop),
            board.rules().map(drop),
            board.set_rules(&m("board.BoardDesignRules")).map(drop),
            board.custom_rules().map(drop),
            board.graphics_defaults().map(drop),
            board.plot_settings().map(drop),
            board.origin(true).map(drop),
            board.embedded_files().map(drop),
            board.flip(ids, false).map(drop),
            board.place("L", "N", [0.0; 2], 0.0, false).map(drop),
            board.import_netlist(Path::new("a"), &options).map(drop),
            board.update_from_schematic(&schematic, &options).map(drop),
            board.visible_layers().map(drop),
            board.active_layer().map(drop),
            board.mark("DRS_WARNING", "", [0.0; 2], &[]).map(drop),
            board.footprints().map(drop),
            board.move_footprints(&[("aa-1", [0.0; 2], None)]).map(drop),
            board.check().map(drop),
            schematic.check().map(drop),
            schematic.sheets().map(drop),
            schematic.nets(&[]).map(drop),
            schematic.design().map(drop),
            schematic.place("L", "N", [0.0; 2], 0, 1, None).map(drop),
            project.net_classes().map(drop),
            project.class_assignments().map(drop),
            project.text_variables().map(drop),
            client
                .open_document(Path::new("a"), "DOCTYPE_PCB")
                .map(drop),
            client.run_action("x").map(drop),
            client.program("x").map(drop),
            client.plugin_settings("x").map(drop),
            client.paths().map(drop),
            client.text_shapes(&[]).map(drop),
            client.load_libraries(&[LibraryType::Symbol]),
            client.library_items(LibraryType::Symbol, &[]).map(drop),
            client.search_libraries(LibraryType::Symbol, "").map(drop),
            client
                .library_definitions(LibraryType::Symbol, &[], None)
                .map(drop),
        ];
        for (i, e) in calls.into_iter().enumerate() {
            assert!(
                matches!(e, Err(ApiError::UnexpectedAnswer(_))),
                "{i} {bare}: {e:?}"
            );
        }
        // An answer nobody reads may be any.
        board.save().unwrap();
        board.clear_selection().unwrap();
    }
}

/// KT-LIVE-2.5
#[test]
fn names_from_outside_are_checked() {
    let kicad = Fake::new(|command| match command.kind() {
        // Layer 3, `BL_F_Cu`, and 200, which this version has no name for.
        "GetVisibleLayers" => {
            Give(Message::decode("board.commands.BoardLayers", &[0x0a, 3, 3, 0xc8, 1]).unwrap())
        }
        _ => basic(command),
    });
    let client = kicad.client();
    let board = client.board().unwrap();
    let schematic = client.schematic().unwrap();
    let layers = board.visible_layers().unwrap();
    assert_eq!(layers, ["BL_F_Cu", "200"]);
    let names: Vec<_> = layers.iter().map(String::as_str).collect();
    board.show_layers(&names).unwrap();
    assert_eq!(kicad.last("SetVisibleLayers").enums("layers"), layers);

    kicad.sent();
    let bad = &["KOT_PCB_TRAK"][..];
    let errors = [
        board.items(bad).map(drop),
        board.selection(bad).map(drop),
        board.items_by_net(&[], bad).map(drop),
        board.items_by_class(&[], bad).map(drop),
        board.connected(&[], bad).map(drop),
        schematic.nets(bad).map(drop),
        client.documents("PCB").map(drop),
        client.refresh("PCB"),
        client.open_document(Path::new("a"), "PCB").map(drop),
        board.show_layers(&["F.Cu"]),
        board.set_layers(2, &["F.Cu"]).map(drop),
        board.set_active_layer("F.Cu"),
        board.layer_name("F.Cu").map(drop),
        board.pad_outlines(&[], "F.Cu").map(drop),
        board.pads_on_layers(&[], &["F.Cu"]).map(drop),
        board.mark("bad", "", [0.0; 2], &[]).map(drop),
        board.set_rules(&m("board.types.Track")).map(drop),
    ];
    for (i, e) in errors.iter().enumerate() {
        assert!(matches!(e, Err(ApiError::Invalid(_))), "{i}: {e:?}");
    }
    let text = errors[0].as_ref().unwrap_err().to_string();
    assert!(
        text.contains("KOT_PCB_TRAK is no common.types.KiCadObjectType"),
        "{text}"
    );
    assert_eq!(kicad.sent(), Vec::<String>::new());
}

/// KT-LIVE-2.6
#[test]
fn relative_paths_start_at_the_callers_folder() {
    let kicad = Fake::new(|command| match command.kind() {
        "ImportNetlist" => Give(m("board.commands.ImportNetlistResponse")),
        "OpenDocument" | "CreateDocument" => {
            Give(m("common.commands.OpenDocumentResponse").with("document", board_spec()))
        }
        _ => basic(command),
    });
    let client = kicad.client();
    let board = client.board().unwrap();
    let here = std::env::current_dir().unwrap();
    let full = |name: &str| here.join(name).to_str().unwrap().to_owned();
    let options = ImportOptions::default();
    board.import_netlist(Path::new("a.net"), &options).unwrap();
    let sent = kicad.last("ImportNetlist");
    assert_eq!(sent.text("netlist_path"), full("a.net"));
    let file = Path::new("b.kicad_pcb");
    client.open_document(file, "DOCTYPE_PCB").unwrap();
    assert_eq!(kicad.last("OpenDocument").text("path"), full("b.kicad_pcb"));
    client.create_document(file, "DOCTYPE_PCB").unwrap();
    let sent = kicad.last("CreateDocument");
    assert_eq!(sent.text("path"), full("b.kicad_pcb"));
    // A name the API has no form for would become another one.
    let odd: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(b"/tmp/a\xff.net");
    kicad.sent();
    let odd = Path::new(odd);
    assert!(board.import_netlist(odd, &options).is_err());
    assert!(board.save_copy(odd, true, false).is_err());
    assert!(client.open_document(odd, "DOCTYPE_PCB").is_err());
    assert_eq!(kicad.sent(), Vec::<String>::new());
}

#[test]
fn identifiers_compare_without_case() {
    let kicad = Fake::new(items);
    let board = kicad.client().board().unwrap();
    board.delete(&["AA-1"]).unwrap();
}

/// The open connections to the stand-in, counted on its side by the threads that serve them.
#[test]
fn a_kicad_that_hangs_costs_no_connections() {
    let open = Arc::new(AtomicU32::new(0));
    let path = std::env::temp_dir().join(format!("kt-r8-mute-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let count = open.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let count = count.clone();
            count.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let answer = |command: &Message| match command.kind() {
                    "Ping" => Hang,
                    _ => basic(command),
                };
                serve(stream.unwrap(), &answer, &Log::default());
                count.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    let options = Options {
        timeout: Duration::from_secs(60),
        ..Options::default()
    };
    let client = Client::open(&path, options).unwrap();
    for _ in 0..40 {
        let ping = m("common.commands.Ping");
        let e = client.call_within(&ping, Duration::from_millis(5));
        assert!(e.is_err());
    }
    drop(client);
    let end = Instant::now() + Duration::from_secs(60);
    while open.load(Ordering::SeqCst) > 0 {
        let left = open.load(Ordering::SeqCst);
        assert!(Instant::now() < end, "{left} connections stay open");
        // anti-slop: allow(sleep-in-test) -- asks again until the limit above
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_wait_may_have_no_end() {
    let kicad = Fake::new(|command| match command.kind() {
        "GetLibraryStatuses" => Give(m("common.commands.LibraryStatusResponse")),
        _ => basic(command),
    });
    let options = Options {
        busy_wait: Duration::MAX,
        timeout: Duration::MAX,
        ..Options::default()
    };
    let client = Client::open(&kicad.path, options).unwrap();
    let kinds = &[LibraryType::Symbol];
    client.wait_for_libraries(kinds, Duration::MAX).unwrap();
}

/// KT-LIVE-1.5
#[test]
fn every_client_has_its_own_name() {
    let kicad = Fake::new(basic);
    let (a, b) = (kicad.client(), kicad.client());
    kicad.log.lock().unwrap().clear();
    a.version().unwrap();
    b.version().unwrap();
    a.version().unwrap();
    let log = kicad.log.lock().unwrap();
    let start = format!("kicad-tools {}-", std::process::id());
    assert!(log.iter().all(|l| l.0.starts_with(&start)));
    assert_ne!(log[0].0, log[1].0);
    assert_eq!(log[0].0, log[2].0);
}

#[test]
fn an_answer_over_the_limit_says_so() {
    let kicad = Fake::new(|command| match command.kind() {
        "SaveDocumentToString" => Head(70 << 20),
        _ => basic(command),
    });
    let e = kicad.client().board().unwrap().to_text().unwrap_err();
    let text = e.to_string();
    assert!(text.contains("has 70 MiB"), "{text}");
    assert!(text.contains("limit is 64 MiB"), "{text}");
}

#[test]
fn a_schematic_without_a_project_has_no_file() {
    let kicad = Fake::new(|command| match command.kind() {
        "GetOpenDocuments" => {
            documents(m("common.types.DocumentSpecifier").with("type", "DOCTYPE_SCHEMATIC"))
        }
        _ => basic(command),
    });
    assert_eq!(kicad.client().schematic().unwrap().path(), None);
}

/// A sheet with a label and, when it names one, a sheet below it.
fn sheet(label: &str, child: Option<(&str, &str)>) -> String {
    let child = child.map_or(String::new(), |(id, file)| {
        format!(
            r#"(sheet (at 10 10) (size 10 10) (uuid "{id}")
                (property "Sheetname" "Sub {id}" (at 0 0 0))
                (property "Sheetfile" "{file}" (at 0 0 0)))"#
        )
    });
    format!(
        r#"(kicad_sch (version 20250610) (generator "e") (uuid "u-{label}") (lib_symbols)
            (label "{label}" (at 20 20 0) (uuid "l-{label}")) {child})"#
    )
}

/// KT-LIVE-3.2: `middle` and `inner` are the names of the sheets below the root.
fn labels(dir: &Path, middle: &str, inner: &str) -> (Vec<PathBuf>, Vec<String>, Vec<String>) {
    let (folder, first, second) = (
        dir.to_str().unwrap().to_owned(),
        middle.to_owned(),
        inner.to_owned(),
    );
    let kicad = Fake::new(move |command| match command.kind() {
        "GetOpenDocuments" => documents(
            m("common.types.DocumentSpecifier")
                .with("type", "DOCTYPE_SCHEMATIC")
                .with("project.name", "p")
                .with("project.path", folder.as_str()),
        ),
        "GetSchematicHierarchy" => {
            let node = |id: &str, file: &str| {
                let id = m("common.types.KIID").with("value", id);
                m("schematic.types.SheetInstance")
                    .with("filename", file)
                    .with("path", m("common.types.SheetPath").with_all("path", [id]))
            };
            let inner = node("s2", &second);
            let middle = node("s1", &first).with_all("children", [inner]);
            let root = node("r", "p.kicad_sch").with_all("children", [middle]);
            Give(
                m("schematic.commands.SchematicHierarchyResponse")
                    .with_all("top_level_sheets", [root]),
            )
        }
        "SaveDocumentToString" => {
            let path = command.message("document.sheet_path").unwrap();
            let text = match path.messages("path").next().unwrap().text("value") {
                "r" => sheet("OPEN0", Some(("s1", &first))),
                "s1" => sheet("OPEN1", Some(("s2", &second))),
                _ => sheet("OPEN2", None),
            };
            Give(m("common.commands.SavedDocumentResponse").with("contents", text))
        }
        _ => basic(command),
    });
    let schematic = kicad.client().schematic().unwrap();
    let files = schematic.files().unwrap().into_keys().collect();
    let design = schematic.design().unwrap();
    let shown = format!("{:?}", design.schematic.unwrap());
    let labels = ["OPEN0", "OPEN1", "OPEN2", "SAVED"].into_iter();
    let labels = labels.filter(|l| shown.contains(l)).map(str::to_owned);
    let codes = design.diagnostics.iter().map(|d| d.code.clone());
    (
        files,
        labels.collect(),
        codes.filter(|c| c.contains("sheet")).collect(),
    )
}

/// KT-LIVE-3.2
#[test]
fn a_design_has_the_open_sheets_whatever_they_are_named_from() {
    let dir = fixture::Fixture::new();
    std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
    for file in ["p.kicad_sch", "sub/x.kicad_sch", "sub/deep/y.kicad_sch"] {
        std::fs::write(dir.join(file), sheet("SAVED", None)).unwrap();
    }
    let full = dir.to_str().unwrap();
    let (abs1, abs2) = (
        format!("{full}/sub/x.kicad_sch"),
        format!("{full}/sub/../sub/deep/y.kicad_sch"),
    );
    let upwards = format!(
        "${{KIPRJMOD}}/../{}/sub/deep/y.kicad_sch",
        dir.file_name().unwrap().to_str().unwrap()
    );
    let expected: Vec<PathBuf> = ["p.kicad_sch", "sub/deep/y.kicad_sch", "sub/x.kicad_sch"]
        .map(PathBuf::from)
        .to_vec();
    for middle in ["sub/x.kicad_sch", &abs1, "${KIPRJMOD}/sub/x.kicad_sch"] {
        for inner in [
            "deep/y.kicad_sch",
            r"deep\y.kicad_sch",
            &abs2,
            "${KIPRJMOD}/sub/deep/y.kicad_sch",
        ] {
            let (files, labels, codes) = labels(&dir, middle, inner);
            assert_eq!(files, expected, "{middle} {inner}");
            assert_eq!(labels, ["OPEN0", "OPEN1", "OPEN2"], "{middle} {inner}");
            assert!(codes.is_empty(), "{middle} {inner}: {codes:?}");
        }
    }
    // Out of the project's folder and back: found, whatever the path of the file is called.
    let (_, found, codes) = labels(&dir, "sub/x.kicad_sch", &upwards);
    assert_eq!(found, ["OPEN0", "OPEN1", "OPEN2"]);
    assert!(codes.is_empty(), "{codes:?}");
}

/// KT-LIVE-1.2: a script in the place of an older kicad-cli.
#[test]
fn a_server_that_is_too_old_is_told_at_once() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no python3 to pose as kicad-cli");
        return;
    }
    let dir = fixture::Fixture::new();
    let cli = dir.join("kicad-cli");
    let version = m("common.commands.GetVersionResponse")
        .with("version.major", 10)
        .with("version.full_version", "10.0.1");
    let reply = m("common.ApiResponse")
        .with("status.status", "AS_OK")
        .with("message", version.pack())
        .encode();
    let script = format!(
        r#"#!/usr/bin/env python3
import socket, sys, struct
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[3]); s.listen(5)
R = bytes({reply:?})
def read(c, n):
    d = b""
    while len(d) < n: d += c.recv(n - len(d)) or sys.exit()
    return d
while True:
    c, _ = s.accept(); read(c, 8); c.sendall(b"\0SP\0\0\x31\0\0")
    d = read(c, struct.unpack(">Q", read(c, 9)[1:])[0])
    c.sendall(b"\x01" + struct.pack(">Q", len(R) + 4) + d[:4] + R); c.close()
"#
    );
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let start = Instant::now();
    let e = Server::start(&cli, None).unwrap_err();
    let took = start.elapsed();
    let version = "10.0.1".into();
    assert_eq!(
        e,
        ApiError::TooOld {
            version,
            needed: 11
        }
    );
    assert!(took < Duration::from_secs(45), "{took:?}");
}
