//! A stand-in for KiCad on a socket: a project folder with its open documents. No KiCad runs here.
#![allow(dead_code, missing_docs, reason = "each test file uses its own part")]
use std::borrow::Borrow;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{Client, Options};
pub use serde_json::{Value as Json, json};

pub fn m(name: &str) -> Message {
    Message::new(name)
}

#[derive(Default, Clone)]
pub struct World {
    pub folder: PathBuf,
    pub settings: PathBuf,
    pub stock: PathBuf,
    pub name: String,
    /// What the open board and the open sheets hold; `None` is not open.
    pub board: Option<String>,
    /// File name as the parent has it, page, text; the first is the root.
    pub sheets: Vec<(String, String, String)>,
    pub modified: bool,
    pub footprints: Vec<Message>,
    pub cli: PathBuf,
    /// Whether it has a selection (a window).
    pub window: bool,
}
pub type Shared = Arc<Mutex<World>>;

fn doc(w: &World, kind: &str) -> Message {
    let d = m("common.types.DocumentSpecifier")
        .with("type", kind)
        .with("project.name", w.name.as_str())
        .with("project.path", w.folder.to_str().unwrap());
    if kind == "DOCTYPE_PCB" {
        d.with("board_filename", format!("{}.kicad_pcb", w.name))
    } else {
        d
    }
}

pub fn answer(w: &World, c: &Message) -> Result<Message, &'static str> {
    Ok(match c.kind() {
        "GetVersion" => m("common.commands.GetVersionResponse").with("version.major", 11),
        "GetOpenDocuments" => {
            let kind = c.enumeration("type");
            let open = if kind == "DOCTYPE_PCB" {
                w.board.is_some()
            } else {
                !w.sheets.is_empty()
            };
            m("common.commands.GetOpenDocumentsResponse")
                .with_all("documents", open.then(|| doc(w, &kind)))
        }
        "GetPaths" => m("common.commands.GetPathsResponse").with_all(
            "paths",
            [
                ("PATH_USER_SETTINGS", w.settings.clone()),
                ("PATH_STOCK_SYMBOLS", w.stock.join("symbols")),
                ("PATH_STOCK_FOOTPRINTS", w.stock.join("footprints")),
                ("PATH_STOCK_TEMPLATES", w.stock.join("template")),
                ("PATH_USER_TEMPLATES", w.settings.join("user/template")),
            ]
            .map(|(k, p)| {
                m("common.commands.PathEntry")
                    .with("type", k)
                    .with("path", p.to_str().unwrap())
            }),
        ),
        "GetDocumentModifiedState" => m("common.commands.GetDocumentModifiedStateResponse").with(
            "state",
            if w.modified {
                "DMS_MODIFIED"
            } else {
                "DMS_UNMODIFIED"
            },
        ),
        "SaveDocumentToString" => {
            let text = if c.enumeration("document.type") == "DOCTYPE_PCB" {
                w.board.clone().unwrap()
            } else {
                let id = c
                    .messages("document.sheet_path.path")
                    .last()
                    .map_or("s0", |k| k.text("value"));
                w.sheets[id[1..].parse::<usize>().unwrap()].2.clone()
            };
            m("common.commands.SavedDocumentResponse").with("contents", text)
        }
        "GetSchematicHierarchy" => {
            let one = |i: usize| {
                let (file, page, _) = &w.sheets[i];
                let mut ids = vec![m("common.types.KIID").with("value", "s0")];
                if i > 0 {
                    ids.push(m("common.types.KIID").with("value", format!("s{i}")));
                }
                m("schematic.types.SheetInstance")
                    .with("filename", file.as_str())
                    .with("page_number", page.as_str())
                    .with("name", format!("S{i}"))
                    .with(
                        "path.path_human_readable",
                        if i == 0 {
                            "/".into()
                        } else {
                            format!("/S{i}/")
                        },
                    )
                    .with_all("path.path", ids)
            };
            let root =
                one(0).with_all("children", (1..w.sheets.len()).map(one).collect::<Vec<_>>());
            m("schematic.commands.SchematicHierarchyResponse").with_all("top_level_sheets", [root])
        }
        "GetKiCadBinaryPath" => {
            m("common.commands.PathResponse").with("path", w.cli.to_str().unwrap())
        }
        "GetSelection" if !w.window => return Err("AS_UNHANDLED"),
        "GetSelection" => m("common.commands.SelectionResponse"),
        "GetItems" => m("common.commands.GetItemsResponse")
            .with("status", "IRS_OK")
            .with_all(
                "items",
                if c.enums("types").iter().any(|t| t == "KOT_PCB_FOOTPRINT") {
                    w.footprints.iter().map(Message::pack).collect()
                } else {
                    vec![]
                },
            ),
        "GetItemsById" => m("common.commands.GetItemsResponse").with("status", "IRS_OK"),
        // Only what is there has a box.
        "GetBoundingBox" => {
            let known: Vec<_> = c
                .messages("items")
                .filter(|i| i.text("value").starts_with("fp-"))
                .cloned()
                .collect();
            let boxes: Vec<_> = known
                .iter()
                .map(|_| {
                    m("common.types.Box2")
                        .with("position.x_nm", 10_000_000)
                        .with("position.y_nm", 10_000_000)
                        .with("size.x_nm", 1_000_000)
                        .with("size.y_nm", 1_000_000)
                })
                .collect();
            m("common.commands.GetBoundingBoxResponse")
                .with_all("items", known)
                .with_all("boxes", boxes)
        }
        "RevertDocument" => m("google.protobuf.Empty"),
        "ReloadLibrary" => m("common.types.LibraryCommandStatus").with("code", "LCS_OK"),
        _ => return Err("AS_UNIMPLEMENTED"),
    })
}

fn serve(mut s: UnixStream, f: &dyn Fn(&Message) -> Result<Message, &'static str>) {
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
        match f(&command) {
            Ok(done) => {
                reply
                    .set("status.status", "AS_OK")
                    .set("message", done.pack());
            }
            Err(status) => {
                reply
                    .set("status.status", status)
                    .set("status.error_message", command.kind());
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

pub fn listen(
    path: &Path,
    f: impl Fn(&Message) -> Result<Message, &'static str> + Send + Sync + 'static,
) {
    let listener = UnixListener::bind(path).unwrap();
    let f = Arc::new(f);
    for s in listener.incoming() {
        let f = f.clone();
        std::thread::spawn(move || serve(s.unwrap(), &*f));
    }
}

/// A folder `<root>/work/proj` with a project `a`, and `<root>/settings`, `<root>/stock`.
pub struct Case {
    pub root: PathBuf,
    pub world: Shared,
    pub kicad: Toolbox,
}

impl Case {
    pub fn new(name: &str) -> Self {
        Self::with(name, "proj")
    }
    pub fn with(name: &str, folder: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("round8-ltl-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("work").join(folder);
        for d in [
            &folder,
            &root.join("settings"),
            &root.join("stock/footprints"),
            &root.join("stock/symbols"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(folder.join("a.kicad_pro"), "{}").unwrap();
        let world = World {
            folder,
            settings: root.join("settings"),
            stock: root.join("stock"),
            name: "a".into(),
            board: Some(EMPTY_BOARD.into()),
            window: true,
            ..World::default()
        };
        std::fs::write(world.folder.join("a.kicad_pcb"), EMPTY_BOARD).unwrap();
        let world = Arc::new(Mutex::new(world));
        let socket = root.join(format!("s{}", COUNT.fetch_add(1, Ordering::Relaxed)));
        let (w, at) = (world.clone(), socket.clone());
        std::thread::spawn(move || listen(&at, move |c| answer(&w.lock().unwrap(), c)));
        let options = Options {
            timeout: Duration::from_secs(20),
            ..Options::default()
        };
        let mut client = Client::open(&socket, options.clone());
        for _ in 0..50 {
            if client.is_ok() {
                break;
            }
            // anti-slop: allow(sleep-in-test) -- tries again, 50 times at most
            std::thread::sleep(Duration::from_millis(20));
            client = Client::open(&socket, options.clone());
        }
        Self {
            root,
            world,
            kicad: Toolbox::new(vec![client.unwrap()]),
        }
    }
    pub fn dir(&self) -> PathBuf {
        self.root.join("work/proj")
    }
    pub fn at(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }
    pub fn put(&self, name: &str, text: impl AsRef<[u8]>) {
        let p = self.at(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at(name)).unwrap_or_else(|e| format!("<{e}>"))
    }
    pub fn call(&self, name: &str, args: impl Borrow<Json>) -> Result<Json, String> {
        let args = args.borrow();
        let r = self.kicad.call(name, args).map_err(|e| e.to_string());
        if let Err(e) = &r {
            println!("{name} {args}: {e}");
        }
        r
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub const EMPTY_BOARD: &str = "(kicad_pcb (version 20260101) (generator \"x\") (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal)) (net 0 \"\"))\n";
pub fn table(kind: &str, rows: &[(&str, &str, &str)]) -> String {
    let rows: Vec<_> = rows
        .iter()
        .map(|(n, t, u)| {
            format!("  (lib (name \"{n}\")(type \"{t}\")(uri \"{u}\")(options \"\")(descr \"\"))\n")
        })
        .collect();
    format!("({kind}_lib_table\n  (version 7)\n{})\n", rows.concat())
}
pub fn print(name: &str) -> String {
    format!(
        "(footprint \"{name}\"\n\t(version 20241229)\n\t(generator \"x\")\n\t(layer \"F.Cu\")\n\t(property \"Value\" \"{name}\" (at 0 0 0) (layer \"F.Fab\"))\n\t(pad \"1\" smd rect (at 0 0) (size 1 1) (layers \"F.Cu\"))\n)\n"
    )
}
pub fn board_with(ids: &[&str]) -> String {
    let f: Vec<_> = ids.iter().enumerate().map(|(i, id)| format!("\t(footprint \"{id}\" (layer \"F.Cu\") (uuid \"fp-{i}\") (at 10 10) (property \"Reference\" \"R{i}\" (at 0 0 0) (layer \"F.SilkS\")) (pad \"1\" smd rect (at 0 0) (size 1 1) (layers \"F.Cu\")))\n")).collect();
    let f = f.concat();
    let b = EMPTY_BOARD.trim_end();
    format!("{}\n{f})\n", &b[..b.len() - 1])
}
pub fn sheet_with(symbols: &[(&str, &str)]) -> String {
    let s: Vec<_> = symbols.iter().enumerate().map(|(i, (id, fp))| format!("\t(symbol (lib_id \"{id}\") (at 10 10 0) (unit 1) (uuid \"sy-{i}\") (property \"Reference\" \"U{i}\" (at 0 0 0)) (property \"Footprint\" \"{fp}\" (at 0 0 0)))\n")).collect();
    let s = s.concat();
    format!(
        "(kicad_sch (version 20250114) (generator \"x\") (uuid \"r\") (paper \"A4\")\n\t(lib_symbols)\n{s})\n"
    )
}
pub fn symbols(version: &str, names: &[(&str, &str)]) -> String {
    let s: Vec<_> = names
        .iter()
        .map(|(n, more)| {
            format!(
                "\t(symbol \"{n}\"\n\t\t{more}\n\t\t(property \"Value\" \"{n}\" (at 0 0 0))\n\t)\n"
            )
        })
        .collect();
    let s = s.concat();
    format!("(kicad_symbol_lib\n\t(version {version})\n\t(generator \"x\")\n{s})\n")
}
