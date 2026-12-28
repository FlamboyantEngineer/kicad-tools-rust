//! The board tools against a stand-in for KiCad that keeps items and undo steps (KT-TOOLS-1 to 3).
//! No KiCad is needed.
#![cfg(all(feature = "live-tools", unix))]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use kicad_tools::live::ops::{self, FilletOptions, FilletReport, NotRounded, RepeatOptions, Step};
use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{ApiError, BurstBoard, Client, Options, geometry, item_id, vector};
use serde_json::{Value as Json, json};

// ---- The stand-in ----

/// What the stand-in has open, and what it was told.
#[derive(Default)]
struct World {
    items: Vec<Message>,
    /// The items at the start of the open undo step.
    before: Option<Vec<Message>>,
    made: u32,
    /// The commands that change something, or ask to.
    log: Vec<String>,
    /// Type and project of the open documents.
    documents: Vec<(&'static str, &'static str)>,
    /// Documents of this type are answered with this status.
    refuse: Option<(&'static str, &'static str)>,
    refuse_drop: bool,
    closed: bool,
    /// Two items that a shape without a net joins.
    bridge: Option<(&'static str, &'static str)>,
    /// The board as a file. When it is empty, the file has only which zones are locked.
    text: &'static str,
    /// The locked zones, which the API does not tell.
    locked: Vec<String>,
    /// The selection, when there is a window to select in.
    selected: Option<Vec<String>>,
    /// The model supplied by the footprint library.
    library_model: Option<Message>,
    board_model: Option<Message>,
    /// The version in words.
    version: &'static str,
    /// What becomes of tuning patterns.
    patterns: Patterns,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Patterns {
    #[default]
    Work,
    /// No teeth fit.
    Short,
    /// They come too near to something.
    Clash,
}

const TYPES: [(&str, &str); 10] = [
    ("TuningPattern", "KOT_PCB_GENERATOR"),
    ("Track", "KOT_PCB_TRACE"),
    ("Arc", "KOT_PCB_ARC"),
    ("Via", "KOT_PCB_VIA"),
    ("Zone", "KOT_PCB_ZONE"),
    ("FootprintInstance", "KOT_PCB_FOOTPRINT"),
    ("Group", "KOT_PCB_GROUP"),
    ("BoardGraphicShape", "KOT_PCB_SHAPE"),
    ("Field", "KOT_PCB_FIELD"),
    ("Pad", "KOT_PCB_PAD"),
];

fn m(name: &str) -> Message {
    Message::new(name)
}

impl World {
    fn ids(command: &Message, field: &str) -> Vec<String> {
        let ids = command.messages(field);
        ids.map(|i| i.text("value").to_owned()).collect()
    }

    fn place(&self, id: &str) -> usize {
        let found = self.items.iter().position(|i| item_id(i) == id);
        found.unwrap_or_else(|| panic!("no item {id}"))
    }

    /// The items and what is in footprints.
    fn all(&self) -> Vec<Message> {
        let mut all = self.items.clone();
        for item in self
            .items
            .iter()
            .filter(|i| i.kind() == "FootprintInstance")
        {
            all.extend(item.message("reference_field").cloned());
            all.extend(
                item.messages("definition.items")
                    .filter_map(Message::unpack),
            );
        }
        all
    }

    /// Takes the teeth of a pattern away and lays the straight track again, also when they are gone already.
    fn straighten(&mut self, pattern: &str) {
        let Some(place) = self.items.iter().position(|i| item_id(i) == pattern) else {
            return;
        };
        let old = self.items[place].clone();
        if old.kind() != "TuningPattern" || old.messages("members").count() == 0 {
            return;
        }
        let members: Vec<String> = Self::ids(&old, "members");
        self.items
            .retain(|i| !members.iter().any(|id| id == item_id(i)));
        let place = self.place(pattern);
        self.items[place].clear("members");
        self.made += 1;
        let ends = ["origin", "end"].map(|f| old.message(f).unwrap().clone());
        let [start, end] = ends;
        let net = &old.messages("custom_properties").next().unwrap();
        let line = track(
            &format!("base-{}", self.made),
            net.text("value"),
            [0.0; 2],
            [0.0; 2],
        );
        self.items.push(line.with("start", start).with("end", end));
    }

    /// What KiCad makes of a pattern on a track along x: here it is one tooth that is as high as it has to be.
    fn tuned(&mut self, item: Message) -> Message {
        if item.kind() != "TuningPattern" {
            return item;
        }
        self.straighten(item_id(&item));
        let [from, to] = ["origin", "end"].map(|f| geometry::point(item.message(f).unwrap()));
        // KiCad takes what lies in one line together.
        let ends = |i: &Message| ["start", "end"].map(|f| geometry::point(i.message(f).unwrap()));
        let level = |i: &Message| i.kind() == "Track" && ends(i).iter().all(|at| at[1] == from[1]);
        let under = |i: &&Message| {
            let [a, b] = ends(i).map(|at| at[0]);
            level(i) && (a.min(b)..=a.max(b)).contains(&i64::midpoint(from[0], to[0]))
        };
        let base = self.items.iter().find(|i| i.kind() == "Track" && under(i));
        let mut base = base.expect("a track under it").clone();
        let net = base.text("net.name").to_owned();
        let all = |i: &Message| i.kind() == "Track" && i.text("net.name") == net && level(i);
        let line = self.items.iter().filter(|i| all(i)).flat_map(ends);
        let (min, max) = (line.clone().min().unwrap(), line.max().unwrap());
        for (field, [x, y]) in [("start", min), ("end", max)] {
            base.set(field, vector(x as f64 / 1e6, y as f64 / 1e6));
        }
        self.items.retain(|i| !all(i));
        let length = |i: &Message| {
            let [a, b] = ["start", "end"].map(|f| geometry::point(i.message(f).unwrap()));
            ((a[0] - b[0]) as f64).hypot((a[1] - b[1]) as f64)
        };
        let of_net = self
            .items
            .iter()
            .filter(|i| i.kind() == "Track" && i.text("net.name") == net);
        let now = (of_net.map(length).sum::<f64>() + length(&base)).round() as i64;
        let missing = item.int("target_length.opt") - now;
        let (status, high) = match missing {
            ..0 => ("TPS_TOO_LONG", 0),
            _ if self.patterns == Patterns::Short => ("TPS_TOO_SHORT", 0),
            _ => ("TPS_TUNED", missing / 2),
        };
        let [start, end] = ["start", "end"].map(|f| geometry::point(base.message(f).unwrap()));
        let [first, last] = if (start[0] < end[0]) == (from[0] < to[0]) {
            [start, end]
        } else {
            [end, start]
        };
        let corners = [
            first,
            from,
            [from[0], from[1] + high],
            [to[0], to[1] + high],
            to,
            last,
        ];
        let mut members = Vec::new();
        for (n, ends) in corners
            .windows(2)
            .enumerate()
            .filter(|(_, ends)| ends[0] != ends[1])
        {
            self.made += 1;
            let id = format!("made-{}", self.made);
            let [a, b] = [ends[0], ends[1]].map(|p| p.map(|v| v as f64 / 1e6));
            self.items.push(track(&id, &net, a, b));
            if (1..4).contains(&n) {
                members.push(m("common.types.KIID").with("value", id));
            }
        }
        let mut item = item;
        item.clear("members");
        item.clear("custom_properties");
        // The stand-in remembers the net there.
        let note = m("common.types.CustomProperty").with("value", net);
        let item = item
            .with_all("members", members)
            .with_all("custom_properties", [note])
            .with("state.status", status)
            .with("state.tuning_value", now + 2 * high);
        let place = self.place(item_id(&item));
        self.items[place] = item.clone();
        item
    }

    fn answer(&mut self, command: &Message) -> Result<Message, &'static str> {
        let items = |found: Vec<Message>| {
            m("common.commands.GetItemsResponse")
                .with("status", "IRS_OK")
                .with_all("items", found.iter().map(Message::pack))
        };
        let accepted = |answer: &str, field: &str, result: &str, done: &[Message]| {
            let one = |i: &Message| {
                m(result)
                    .with("status.code", "ISC_OK")
                    .with("item", i.pack())
            };
            m(answer)
                .with("status", "IRS_OK")
                .with_all(field, done.iter().map(one))
        };
        let kind = command.kind();
        if ["Commit", "Items", "Task", "Place", "Revert"]
            .iter()
            .any(|k| kind.contains(k))
            && !kind.starts_with("Get")
            || kind == "GetConnectedItems"
        {
            self.log.push(match kind {
                "EndCommit" => command.enumeration("action"),
                "RevertDocument" => format!("revert {}", command.enumeration("document.type")),
                _ => kind.to_owned(),
            });
        }
        Ok(match kind {
            "GetVersion" => m("common.commands.GetVersionResponse")
                .with("version.major", 11)
                .with("version.full_version", self.version),
            "GetOpenDocuments" => {
                let wanted = command.enumeration("type");
                if let Some((_, status)) = self.refuse.filter(|r| r.0 == wanted) {
                    return Err(status);
                }
                let open = self.documents.iter().filter(|d| d.0 == wanted);
                let open = open.map(|(kind, project)| {
                    m("common.types.DocumentSpecifier")
                        .with("type", *kind)
                        .with("project.name", *project)
                        .with("project.path", "/nowhere")
                        .with("board_filename", format!("{project}.kicad_pcb"))
                });
                m("common.commands.GetOpenDocumentsResponse").with_all("documents", open)
            }
            "BeginCommit" => {
                self.before = Some(self.items.clone());
                m("common.commands.BeginCommitResponse").with("id.value", "step")
            }
            "EndCommit" => {
                if command.enumeration("action") == "CMA_DROP" {
                    if self.refuse_drop {
                        return Err("AS_BUSY");
                    }
                    self.items = self.before.take().unwrap();
                }
                self.before = None;
                m("google.protobuf.Empty")
            }
            "GetItems" => {
                let wanted = command.enums("types");
                let fits = |i: &Message| {
                    let of_kind = TYPES.iter().find(|t| t.0 == i.kind());
                    of_kind.is_some_and(|t| wanted.iter().any(|w| w == t.1))
                };
                items(self.all().into_iter().filter(fits).collect())
            }
            "GetEmbeddedFiles" => {
                m("common.types.EmbeddedFiles").with_all("files", self.board_model.iter().cloned())
            }
            "GetItemsByNet" => {
                let nets: Vec<_> = command.messages("nets").map(|n| n.text("name")).collect();
                let wanted = command.enums("types");
                let fits = |i: &Message| {
                    let of_kind = TYPES.iter().find(|t| t.0 == i.kind());
                    of_kind.is_some_and(|t| wanted.iter().any(|w| w == t.1))
                        && nets.contains(&i.text("net.name"))
                };
                items(self.items.iter().filter(|i| fits(i)).cloned().collect())
            }
            "GetItemsById" => {
                let ids = Self::ids(command, "items");
                let found = |i: &Message| ids.iter().any(|id| id == item_id(i));
                items(self.all().into_iter().filter(found).collect())
            }
            "CreateItems" => {
                let mut done = Vec::new();
                for item in command.messages("items") {
                    self.made += 1;
                    let id = format!("new-{}", self.made);
                    let item = item.unpack().unwrap().with("id.value", id);
                    self.items.push(item.clone());
                    done.push(self.tuned(item));
                }
                accepted(
                    "common.commands.CreateItemsResponse",
                    "created_items",
                    "common.commands.ItemCreationResult",
                    &done,
                )
            }
            "UpdateItems" => {
                let mut done: Vec<_> = command
                    .messages("items")
                    .filter_map(Message::unpack)
                    .collect();
                for item in &mut done {
                    let place = self.place(item_id(item));
                    // KiCad 11.0.0-rc1 unlocks a zone that is updated.
                    self.locked.retain(|id| id != item_id(item));
                    self.items[place] = item.clone();
                    *item = self.tuned(item.clone());
                }
                accepted(
                    "common.commands.UpdateItemsResponse",
                    "updated_items",
                    "common.commands.ItemUpdateResult",
                    &done,
                )
            }
            "FlipItems" => {
                let mut done = Vec::new();
                for id in Self::ids(command, "items") {
                    let place = self.place(&id);
                    let front = self.items[place].enumeration("layer") == "BL_F_Cu";
                    let layer = if front { "BL_B_Cu" } else { "BL_F_Cu" };
                    done.push(self.items[place].set("layer", layer).clone());
                }
                accepted(
                    "board.commands.FlipItemsResponse",
                    "flipped_items",
                    "board.commands.ItemFlipResult",
                    &done,
                )
            }
            "DeleteItems" => {
                let ids = Self::ids(command, "item_ids");
                for id in &ids {
                    self.straighten(id);
                }
                self.items
                    .retain(|i| !ids.iter().any(|id| id == item_id(i)));
                let done = ids.iter().map(|id| {
                    m("common.commands.ItemDeletionResult")
                        .with("status", "IDS_OK")
                        .with("id.value", id.as_str())
                });
                m("common.commands.DeleteItemsResponse")
                    .with("status", "IRS_OK")
                    .with_all("deleted_items", done)
            }
            "GetNets" => {
                let nets = ["", "GND", "VCC", "CH1_A", "CH1_B", "CH2_A", "CH2_B"];
                let nets = nets.map(|n| m("board.types.Net").with("name", n));
                m("board.commands.NetsResponse").with_all("nets", nets)
            }
            "GetNetClassForNets" => {
                let class = m("common.project.NetClass")
                    .with("name", "Default")
                    .with("board.track_width.value_nm", 200_000)
                    .with("board.via_stack", stack(0.6, 0.3));
                let entry = "board.commands.NetClassForNetsResponse.ClassesEntry";
                let classes = command.messages("net").map(|n| {
                    m(entry)
                        .with("key", n.text("name"))
                        .with("value", class.clone())
                });
                m("board.commands.NetClassForNetsResponse").with_all("classes", classes)
            }
            "GetBoundingBox" => {
                let mut reply = m("common.commands.GetBoundingBoxResponse");
                let all = self.all();
                for id in Self::ids(command, "items") {
                    let item = all.iter().find(|i| item_id(i) == id);
                    let Some([left, top, right, bottom]) = item.and_then(extent) else {
                        continue;
                    };
                    reply.push("items", m("common.types.KIID").with("value", id));
                    reply.push(
                        "boxes",
                        m("common.types.Box2")
                            .with("position.x_nm", left)
                            .with("position.y_nm", top)
                            .with("size.x_nm", right - left)
                            .with("size.y_nm", bottom - top),
                    );
                }
                reply
            }
            "PlaceFootprintFromLibrary" => {
                self.made += 1;
                let pads = vec![
                    pad("p-1", "1", "", [10.0, 10.0]),
                    pad("p-3", "3", "", [14.0, 10.0]),
                ];
                let id = format!("placed-{}", self.made);
                let mut placed = footprint(&id, "REF**", [10.0, 10.0], pads);
                placed.push("definition.items", field("MPN", "FROM-LIBRARY").pack());
                placed.push("definition.items", field("Series", "LIBRARY").pack());
                if let Some(file) = &self.library_model {
                    let url = format!("kicad-embed://{}", file.text("name"));
                    let model = m("board.types.Footprint3DModel").with("filename", url);
                    placed.push("definition.items", model.pack());
                    placed.push("embedded_files.files", file.clone());
                }
                self.items.push(placed.clone());
                m("common.commands.ItemCreationResult").with("item", placed.pack())
            }
            "GetBoardOrigin" => vector(0.0, 0.0),
            "SaveDocumentToString" => {
                let zone = |id: &String| format!("(zone (locked yes) (uuid \"{id}\"))");
                let zones: Vec<_> = self.locked.iter().map(zone).collect();
                let locks = format!("(kicad_pcb {})", zones.join(" "));
                let text = if self.text.is_empty() {
                    &locks
                } else {
                    self.text
                };
                m("common.commands.SavedDocumentResponse").with("contents", text)
            }
            "GetBoardEnabledLayers" => m("board.commands.BoardEnabledLayersResponse")
                .with("copper_layer_count", 4)
                .with_all(
                    "layers",
                    [
                        "BL_F_Cu",
                        "BL_In1_Cu",
                        "BL_In2_Cu",
                        "BL_B_Cu",
                        "BL_F_SilkS",
                        "BL_Edge_Cuts",
                    ],
                ),
            "GetSelection" | "AddToSelection" | "ClearSelection" => {
                let Some(selected) = &mut self.selected else {
                    return Err("AS_UNHANDLED");
                };
                match kind {
                    "AddToSelection" => selected.extend(Self::ids(command, "items")),
                    "ClearSelection" => selected.clear(),
                    _ => {}
                }
                let selected = selected.clone();
                let found = |i: &Message| selected.iter().any(|id| id == item_id(i));
                let found = self.items.iter().filter(|i| found(i)).map(Message::pack);
                m("common.commands.SelectionResponse").with_all("items", found)
            }
            "RunAction" => {
                assert_eq!(command.text("action"), "pcbnew.EditorControl.lock");
                self.locked.extend(self.selected.clone().unwrap());
                m("common.commands.RunActionResponse").with("status", "RAS_OK")
            }
            "GetBoardDesignRules" => m("board.commands.BoardDesignRulesResponse")
                .with("rules", m("board.BoardDesignRules")),
            "RevertDocument" => m("google.protobuf.Empty"),
            "GetDrcTaskResult" => {
                let mut found = m("board.tasks.DrcTaskResult");
                let pattern = self.items.iter().find(|i| i.kind() == "TuningPattern");
                if let Some(pattern) = pattern.filter(|_| self.patterns == Patterns::Clash) {
                    let marker = m("board.DrcMarker")
                        .with("severity", "RS_ERROR")
                        .with("error_type", "DRCET_CLEARANCE");
                    let members = pattern.messages("members").cloned();
                    found.push("violations", marker.with_all("items", members));
                }
                found
            }
            "StartDrcTask" | "StartRefillZonesTask" => {
                m("common.tasks.StartTaskResponse").with("token.value", "task")
            }
            "GetTaskStatus" => m("common.tasks.TaskStatusResponse").with("state", "TS_COMPLETED"),
            "GetDocumentModifiedState" => m("common.commands.GetDocumentModifiedStateResponse")
                .with("state", "DMS_UNMODIFIED"),
            "GetConnectedItems" => {
                let asked = Self::ids(command, "items");
                let all = self.all();
                let is_asked = |i: &Message| asked.iter().any(|a| a == item_id(i));
                let from: Vec<_> = all.iter().filter(|i| is_asked(i)).collect();
                let from: Vec<_> = from.into_iter().filter_map(contacts).collect();
                let touches = |i: &&Message| {
                    contacts(i).is_some_and(|(net, ends)| {
                        from.iter()
                            .any(|(n, at)| *n == net && ends.iter().any(|e| at.contains(e)))
                    })
                };
                let mut next: Vec<_> = all.iter().filter(touches).cloned().collect();
                if let Some((one, other)) = self.bridge {
                    let is = |id: &str| asked.iter().any(|a| a == id);
                    if is(one) || is(other) {
                        next.push(m("board.types.BoardGraphicShape").with("id.value", "bridge"));
                    }
                    if is("bridge") {
                        next.extend(
                            all.iter()
                                .filter(|i| [one, other].contains(&item_id(i)))
                                .cloned(),
                        );
                    }
                }
                items(next)
            }
            "GetBoardLayerByName" => return Err("AS_BAD_REQUEST"),
            _ => return Err("AS_UNHANDLED"),
        })
    }
}

/// The net of an item that is copper, and where it ends.
fn contacts(item: &Message) -> Option<(String, Vec<[i64; 2]>)> {
    if !["Track", "Via", "Pad"].contains(&item.kind()) {
        return None;
    }
    let ends = ["position", "start", "end"].into_iter();
    let ends = ends.filter(|f| item.has_field(f));
    let ends = ends.filter_map(|f| item.message(f).map(geometry::point));
    Some((item.text("net.name").to_owned(), ends.collect()))
}

/// The box of an item in nanometres, without the width of lines.
fn extent(item: &Message) -> Option<[i64; 4]> {
    let around = |[x, y]: [i64; 2], half: i64| [x - half, y - half, x + half, y + half];
    let points: Vec<_> = match item.kind() {
        "FootprintInstance" => {
            return Some(around(geometry::position(item)?, 2_000_000));
        }
        "Pad" => return Some(around(geometry::position(item)?, 500_000)),
        "Zone" => item
            .messages("outline.polygons.outline.nodes")
            .filter_map(|n| n.message("point").map(geometry::point))
            .collect(),
        "BoardGraphicShape" => ["shape.segment.start", "shape.segment.end"]
            .iter()
            .filter_map(|f| item.message(f).map(geometry::point))
            .collect(),
        _ => return None,
    };
    let [x, y] = [0, 1].map(|i| points.iter().map(move |p| p[i]));
    Some([x.clone().min()?, y.clone().min()?, x.max()?, y.max()?])
}

/// Answers what comes over one connection.
fn serve(mut stream: UnixStream, world: &Mutex<World>) {
    let mut hello = [0; 8];
    if stream.read_exact(&mut hello).is_err() {
        return;
    }
    let _ = stream.write_all(b"\0SP\0\0\x31\0\0");
    let mut head = [0; 9];
    while stream.read_exact(&mut head).is_ok() {
        let mut body = vec![0; u64::from_be_bytes(head[1..].try_into().unwrap()) as usize];
        stream.read_exact(&mut body).unwrap();
        let mut world = world.lock().unwrap();
        if world.closed {
            return;
        }
        let request = Message::decode("common.ApiRequest", &body[4..]).unwrap();
        let command = request
            .message("message")
            .and_then(Message::unpack)
            .unwrap();
        let mut reply = m("common.ApiResponse").with("header.kicad_token", "token");
        match world.answer(&command) {
            Ok(m) => reply.set("status.status", "AS_OK").set("message", m.pack()),
            Err(status) => reply.set("status.status", status),
        };
        let reply = reply.encode();
        let mut out = vec![1];
        out.extend_from_slice(&(reply.len() as u64 + 4).to_be_bytes());
        out.extend_from_slice(&body[..4]);
        out.extend_from_slice(&reply);
        let _ = stream.write_all(&out);
    }
}

/// A running stand-in.
struct KiCad {
    client: Client,
    world: Arc<Mutex<World>>,
    socket: PathBuf,
}

impl KiCad {
    fn new(world: World) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("ltb8-{}-{count}.sock", std::process::id());
        let socket = std::env::temp_dir().join(name);
        let listener = UnixListener::bind(&socket).unwrap();
        let world = Arc::new(Mutex::new(world));
        let shared = Arc::clone(&world);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let world = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream.unwrap(), &world));
            }
        });
        let options = Options {
            timeout: Duration::from_secs(60),
            busy_wait: Duration::from_millis(100),
            ..Options::default()
        };
        let client = Client::open(&socket, options).unwrap();
        Self {
            client,
            world,
            socket,
        }
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn tools(&self) -> Toolbox {
        Toolbox::new(vec![self.client.clone()])
    }

    fn call(&self, name: &str, args: &Json) -> Result<Json, ApiError> {
        let done = self.tools().call(name, args);
        assert!(
            self.world().before.is_none() || self.world().refuse_drop,
            "{name}: open step"
        );
        done
    }

    /// Runs a tool that has to work.
    fn run(&self, name: &str, args: impl Into<Json>) -> Json {
        let args = args.into();
        self.call(name, &args)
            .unwrap_or_else(|e| panic!("{name} {args}: {e}"))
    }

    /// Runs a tool that has to refuse before it sends anything that changes the board, and gives its
    /// text.
    fn refusal(&self, name: &str, args: impl Into<Json>) -> String {
        let args = args.into();
        let before = self.world().log.len();
        let done = self.call(name, &args);
        let error = done.expect_err(&format!("{name} {args}")).to_string();
        let sent = self.world().log[before..].to_vec();
        assert!(sent.is_empty(), "{name} {args}: {sent:?}, {error}");
        error
    }

    fn item(&self, id: &str) -> Message {
        let world = self.world();
        world.items[world.place(id)].clone()
    }

    fn has(&self, id: &str) -> bool {
        self.world().items.iter().any(|i| item_id(i) == id)
    }

    fn count(&self, kind: &str) -> usize {
        self.world()
            .items
            .iter()
            .filter(|i| i.kind() == kind)
            .count()
    }
}

impl Drop for KiCad {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

// ---- Items ----

fn stack(size: f64, drill: f64) -> Message {
    let mut stack = m("board.types.PadStack")
        .with("type", "PST_NORMAL")
        .with("drill.diameter", vector(drill, drill));
    let land = m("board.types.PadStackLayer").with("layer", "BL_F_Cu");
    stack.push("copper_layers", land.with("size", vector(size, size)));
    stack
}

fn pad(id: &str, number: &str, net: &str, [x, y]: [f64; 2]) -> Message {
    let mut pad = m("board.types.Pad")
        .with("id.value", id)
        .with("number", number)
        .with("position", vector(x, y))
        .with("pad_stack", stack(1.0, 0.0));
    if !net.is_empty() {
        pad.set("net.name", net);
    }
    pad
}

fn field(name: &str, text: &str) -> Message {
    m("board.types.Field")
        .with("name", name)
        .with("text.id.value", format!("{name}-id"))
        .with("text.text.text", text)
}

fn footprint(id: &str, reference: &str, [x, y]: [f64; 2], pads: Vec<Message>) -> Message {
    let own = field("Reference", reference)
        .with("text.id.value", format!("{id}-ref"))
        .with("text.text.position", vector(x, y - 2.0));
    m("board.types.FootprintInstance")
        .with("id.value", id)
        .with("position", vector(x, y))
        .with("layer", "BL_F_Cu")
        .with("orientation.value_degrees", 0.0)
        .with("reference_field", own)
        .with_all("definition.items", pads.into_iter().map(|p| p.pack()))
}

fn track(id: &str, net: &str, a: [f64; 2], b: [f64; 2]) -> Message {
    m("board.types.Track")
        .with("id.value", id)
        .with("start", vector(a[0], a[1]))
        .with("end", vector(b[0], b[1]))
        .with("width.value_nm", 200_000)
        .with("layer", "BL_F_Cu")
        .with("net.name", net)
}

fn via(id: &str, net: &str, at: [f64; 2], layers: [&str; 2]) -> Message {
    m("board.types.Via")
        .with("id.value", id)
        .with("position", vector(at[0], at[1]))
        .with("net.name", net)
        .with("type", "VT_THROUGH")
        .with("pad_stack", stack(0.6, 0.3))
        .with_all("pad_stack.layers", layers)
}

/// Two parts, two mounting holes without a number, a corner of GND, a track of VCC and two vias.
fn board() -> World {
    let pads = vec![
        pad("p1", "1", "CH1_A", [10.0, 10.0]),
        pad("p2", "2", "GND", [12.0, 10.0]),
    ];
    World {
        items: vec![
            footprint("f1", "U1", [10.0, 10.0], pads),
            footprint("f2", "H1", [50.0, 10.0], Vec::new()),
            footprint("f3", "REF**", [60.0, 10.0], Vec::new()),
            footprint("f4", "REF**", [70.0, 10.0], Vec::new()),
            track("t1", "GND", [20.0, 20.0], [30.0, 20.0]),
            track("t2", "GND", [30.0, 20.0], [30.0, 30.0]),
            track("t3", "VCC", [40.0, 20.0], [50.0, 20.0]),
            via("v1", "GND", [30.0, 30.0], ["BL_F_Cu", "BL_B_Cu"]),
            via("v2", "GND", [5.0, 5.0], ["BL_In1_Cu", "BL_In2_Cu"]),
        ],
        documents: vec![("DOCTYPE_PCB", "a")],
        ..World::default()
    }
}

// ---- Which document ----

/// KT-TOOLS-1.5
#[test]
fn a_board_that_cannot_be_told_is_not_no_board() {
    let mut busy = board();
    busy.documents.push(("DOCTYPE_SCHEMATIC", "a"));
    busy.refuse = Some(("DOCTYPE_PCB", "AS_BUSY"));
    let mut two = board();
    two.documents.push(("DOCTYPE_PCB", "b"));
    two.documents.push(("DOCTYPE_SCHEMATIC", "a"));
    for (world, says) in [(busy, "busy"), (two, "a board and a schematic are open")] {
        let kicad = KiCad::new(world);
        for tool in ["revert_document", "save_document"] {
            let error = kicad.refusal(tool, json!({}));
            assert!(error.contains(says) || error.contains("AS_BUSY"), "{error}");
        }
    }
    let mut two = board();
    two.documents.push(("DOCTYPE_PCB", "b"));
    let error = KiCad::new(two).refusal("revert_document", json!({}));
    assert!(error.contains("more than one board"), "{error}");
}

/// KT-TOOLS-1.5
#[test]
fn a_document_that_is_open_alone_needs_no_name() {
    let mut world = board();
    world.documents = vec![("DOCTYPE_SCHEMATIC", "a")];
    let kicad = KiCad::new(world);
    kicad.run("revert_document", json!({}));
    assert_eq!(kicad.world().log, ["revert DOCTYPE_SCHEMATIC"]);
    let kicad = KiCad::new(board());
    kicad.run("revert_document", json!({}));
    assert_eq!(kicad.world().log, ["revert DOCTYPE_PCB"]);
}

/// KT-TOOLS-1.5
#[test]
fn a_kicad_that_was_closed_does_not_stop_the_other() {
    let (open, closed) = (KiCad::new(board()), KiCad::new(World::default()));
    let both = Toolbox::new(vec![closed.client.clone(), open.client.clone()]);
    both.call("list_nets", &json!({})).unwrap();
    closed.world().closed = true;
    std::fs::remove_file(&closed.socket).unwrap();
    // The connection breaks in the first call.
    let _ = both.call("list_nets", &json!({}));
    for tool in ["list_nets", "get_session"] {
        both.call(tool, &json!({})).unwrap();
    }
    let version = json!({"command": "GetVersion"});
    both.call("send_command", &version).unwrap();

    let none = Toolbox::new(vec![closed.client.clone()]);
    let error = none.call("list_nets", &json!({})).unwrap_err();
    assert!(matches!(error, ApiError::NotRunning(_)), "{error}");
}

// ---- Dry runs ----

/// KT-TOOLS-2.2
#[test]
fn a_dry_run_sends_nothing() {
    let mut world = board();
    world.refuse_drop = true;
    let kicad = KiCad::new(world);
    let before = kicad.world().items.clone();
    let corners = json!([[0, 0], [9, 0], [9, 9]]);
    for (tool, args, says) in [
        (
            "edit_tracks",
            json!({"nets": ["GND"], "delete": true}),
            "deleted",
        ),
        ("edit_tracks", json!({"nets": ["GND"], "dx": 1}), "changed"),
        (
            "add_tracks",
            json!({"net": "GND", "vias": [{"at": [1, 1]}]}),
            "created",
        ),
        (
            "add_zones",
            json!({"zones": [{"net": "GND", "layers": ["F.Cu"], "outline": corners}]}),
            "created",
        ),
        (
            "create_groups",
            json!({"groups": [{"name": "g", "ids": ["t1"]}]}),
            "created",
        ),
        (
            "create_placement_areas",
            json!({"areas": [{"component_class": "c", "footprints": ["U1"]}]}),
            "created",
        ),
        (
            "edit_footprints",
            json!({"changes": [{"reference": "U1", "side": "back"}]}),
            "footprints",
        ),
        (
            "fillet_tracks",
            json!({"nets": ["GND"], "radius": 1}),
            "arcs",
        ),
        (
            "snap_to_grid",
            json!({"grid": 7, "footprints": ["U1"]}),
            "moved",
        ),
        (
            "edit_items",
            json!({"create": [{"@type": "board.types.Track"}], "delete": ["t1"], "update": [{"id": "t2", "locked": "LS_LOCKED"}]}),
            "updated",
        ),
    ] {
        let mut args = args;
        args["dry_run"] = json!(true);
        let done = kicad.run(tool, args);
        assert_eq!(done["applied"], false, "{tool}: {done}");
        assert!(!done[says].is_null(), "{tool}: {done}");
        let world = kicad.world();
        assert!(world.log.is_empty(), "{tool}: {:?}", world.log);
        assert!(world.items == before, "{tool}");
    }
}

/// KT-TOOLS-2.2
#[test]
fn a_look_that_is_not_taken_back_is_an_error() {
    let mut world = board();
    world.refuse_drop = true;
    let kicad = KiCad::new(world);
    for (tool, args) in [
        (
            "add_footprints",
            json!({"footprints": [{"library_id": "a:b", "x": 1, "y": 1}], "dry_run": true}),
        ),
        ("refresh_footprints", json!({"footprints": ["U1"]})),
    ] {
        let error = kicad.call(tool, &args).unwrap_err();
        assert!(error.is_uncertain(), "{error}");
        assert!(
            error.to_string().contains("could not be taken back"),
            "{error}"
        );
    }
}

/// KT-TOOLS-2.5, KT-LIVE-5.2: the API has no form for a text box at 45 degrees, so it would be left behind
/// or change its shape.
#[test]
fn a_footprint_that_cannot_turn_whole_is_refused() {
    let mut world = board();
    let text_box = m("board.types.BoardTextBox").with("textbox.top_left", vector(9.0, 9.0));
    let text_box = text_box.with("textbox.bottom_right", vector(11.0, 10.0));
    world.items[0].push("definition.items", text_box.pack());
    let kicad = KiCad::new(world);
    let turn = |angle: f64| json!({"changes": [{"reference": "U1", "angle": angle}]});
    let error = kicad.refusal("edit_footprints", turn(45.0));
    assert!(error.contains("U1: it cannot move with its"), "{error}");
    assert!(kicad.world().log.is_empty(), "{:?}", kicad.world().log);
    kicad.call("edit_footprints", &turn(90.0)).unwrap();
}

/// KT-LIVE-10.6: one part that KiCad cannot turn is named, before anything changes, and the other
/// changes of the burst can still be made.
#[test]
fn a_burst_names_what_kicad_cannot_take() {
    use ecad_edit::{ApplyError, Change, Target, preview};
    use ecad_model::geometry::Point;
    use ecad_model::layer::{Layer, LayerSpan};
    let mut world = board();
    world.text = r#"(kicad_pcb (version 20260206) (generator "pcbnew")
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
        (footprint "A" (layer "F.Cu") (uuid "f1") (at 10 10) (property "Reference" "U1" (at 0 0)))
        (footprint "B" (layer "F.Cu") (uuid "f2") (at 50 10) (property "Reference" "H1" (at 0 0))))"#;
    let text_box = m("board.types.BoardTextBox").with("textbox.top_left", vector(9.0, 9.0));
    let text_box = text_box.with("textbox.bottom_right", vector(11.0, 10.0));
    world.items[0].push("definition.items", text_box.pack());
    let kicad = KiCad::new(world);
    let mut target = BurstBoard::new(kicad.client.board().unwrap());
    let read = target.read().unwrap();
    let turned = |id: &str, angle: f64| Change::MoveComponent {
        id: id.to_owned(),
        position: Point::from_mm(20.0, -20.0),
        rotation: angle,
    };
    let via = Change::AddVia {
        position: Point::from_mm(1.0, -2.0),
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        },
        finish: None,
        net: Some("GND".to_owned()),
    };
    let changes = [turned("f2", 45.0), turned("f1", 45.0), via];
    let found = target.unsupported(&read, &changes);
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!((found[0].0, found[1].0), (1, 2));
    assert!(
        found[0].1.starts_with("U1: it cannot move with its"),
        "{found:?}"
    );
    assert_eq!(
        found[1].1,
        "the via of GND at (1, 2): a via needs two copper layers"
    );

    let failed = target.apply("Turn", &read, &changes[..2]);
    let Err(ApplyError::Failed(e)) = failed else {
        panic!("{failed:?}")
    };
    assert!(e.to_string().starts_with("U1: "), "{e}");
    assert!(kicad.world().log.is_empty(), "{:?}", kicad.world().log);

    // A whole round leaves that part out, and moves the other.
    let options = ecad_edit::Options::default();
    let planned = changes[..2].to_vec();
    let report = preview(&mut target, &read, planned, &options, |_, _| Vec::new());
    let report = report.unwrap();
    assert_eq!(report.applied, changes[..1]);
    let why = report.conflicts.iter().map(|c| c.reason.to_string());
    assert_eq!(why.collect::<Vec<_>>(), [found[0].1.as_str()]);

    // Quarter turns go, and so does the other part.
    let fitting = [turned("f2", 45.0), turned("f1", 90.0)];
    assert_eq!(target.unsupported(&read, &fitting), []);
    target.apply("Turn", &read, &fitting).unwrap();
    assert_eq!(
        kicad.item("f1").message("position"),
        Some(&vector(20.0, 20.0))
    );
}

/// A net with a row of two teeth, and one without.
fn meander() -> World {
    let mut world = board();
    world.text = r#"(kicad_pcb (version 20260206) (generator "pcbnew")
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal)))"#;
    let mut corners = vec![[60.0, 40.0]];
    for from in [62.0, 63.4] {
        let tooth = [
            [0.0, 0.0],
            [0.24, 0.24],
            [0.24, 1.76],
            [0.48, 2.0],
            [0.8, 2.0],
            [1.04, 1.76],
            [1.04, 0.24],
            [1.28, 0.0],
        ];
        corners.extend(tooth.map(|[x, y]| [from + x, 40.0 - y]));
    }
    corners.extend([[70.0, 40.0], [72.0, 42.0]]);
    let tracks = corners.windows(2).enumerate();
    let tracks = tracks.map(|(n, at)| track(&format!("m{n}"), "CH1_A", at[0], at[1]));
    world.items.extend(tracks);
    world
}

impl KiCad {
    /// The tracks of a net, without their ids, and their length in millimetres.
    fn copper(&self, net: &str) -> (Vec<Message>, f64) {
        let world = self.world();
        let of_net = |i: &&Message| i.kind() == "Track" && i.text("net.name") == net;
        let mut tracks: Vec<Message> = world.items.iter().filter(of_net).cloned().collect();
        let length = tracks.iter().map(|t| {
            let [a, b] = ["start", "end"].map(|f| geometry::point(t.message(f).unwrap()));
            ((a[0] - b[0]) as f64).hypot((a[1] - b[1]) as f64) / 1e6
        });
        let length = length.sum();
        for track in &mut tracks {
            track.clear("id");
        }
        (tracks, length)
    }

    fn patterns(&self) -> Vec<Message> {
        let world = self.world();
        let patterns = world.items.iter().filter(|i| i.kind() == "TuningPattern");
        patterns.cloned().collect()
    }
}

/// KT-LIVE-10.7
#[test]
fn teeth_become_a_tuning_pattern_of_the_same_length() {
    use ecad_edit::Target;
    let kicad = KiCad::new(meander());
    let mut target = BurstBoard::new(kicad.client.board().unwrap());
    let before = kicad.copper("CH1_A").1;
    let done = target.use_tuning_patterns(&["GND", "CH1_A"]).unwrap();
    assert_eq!((done.nets, done.left), (vec!["CH1_A".to_owned()], vec![]));
    let after = kicad.copper("CH1_A").1;
    assert!((before - after).abs() < 0.001, "{before} {after}");
    let [pattern] = kicad.patterns().try_into().unwrap();
    assert_eq!(pattern.enumeration("mode"), "TPM_SINGLE");
    assert_eq!(pattern.enumeration("settings.initial_side"), "TPMS_LEFT");
    assert_eq!(pattern.int("settings.max_amplitude.value_nm"), 2_000_000);
    assert_eq!(pattern.int("settings.min_spacing.value_nm"), 800_000);
    assert!(pattern.flag("override_custom_rules") && pattern.flag("settings.single_sided"));
    // It reaches into the straight track on both sides, not past its end.
    let [from, to] = ["origin", "end"].map(|f| geometry::point(pattern.message(f).unwrap())[0]);
    assert_eq!([from, to], [60_800_000, 65_880_000]);

    // KT-LIVE-10.8: whoever takes the tracks away takes the pattern along, and no straight track comes back.
    let read = target.read().unwrap();
    let gone = kicad.world().items.clone();
    let gone = gone
        .iter()
        .filter(|i| i.kind() == "Track" && i.text("net.name") == "CH1_A");
    let gone: Vec<_> = gone
        .map(|i| ecad_edit::Change::RemoveTrack {
            id: item_id(i).to_owned(),
        })
        .collect();
    target.apply("Unroute", &read, &gone).unwrap();
    assert_eq!(kicad.patterns(), []);
    assert_eq!(kicad.copper("CH1_A").0, []);
}

/// KT-LIVE-10.7
#[test]
fn teeth_stay_where_a_pattern_does_no_good() {
    for (patterns, says) in [
        (Patterns::Short, "did not make the teeth"),
        (Patterns::Clash, "KiCad's check found an error"),
    ] {
        let mut world = meander();
        world.patterns = patterns;
        let kicad = KiCad::new(world);
        let mut target = BurstBoard::new(kicad.client.board().unwrap());
        let before = kicad.copper("CH1_A").0;
        let done = target.use_tuning_patterns(&["CH1_A"]).unwrap();
        assert_eq!(done.nets, [""; 0]);
        assert_eq!(done.left[0].0, "CH1_A");
        assert!(done.left[0].1.contains(says), "{done:?}");
        assert_eq!(kicad.copper("CH1_A").0, before);
        assert_eq!(kicad.patterns(), []);
    }
}

/// KT-LIVE-10.7
#[test]
fn nets_that_get_no_pattern_say_why() {
    let left = |world: World| {
        let kicad = KiCad::new(world);
        let mut target = BurstBoard::new(kicad.client.board().unwrap());
        let done = target.use_tuning_patterns(&["CH1_A", "D_N"]).unwrap();
        assert!(kicad.world().log.is_empty(), "{:?}", kicad.world().log);
        assert_eq!(done.nets, [""; 0]);
        done.left
    };
    let mut world = meander();
    let locked = world.items.last_mut().unwrap();
    locked.set("locked", "LS_LOCKED");
    assert!(left(world)[0].1.contains("locked"));
    assert_eq!(left(board_with_text()), []);
    // The other net of a pair, half a pitch below.
    let pair = || {
        let mut world = meander();
        world.text = PAIR;
        for track in &mut world.items {
            if track.kind() == "Track" && track.text("net.name") == "CH1_A" {
                track.set("net.name", "D_P");
            }
        }
        let of_pair = |i: &&Message| i.kind() == "Track" && i.text("net.name") == "D_P";
        let mut other: Vec<_> = world.items.iter().filter(of_pair).cloned().collect();
        for track in &mut other {
            for field in ["start.y_nm", "end.y_nm"] {
                track.set(field, track.int(field) + 400_000);
            }
            track.set("net.name", "D_N");
            track.set("id.value", format!("n-{}", item_id(track)));
        }
        world.items.extend(other);
        world
    };
    let mut world = pair();
    world.version = "11.0.0-rc1";
    let both = left(world);
    assert_eq!(both[0].0, "D_P, D_N");
    assert!(both[0].1.contains("cannot tune pairs"), "{both:?}");
    let mut world = pair();
    let low = world
        .items
        .iter_mut()
        .filter(|i| i.kind() == "Track" && i.text("net.name") == "D_N");
    for track in low {
        for field in ["start.y_nm", "end.y_nm"] {
            track.set(field, track.int(field) + 5_000_000);
        }
    }
    assert!(left(world)[0].1.contains("not side by side"));
}

const PAIR: &str = r#"(kicad_pcb (version 20260206) (generator "pcbnew")
    (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) (net 1 "D_P") (net 2 "D_N")
    (footprint "A" (layer "F.Cu") (uuid "a1") (at 60 40)
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "D_P"))
        (pad "2" smd rect (at 0 2) (size 1 1) (layers "F.Cu") (net 2 "D_N"))))"#;

fn board_with_text() -> World {
    World {
        items: board().items,
        ..meander()
    }
}

/// KT-TOOLS-2.5
#[test]
fn edit_items_looks_at_everything_first() {
    let kicad = KiCad::new(board());
    let new = json!([{"@type": "board.types.Track"}]);
    let wrong = kicad.refusal(
        "edit_items",
        json!({"create": new, "update": [{"id": "t1", "widht": 1}]}),
    );
    assert!(wrong.contains("widht"), "{wrong}");
    let gone = kicad.refusal(
        "edit_items",
        json!({"create": new, "delete": ["t1", "gone"]}),
    );
    assert!(gone.contains("there is no item gone"), "{gone}");
    let both = json!({"update": [{"id": "t1"}], "delete": ["t1"]});
    assert!(
        kicad
            .refusal("edit_items", both)
            .contains("updated and deleted")
    );
    let done = kicad.run("edit_items", json!({"create": new, "delete": ["t1"]}));
    assert_eq!(
        (&done["applied"], &done["deleted"]),
        (&json!(true), &json!(1))
    );
    assert_eq!(done["created"][0]["id"], "new-1");
    assert!(!kicad.has("t1"));
}

// ---- Revisions ----

fn zone(id: &str, kind: &str, [left, top, right, bottom]: [f64; 4]) -> Message {
    let corners = [[left, top], [right, top], [right, bottom], [left, bottom]];
    let nodes = corners.map(|[x, y]| m("common.types.PolyLineNode").with("point", vector(x, y)));
    let line = m("common.types.PolyLine").with_all("nodes", nodes);
    m("board.types.Zone")
        .with("id.value", id)
        .with("type", kind)
        .with_all("layers", ["BL_F_Cu"])
        .with("outline.polygons.outline", line.with("closed", true))
}

/// KT-TOOLS-2.3
#[test]
fn a_refill_keeps_the_revision_and_heeds_it() {
    let inside = zone("z", "ZT_COPPER", [0.0, 0.0, 1.0, 1.0]);
    let mut world = board();
    world.items[0].push("definition.items", inside.pack());
    let kicad = KiCad::new(world);
    let revision = || kicad.run("get_session", json!({}))["open"][0]["revision"].clone();
    let before = revision();
    {
        let mut world = kicad.world();
        let part = world.items[0]
            .messages_mut("definition.items")
            .last()
            .unwrap();
        *part = inside.with("filled", true).pack();
    }
    assert_eq!(revision(), before);
    kicad.run("refill_zones", json!({"expected_revision": before}));

    let old = kicad.refusal("refill_zones", json!({"expected_revision": "0"}));
    assert!(old.contains("has changed since"), "{old}");
    let named = kicad.refusal("refill_zones", json!({"description": "x"}));
    assert!(named.contains("no argument description"), "{named}");
}

/// KT-TOOLS-2.3: also when nothing would change, and in a dry run.
#[test]
fn an_outdated_revision_is_refused_before_anything_else() {
    let kicad = channels(true, Vec::new());
    kicad.run("repeat_layout", json!({"source": "Channel 1"}));
    let place = json!([{"reference": "R1", "x": 10, "y": 14}]);
    for (name, args) in [
        ("edit_footprints", json!({"changes": place})),
        ("repeat_layout", json!({"source": "Channel 1"})),
        ("fillet_tracks", json!({"radius": 1, "nets": ["GND"]})),
        (
            "snap_to_grid",
            json!({"grid": 1, "footprints": ["R1"], "dry_run": true}),
        ),
    ] {
        kicad.run(name, args.clone());
        let mut stale = args;
        stale["expected_revision"] = json!("0");
        let why = kicad.refusal(name, stale);
        assert!(why.contains("changed since revision 0"), "{name}: {why}");
    }
}

/// KT-TOOLS-4.10
#[test]
fn changes_are_counted_within_one_document() {
    let kicad = KiCad::new(board());
    let tools = kicad.tools();
    let ask = |args: Json| tools.call("get_design_changes", &args);
    let first = ask(json!({})).unwrap()["revision"].clone();
    kicad.world().items.remove(4);
    let changed = ask(json!({"since": first})).unwrap();
    assert_eq!(changed["changes"][0]["change"], "removed");
    assert_eq!(
        (&changed["total"], &changed["changes"][0]["id"]),
        (&json!(1), &json!("t1"))
    );

    kicad.world().documents = vec![("DOCTYPE_PCB", "b")];
    let error = ask(json!({"since": first})).unwrap_err().to_string();
    assert!(error.contains("another document"), "{error}");
}

// ---- What is chosen ----

/// KT-TOOLS-1.7
#[test]
fn an_empty_list_is_never_all() {
    let kicad = KiCad::new(board());
    for (tool, args) in [
        ("edit_tracks", json!({"ids": [], "delete": true})),
        ("edit_tracks", json!({"nets": [], "delete": true})),
        ("edit_tracks", json!({"kinds": [], "delete": true})),
        ("edit_tracks", json!({"layers": [], "width": 1})),
        (
            "edit_tracks",
            json!({"ids": [], "nets": ["GND"], "delete": true}),
        ),
        (
            "fillet_tracks",
            json!({"ids": [], "nets": ["GND"], "radius": 1}),
        ),
        (
            "fillet_tracks",
            json!({"nets": [], "ids": ["t1", "t2"], "radius": 1}),
        ),
        (
            "snap_to_grid",
            json!({"ids": [], "footprints": ["U1"], "grid": 7}),
        ),
        ("refresh_footprints", json!({"footprints": []})),
        ("list_items", json!({"kinds": []})),
        ("check_connectivity", json!({"nets": []})),
    ] {
        let error = kicad.refusal(tool, args);
        assert!(error.contains("is empty"), "{error}");
    }
    let error = kicad.refusal("snap_to_grid", json!({"grid": 1}));
    assert!(error.contains("give footprints or ids"), "{error}");
    assert_eq!((kicad.count("Track"), kicad.count("Via")), (3, 2));
}

/// KT-TOOLS-1.7
#[test]
fn names_and_ids_that_are_not_there_are_errors() {
    let kicad = KiCad::new(board());
    for (tool, args, says) in [
        (
            "check_connectivity",
            json!({"nets": ["Gnd"]}),
            "similar: GND",
        ),
        ("list_track_corners", json!({"nets": ["Gnd"]}), "no net Gnd"),
        ("list_items", json!({"nets": ["Gnd"]}), "no net Gnd"),
        (
            "get_footprint_pads",
            json!({"footprints": ["U1"], "nets": ["Gnd"]}),
            "no net Gnd",
        ),
        (
            "fillet_tracks",
            json!({"nets": ["Gnd"], "radius": 1}),
            "no net Gnd",
        ),
        (
            "fillet_tracks",
            json!({"ids": ["t1", "gone"], "radius": 1}),
            "no track gone",
        ),
        (
            "edit_tracks",
            json!({"nets": ["Gnd"], "width": 0.3}),
            "no net Gnd",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1", "gone"], "width": 0.3}),
            "arc or via gone",
        ),
        (
            "snap_to_grid",
            json!({"ids": ["t1", "gone"], "grid": 7}),
            "no item gone",
        ),
        (
            "list_items",
            json!({"sheet": "/"}),
            "sheet is for a schematic",
        ),
        (
            "edit_items",
            json!({"sheet": "/", "delete": ["t1"]}),
            "sheet is for a schematic",
        ),
    ] {
        let error = kicad.refusal(tool, args);
        assert!(error.contains(says), "{tool}: {error}");
    }
    let none = kicad.run("list_items", json!({"nets": ["X*"], "kinds": ["track"]}));
    assert_eq!(none["total"], 0);
    let gnd = kicad.run("list_items", json!({"nets": ["GN?"], "kinds": ["track"]}));
    assert_eq!(gnd["total"], 2);

    let mut world = board();
    world.documents = vec![("DOCTYPE_SCHEMATIC", "a")];
    let kicad = KiCad::new(world);
    let error = kicad.refusal("list_items", json!({"layers": ["F.Cu"]}));
    assert!(error.contains("layers is for a board"), "{error}");
}

// ---- Sizes, layers and vias ----

/// KT-TOOLS-1.8 and KT-LIMIT-1.3
#[test]
fn sizes_and_places_that_make_no_sense_are_refused() {
    let kicad = KiCad::new(board());
    let square = json!([[0, 0], [10, 0], [10, 10]]);
    let zone = |key: &str, value: Json| {
        let mut zone = json!({"net": "GND", "layers": ["F.Cu"], "outline": square});
        zone[key] = value;
        json!({ "zones": [zone] })
    };
    let area = |key: &str, value: Json| {
        let mut area = json!({"component_class": "c", "footprints": ["U1"]});
        area[key] = value;
        json!({ "areas": [area] })
    };
    let tracks = |track: Json| json!({"net": "GND", "tracks": [track]});
    let vias = |via: Json| json!({"net": "GND", "vias": [via]});
    for (tool, args, says) in [
        ("add_zones", zone("priority", json!(-1)), "priority is -1"),
        ("add_zones", zone("priority", json!(1e12)), "priority is"),
        (
            "add_zones",
            zone("priority", json!(1.7)),
            "priority is not a whole number",
        ),
        (
            "add_zones",
            zone("clearance", json!(-1)),
            "clearance cannot be below 0",
        ),
        (
            "add_zones",
            zone("min_width", json!(0)),
            "min_width is a length above 0",
        ),
        (
            "add_zones",
            zone("layers", json!(["F.SilkS"])),
            "not a copper layer",
        ),
        ("add_zones", zone("layers", json!([])), "layers is empty"),
        (
            "add_zones",
            zone("keep_out", json!(["tracks"])),
            "net is for copper",
        ),
        (
            "add_zones",
            zone("outline", json!([[1, 1], [1, 1], [1, 1]])),
            "three corners",
        ),
        (
            "add_zones",
            zone("outline", json!([[1, 1], [2, 2], [3, 3]])),
            "no area",
        ),
        (
            "create_placement_areas",
            area("margin", json!(-50)),
            "margin cannot be below 0",
        ),
        (
            "create_placement_areas",
            area("margin", json!(2147)),
            "edge of the area",
        ),
        (
            "create_placement_areas",
            area("region", json!([1, 1, 1, 5])),
            "three corners",
        ),
        (
            "snap_to_grid",
            json!({"grid": 1, "ids": ["f1-ref"]}),
            "a Field is not put on a grid",
        ),
        (
            "snap_to_grid",
            json!({"grid": 1, "ids": ["p1"]}),
            "a Pad is not put on a grid",
        ),
        (
            "snap_to_grid",
            json!({"grid": 1e-9, "ids": ["t1"]}),
            "grid is a length above 0",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "dx": 40_000}),
            "lengths are millimetres",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "dx": 2140}),
            "at most 2147",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "layer": "F.SilkS"}),
            "not a copper layer",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "layer": "UNKNOWN"}),
            "UNKNOWN",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "width": 1e-9}),
            "width is a length above 0",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1", "v1"], "via_drill": 5}),
            "the via v1",
        ),
        (
            "edit_tracks",
            json!({"ids": ["v1"], "via_diameter": -1}),
            "above 0",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"]}),
            "give a change or delete",
        ),
        (
            "edit_tracks",
            json!({"ids": ["t1"], "delete": true, "width": 1}),
            "do not go together",
        ),
        (
            "add_tracks",
            tracks(json!({"layer": "F.Cu", "points": [[1, 1], [1, 1]]})),
            "twice in a row",
        ),
        (
            "add_tracks",
            tracks(json!({"layer": "F.Cu", "points": [[1, 1], [4e4, 1]]})),
            "lengths are millimetres",
        ),
        (
            "add_tracks",
            tracks(json!({"layer": "F.Mask", "points": [[1, 1], [4, 1]]})),
            "not a copper layer",
        ),
        (
            "add_tracks",
            vias(json!({"at": [0, 0], "layers": ["F.Cu", "F.Cu"]})),
            "to another one",
        ),
        (
            "add_tracks",
            vias(json!({"at": [0, 0], "layers": ["F.SilkS", "B.Cu"]})),
            "not a copper layer",
        ),
        (
            "add_tracks",
            vias(json!({"at": [0, 0], "micro": true})),
            "needs its two layers",
        ),
        (
            "add_tracks",
            vias(json!({"at": [0, 0], "drill": 0.7})),
            "larger diameter",
        ),
    ] {
        let error = kicad.refusal(tool, args);
        assert!(error.contains(says), "{tool}: {error}");
    }
}

/// KT-TOOLS-3.8
#[test]
fn a_via_is_named_by_the_layers_it_joins() {
    let kicad = KiCad::new(board());
    let at = [0, 0];
    for (layers, micro, kind, first) in [
        (json!(null), false, "VT_THROUGH", "BL_F_Cu"),
        (json!(["B.Cu", "F.Cu"]), false, "VT_THROUGH", "BL_F_Cu"),
        (json!(["In2.Cu", "F.Cu"]), false, "VT_BLIND", "BL_F_Cu"),
        (json!(["B.Cu", "In2.Cu"]), false, "VT_BLIND", "BL_In2_Cu"),
        (
            json!(["In10.Cu", "In2.Cu"]),
            false,
            "VT_BURIED",
            "BL_In2_Cu",
        ),
        (json!(["B.Cu", "In2.Cu"]), true, "VT_MICRO", "BL_In2_Cu"),
    ] {
        let mut via = json!({"at": at, "layers": layers, "micro": micro});
        if micro {
            via["diameter"] = json!(0.3);
            via["drill"] = json!(0.1);
        }
        let made = kicad.run("add_tracks", json!({"net": "GND", "vias": [via]}));
        let via = kicad.item(made["created"][0]["id"].as_str().unwrap());
        assert_eq!(via.enumeration("type"), kind, "{layers}");
        assert_eq!(via.enums("pad_stack.layers")[0], first, "{layers}");
        assert_eq!(via.enumeration("pad_stack.drill.start_layer"), first);
    }
}

/// KT-TOOLS-3.2
#[test]
fn vias_are_on_the_layers_they_go_through() {
    let kicad = KiCad::new(board());
    let front =
        json!({"layers": ["F.Cu"], "kinds": ["track", "via"], "nets": ["GND"], "delete": true});
    let done = kicad.run("edit_tracks", front);
    assert_eq!(
        (&done["deleted"]["tracks"], &done["deleted"]["vias"]),
        (&json!(2), &json!(1))
    );
    assert!(kicad.has("v2") && !kicad.has("v1"));

    let kicad = KiCad::new(board());
    let on = |layer: &str| {
        let found = kicad.run("list_items", json!({"kinds": ["via"], "layers": [layer]}));
        let found = found["items"].as_array().unwrap().clone();
        found
            .iter()
            .map(|i| i["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(on("In1.Cu"), ["v1", "v2"]);
    assert_eq!(on("B.Cu"), ["v1"]);
    assert_eq!(on("F.SilkS"), [""; 0]);
}

/// KT-TOOLS-2.4 and 3.2
#[test]
fn locked_tracks_stay_unless_the_call_is_about_the_lock() {
    let mut world = board();
    world.items[4].set("locked", "LS_LOCKED");
    let kicad = KiCad::new(world);
    kicad.refusal(
        "edit_tracks",
        json!({"nets": ["GND"], "locked": true, "delete": true}),
    );
    let done = kicad.run(
        "edit_tracks",
        json!({"nets": ["GND"], "locked": false, "width": 1}),
    );
    assert_eq!(
        done["changed"],
        json!({"tracks": 1, "arcs": 0, "vias": 2, "locked_left": 1})
    );
    assert_eq!(kicad.item("t1").int("width.value_nm"), 200_000);
    let done = kicad.run("edit_tracks", json!({"ids": ["t1"], "locked": false}));
    assert_eq!(done["changed"]["tracks"], 1);
    assert_eq!(kicad.item("t1").enumeration("locked"), "LS_UNLOCKED");
    // What is as asked for is not sent again.
    let done = kicad.run("edit_tracks", json!({"ids": ["t1"], "locked": false}));
    assert_eq!(
        (&done["applied"], &done["unchanged"]),
        (&json!(false), &json!(1))
    );
    let done = kicad.run(
        "edit_tracks",
        json!({"ids": ["t1", "t3"], "via_drill": 0.2}),
    );
    assert_eq!(
        (&done["applied"], &done["unchanged"]),
        (&json!(false), &json!(2))
    );
}

/// KT-TOOLS-3.9
#[test]
fn zones_and_rule_areas() {
    let kicad = KiCad::new(board());
    let corners = json!([[0, 0], [10, 0], [10, 10], [0, 0]]);
    let zones = json!([
        {"net": "GND", "layers": ["F.Cu", "In1.Cu"], "outline": corners, "priority": 3},
        {"keep_out": ["tracks", "vias"], "layers": ["F.Cu"], "outline": corners},
    ]);
    kicad.run("add_zones", json!({ "zones": zones }));
    let (copper, rule) = (kicad.item("new-1"), kicad.item("new-2"));
    assert_eq!(
        (copper.int("priority"), copper.enums("layers").len()),
        (3, 2)
    );
    assert_eq!(copper.list("outline.polygons.outline.nodes").len(), 3);
    assert!(rule.flag("rule_area_settings.keepout_vias"));
}

/// KT-TOOLS-3.9: a plane that goes around another one.
#[test]
fn a_zone_keeps_its_holes() {
    let kicad = KiCad::new(board());
    let outline = json!([[0, 0], [10, 0], [10, 10], [0, 10]]);
    let hole = json!([[2, 2], [4, 2], [4, 4], [2, 2]]);
    let zone = |holes: Json| json!({"zones": [{"net": "GND", "layers": ["F.Cu"], "outline": outline, "holes": holes}]});
    kicad.run("add_zones", zone(json!([hole])));
    let item = kicad.item("new-1");
    assert_eq!(item.list("outline.polygons").len(), 1);
    assert_eq!(item.list("outline.polygons.outline.nodes").len(), 4);
    let holes: Vec<_> = item.messages("outline.polygons.holes").collect();
    assert_eq!(holes.len(), 1);
    assert!(holes[0].flag("closed"));
    let first = holes[0].messages("nodes").next().unwrap();
    assert_eq!(first.message("point"), Some(&vector(2.0, 2.0)));
    assert_eq!(holes[0].list("nodes").len(), 3);

    for (holes, says) in [
        (
            json!([[[1, 1], [2, 2]]]),
            "holes[0]: an outline needs three corners",
        ),
        (
            json!([hole, [[1, 1], [2, 2], [3, 3]]]),
            "holes[1]: the outline has no area",
        ),
    ] {
        let error = kicad.refusal("add_zones", zone(holes));
        assert!(error.contains(says), "{error}");
    }
}

// ---- Footprints ----

/// KT-TOOLS-3.1
#[test]
fn one_reference_moves_one_footprint() {
    let kicad = KiCad::new(board());
    let edit = |change: Json| json!({ "changes": [change] });
    for (change, says) in [
        (
            json!({"reference": "REF**", "x": 5, "y": 5}),
            "give an id: f3, f4",
        ),
        (json!({"reference": "REF*", "dx": 5}), "give an id: f3, f4"),
        (
            json!({"footprints": ["REF**"], "x": 5, "y": 5}),
            "on one place: f3, f4",
        ),
        (
            json!({"footprints": ["U1", "H*"], "x": 5, "y": 5}),
            "on one place: f1, f2",
        ),
    ] {
        let error = kicad.refusal("edit_footprints", edit(change));
        assert!(error.contains(says), "{error}");
    }
    let places =
        || ["f1", "f2", "f3", "f4"].map(|f| kicad.item(f).int("position.x_nm") / 1_000_000);
    kicad.run(
        "edit_footprints",
        edit(json!({"reference": "f4", "x": 5, "y": 5})),
    );
    assert_eq!(places(), [10, 50, 60, 5]);
    // In a column is no heap.
    kicad.run(
        "edit_footprints",
        edit(json!({"footprints": ["REF**", "U?"], "x": 7})),
    );
    assert_eq!(places(), [7, 50, 7, 7]);
    // A pattern whose footprints are named already.
    kicad.run(
        "edit_footprints",
        edit(json!({"footprints": ["U1", "U*"], "dx": 1})),
    );
    assert_eq!(places(), [8, 50, 7, 7]);
}

/// KT-TOOLS-2.5 and 3.1
#[test]
fn nothing_is_flipped_before_every_change_is_checked() {
    let kicad = KiCad::new(board());
    for (change, says) in [
        (json!({"fields": {"Nmae": {"size": 1}}}), "no field Nmae"),
        (
            json!({"fields": {"Reference": {"size": 0}}}),
            "size is a length above 0",
        ),
        (
            json!({"fields": {"Reference": {"x": 1, "dx": 1}}}),
            "both x and dx",
        ),
        (
            json!({"fields": {"Reference": {"dx": 40_000}}}),
            "lengths are millimetres",
        ),
        (
            json!({"fields": {"Reference": {"layer": "UNKNOWN"}}}),
            "UNKNOWN",
        ),
        (json!({"x": 40_000}), "lengths are millimetres"),
        (json!({"dx": 2147}), "the place of U1"),
        (
            json!({"remove_models": ["none.step"]}),
            "no model none.step",
        ),
    ] {
        let mut change = change;
        change["reference"] = json!("U1");
        change["side"] = json!("back");
        let changes = json!({"changes": [{"reference": "H1", "side": "back"}, change]});
        let error = kicad.refusal("edit_footprints", changes);
        assert!(error.contains(says), "{error}");
    }
    let empty = kicad.refusal("edit_footprints", json!({"changes": []}));
    assert!(empty.contains("nothing to change"), "{empty}");
    let none = kicad.refusal("edit_footprints", json!({"changes": [{"reference": "U1"}]}));
    assert!(none.contains("changes[0] says no change"), "{none}");
}

/// KT-TOOLS-3.1
#[test]
fn a_flip_and_what_comes_with_it() {
    let kicad = KiCad::new(board());
    let changes = json!([
        {"reference": "U1", "side": "back", "x": 1},
        {"reference": "H1", "side": "front"},
        {"footprints": ["f3", "f4"], "side": "back"},
        // The last side counts.
        {"reference": "f4", "side": "front", "dy": 1},
    ]);
    let done = kicad.run("edit_footprints", json!({ "changes": changes }));
    assert_eq!(done["applied"], true);
    assert_eq!(done["unchanged"], json!(["H1"]));
    assert_eq!(done["footprints"].as_array().unwrap().len(), 3);
    let sides = ["f1", "f2", "f3", "f4"].map(|f| kicad.item(f).enumeration("layer"));
    assert_eq!(sides, ["BL_B_Cu", "BL_F_Cu", "BL_B_Cu", "BL_F_Cu"]);
    assert_eq!(kicad.item("f1").int("position.x_nm"), 1_000_000);
    let again = kicad.run(
        "edit_footprints",
        json!({"changes": [{"reference": "U1", "side": "back"}]}),
    );
    assert_eq!(
        (&again["applied"], &again["unchanged"]),
        (&json!(false), &json!(["U1"]))
    );
}

/// KT-TOOLS-3.1
#[test]
fn models_go_by_a_pattern_of_their_file_name() {
    let model = |file: &str| {
        let path = format!("${{MODELS}}/M.3dshapes/{file}");
        m("board.types.Footprint3DModel")
            .with("filename", path)
            .pack()
    };
    for (name, left) in [
        ("R_06*", 1),
        ("R_0603.step", 1),
        ("*3dshapes*", 0),
        ("R_*", 0),
    ] {
        let mut world = board();
        for file in ["R_0603.step", "R_0805.step"] {
            world.items[1].push("definition.items", model(file));
        }
        let kicad = KiCad::new(world);
        // U1 has no model; one of the two is enough.
        let change = json!({"footprints": ["U1", "H1"], "remove_models": [name]});
        kicad.run("edit_footprints", json!({ "changes": [change] }));
        let count = kicad.item("f2").messages("definition.items").count();
        assert_eq!(count, left, "{name}");
    }
}

/// KT-TOOLS-1.4: a place that is read and written again stays.
#[test]
fn places_survive_the_round_trip() {
    let kicad = KiCad::new(board());
    for x in [0.1, 0.123_456, 100.000_001, -0.000_001, 2_147.483_637] {
        let to = |x: &Json| json!({"changes": [{"reference": "H1", "x": x}]});
        kicad.run("edit_footprints", to(&json!(x)));
        let row = kicad.run("list_items", json!({"kinds": ["footprint"], "query": "H1"}));
        assert_eq!(row["items"][0]["at"][0], json!(x));
        let again = kicad.run("edit_footprints", to(&row["items"][0]["at"][0]));
        assert_eq!(again["applied"], false);
    }
}

/// KT-TOOLS-2.1
#[test]
fn groups_and_new_footprints_are_checked_first() {
    let kicad = KiCad::new(board());
    let group = json!({"groups": [{"name": "g", "ids": ["t1", "gone"]}]});
    assert!(
        kicad
            .refusal("create_groups", group)
            .contains("no item gone")
    );
    let two = json!({"footprints": [{"library_id": "a:b", "x": 1, "y": 1}, {"library_id": "b", "x": 1, "y": 1}]});
    assert!(
        kicad
            .refusal("add_footprints", two)
            .contains("names no library")
    );
}

// ---- Fillets ----

/// A corner at 30, 20 whose tracks go to 20, 20 and 30, 30, with these items.
fn corner(items: Vec<Message>) -> KiCad {
    let mut world = board();
    world.items.extend(items);
    KiCad::new(world)
}

const THROUGH: [&str; 2] = ["BL_F_Cu", "BL_B_Cu"];

/// KT-TOOLS-3.5
#[test]
fn a_fillet_cuts_nothing_off() {
    let arc = m("board.types.Arc")
        .with("id.value", "x")
        .with("start", vector(29.0, 19.0))
        .with("mid", vector(28.95, 20.0))
        .with("end", vector(29.0, 21.0))
        .with("width.value_nm", 200_000)
        .with("layer", "BL_F_Cu")
        .with("net.name", "GND");
    let with_pad = footprint(
        "x",
        "X1",
        [30.4, 21.0],
        vec![pad("xp", "1", "GND", [30.4, 21.0])],
    );
    for (what, item) in [
        ("an end", track("x", "GND", [29.5, 20.0], [29.5, 10.0])),
        (
            "an end beside the line",
            track("x", "GND", [29.5, 19.85], [29.5, 10.0]),
        ),
        ("a crossing", track("x", "GND", [29.0, 21.0], [29.0, 10.0])),
        ("a via", via("x", "GND", [30.0, 20.5], THROUGH)),
        ("an arc", arc),
        ("a pad", with_pad),
    ] {
        let kicad = corner(vec![item]);
        let before = kicad.world().items.clone();
        let done = kicad.run("fillet_tracks", json!({"radius": 2, "ids": ["t1", "t2"]}));
        assert_eq!(
            (&done["applied"], &done["arcs"]),
            (&json!(false), &json!(0)),
            "{what}"
        );
        let why = done["skipped"][0]["why"].as_str().unwrap();
        assert!(why.contains("something else joins"), "{what}: {why}");
        assert_eq!(done["skipped"][0]["code"], "joined", "{what}");
        assert!(kicad.world().items == before, "{what}");
    }
}

/// KT-TOOLS-3.5
#[test]
fn a_fillet_is_made_where_nothing_is_lost() {
    for (what, item) in [
        (
            "an end farther away",
            track("x", "GND", [27.0, 20.0], [27.0, 10.0]),
        ),
        ("another net", track("x", "VCC", [29.5, 20.0], [29.5, 10.0])),
        (
            "another layer",
            track("x", "GND", [29.5, 20.0], [29.5, 10.0]).with("layer", "BL_B_Cu"),
        ),
        (
            "a buried via",
            via("x", "GND", [30.0, 20.5], ["BL_In1_Cu", "BL_In2_Cu"]),
        ),
        // It goes on from what stays, and only passes the piece.
        (
            "the next track",
            track("x", "GND", [20.0, 20.0], [29.0, 20.0]),
        ),
    ] {
        let kicad = corner(vec![item]);
        let done = kicad.run("fillet_tracks", json!({"radius": 2, "ids": ["t1", "t2"]}));
        assert_eq!(
            (&done["applied"], &done["arcs"]),
            (&json!(true), &json!(1)),
            "{what}: {done}"
        );
        assert_eq!(kicad.item("t1").int("end.x_nm"), 28_000_000, "{what}");
        assert_eq!(kicad.item("t2").int("start.y_nm"), 22_000_000, "{what}");
    }
    // Both ends of one track, with the arc of the first corner near the second.
    let kicad = corner(vec![track("x", "GND", [30.0, 30.0], [40.0, 30.0])]);
    kicad.world().items.retain(|i| item_id(i) != "v1");
    let done = kicad.run("fillet_tracks", json!({"radius": 4.9, "nets": ["GND"]}));
    assert_eq!(done["arcs"], 2, "{done}");
    let middle = kicad.item("t2");
    assert_eq!(
        (middle.int("start.y_nm"), middle.int("end.y_nm")),
        (24_900_000, 25_100_000)
    );
}

// ---- Connections ----

/// Part of a net: two pads `10 mm` apart with `pieces` tracks from the first one on.
fn chain(net: &str, y: f64, pieces: u32) -> Vec<Message> {
    let at = |n: u32| f64::from(n) * 2.0;
    let pads = [("a", 0.0), ("b", 10.0)].map(|(part, x)| {
        let id = format!("{net}{part}");
        let pad = pad(&format!("{id}-pad"), "1", net, [x, y]);
        footprint(&id, &format!("{net}_{part}"), [x, y], vec![pad])
    });
    let tracks = (0..pieces).map(|n| {
        let id = format!("{net}-t{n}");
        track(&id, net, [at(n), y], [at(n + 1), y])
    });
    pads.into_iter().chain(tracks).collect()
}

/// KT-TOOLS-3.4: with one question for all nets at each step along them.
#[test]
fn open_connections_are_found_in_few_questions() {
    let mut items = Vec::new();
    for n in 0..100 {
        let pieces = if n % 10 == 0 { 3 } else { 5 };
        items.extend(chain(&format!("N{n:02}"), f64::from(n), pieces));
    }
    let kicad = KiCad::new(World {
        items,
        documents: vec![("DOCTYPE_PCB", "a")],
        ..World::default()
    });
    let done = kicad.run("check_connectivity", json!({"nets": ["N*"]}));
    assert_eq!(done["total"], 10, "{done}");
    assert_eq!(
        done["unconnected"][1],
        json!({"net": "N10", "parts": [["N10_a.1"], ["N10_b.1"]]})
    );
    let world = kicad.world();
    let questions = world.log.iter().filter(|c| *c == "GetConnectedItems");
    let questions = questions.count();
    assert!(questions <= 10, "{questions} questions");
}

/// KT-TOOLS-3.4: what KiCad gives without a net belongs to the net that was asked about.
#[test]
fn a_connection_through_something_without_a_net_counts() {
    let mut world = board();
    world.items = chain("A", 0.0, 3);
    world.items.extend(chain("B", 5.0, 5));
    world.bridge = Some(("A-t2", "Ab-pad"));
    let kicad = KiCad::new(world);
    let done = kicad.run("check_connectivity", json!({}));
    assert_eq!(done["total"], 0, "{done}");
}

/// KT-OPS-2.2
#[test]
fn a_program_rounds_corners_and_learns_why_others_stay() {
    let kicad = corner(vec![
        track("a", "VCC", [1.0, 40.0], [2.0, 40.0]),
        track("b", "VCC", [2.0, 40.0], [2.0, 50.0]),
        track("c", "VCC", [1.0, 60.0], [9.0, 60.0]).with("width.value_nm", 300_000),
        track("d", "VCC", [9.0, 60.0], [9.0, 70.0]),
        track("e", "VCC", [1.0, 80.0], [9.0, 80.0]).with("locked", "LS_LOCKED"),
        track("f", "VCC", [9.0, 80.0], [9.0, 90.0]),
    ]);
    let board = kicad.client.board().unwrap();
    let options = FilletOptions {
        radius: 2_000_000,
        ..FilletOptions::default()
    };
    let look = Step {
        dry_run: true,
        ..Step::default()
    };
    let plan = ops::fillet(&board, &options, &look).unwrap();
    assert!(!plan.applied && kicad.count("Arc") == 0);
    let done = ops::fillet(&board, &options, &Step::default()).unwrap();
    assert!(done.applied);
    assert_eq!((done.arcs.len(), kicad.count("Arc")), (1, 1));
    let why = |report: &FilletReport| -> Vec<_> {
        let skipped = report.skipped.iter();
        skipped.map(|s| (s.corner.at[1], s.why)).collect()
    };
    let expected = [
        (40_000_000, NotRounded::TooShort),
        (60_000_000, NotRounded::WidthsDiffer),
        (80_000_000, NotRounded::Locked),
    ];
    assert_eq!((why(&plan), why(&done)), (expected.into(), expected.into()));
    assert_eq!(done.skipped[0].corner.tracks, ["a", "b"]);
}

// ---- Channels ----

/// Two channels, the first with copper. J1 and J2 have a pad without a net when `mounting` is set.
fn channels(mounting: bool, copper: Vec<Message>) -> KiCad {
    let one = |n: u32, x: f64| {
        let net = |l: &str| format!("CH{n}_{l}");
        let mut pads = vec![pad(&format!("j{n}a"), "1", &net("A"), [x, 10.0])];
        if mounting {
            pads.push(pad(&format!("j{n}m"), "MP", "", [x + 1.0, 10.0]));
        }
        let anchor = footprint(&format!("j{n}"), &format!("J{n}"), [x, 10.0], pads);
        let pads = vec![pad(&format!("r{n}b"), "1", &net("B"), [x, 14.0])];
        let other = footprint(
            &format!("r{n}"),
            &format!("R{n}"),
            [x, 13.0 + f64::from(n)],
            pads,
        );
        [(anchor, "j"), (other, "r")].map(|(footprint, symbol)| {
            footprint
                .with("symbol_sheet_name", format!("/Channel {n}/"))
                .with("symbol_sheet_filename", "ch.kicad_sch")
                .with_all(
                    "symbol_path.path",
                    [m("common.types.KIID").with("value", symbol)],
                )
        })
    };
    let mut items: Vec<_> = one(1, 10.0).into();
    items.extend(one(2, 110.0));
    items.extend(copper);
    KiCad::new(World {
        items,
        documents: vec![("DOCTYPE_PCB", "a")],
        ..World::default()
    })
}

/// KT-TOOLS-3.3
#[test]
fn a_repeated_keep_out_still_keeps_out() {
    let area = |id: &str, by: f64| zone(id, "ZT_RULE_AREA", [9.0 + by, 9.0, 11.0 + by, 11.0]);
    for mounting in [true, false] {
        let copper = vec![
            area("keep", 0.0).with("rule_area_settings.keepout_tracks", true),
            area("place", 0.5).with("rule_area_settings.placement_enabled", true),
            area("far", 40.0).with("rule_area_settings.keepout_vias", true),
            zone("drop", "ZT_TEARDROP", [9.0, 9.0, 10.0, 10.0])
                .with("copper_settings.net.name", "CH1_A"),
            zone("fill", "ZT_COPPER", [9.0, 9.0, 11.0, 11.0])
                .with("copper_settings.net.name", "CH1_A"),
            track("none", "", [10.0, 10.0], [10.0, 11.0]),
        ];
        let kicad = channels(mounting, copper);
        let done = kicad.run("repeat_layout", json!({"source": "Channel 1"}));
        assert_eq!(done["channels"][0]["copied"], 2, "{done}");
        let (keep, fill) = (kicad.item("new-1"), kicad.item("new-2"));
        assert_eq!(keep.enumeration("type"), "ZT_RULE_AREA");
        assert!(keep.flag("rule_area_settings.keepout_tracks"));
        assert_eq!(fill.text("copper_settings.net.name"), "CH2_A");
        let again = kicad.run("repeat_layout", json!({"source": "Channel 1"}));
        assert_eq!(
            (&again["applied"], &again["moved"]),
            (&json!(false), &json!([]))
        );
        assert_eq!(kicad.count("Zone"), 7);
    }
}

/// KT-TOOLS-3.3
#[test]
fn a_sheet_named_twice_is_laid_out_once() {
    let kicad = channels(true, vec![track("t", "CH1_A", [10.0, 10.0], [10.0, 12.0])]);
    let own = json!({"source": "Channel 1", "targets": ["/Channel 1/"]});
    assert!(
        kicad
            .refusal("repeat_layout", own)
            .contains("the source itself")
    );
    let twice = json!({"source": "Channel 1", "targets": ["Channel 2", "/Channel 2/"]});
    let done = kicad.run("repeat_layout", twice);
    assert_eq!(done["channels"].as_array().unwrap().len(), 1);
    assert_eq!(kicad.count("Track"), 2);
    assert_eq!(done["moved"][0]["name"], "R2");
    assert_eq!(kicad.item("r2").int("position.y_nm"), 14_000_000);
}

/// KT-OPS-2.3
#[test]
fn a_program_repeats_a_layout() {
    let kicad = channels(true, vec![track("t", "CH1_A", [10.0, 10.0], [10.0, 12.0])]);
    let board = kicad.client.board().unwrap();
    let options = RepeatOptions::new("Channel 1");
    let look = Step {
        dry_run: true,
        ..Step::default()
    };
    let plan = ops::repeat_layout(&board, &options, &look).unwrap();
    assert!(!plan.applied && kicad.count("Track") == 1);
    let done = ops::repeat_layout(&board, &options, &Step::default()).unwrap();
    assert!(done.applied);
    assert_eq!(plan.channels, done.channels);
    let channel = &done.channels[0];
    assert_eq!(
        (&*channel.sheet, &*channel.anchor, channel.copied),
        ("/Channel 2/", "J2", 1)
    );
    assert_eq!(done.moved.iter().map(item_id).collect::<Vec<_>>(), ["r2"]);
    let again = ops::repeat_layout(&board, &options, &Step::default()).unwrap();
    assert!(!again.applied && again.moved.is_empty());
}

/// KT-TOOLS-3.3
#[test]
fn half_a_ring_is_not_the_whole() {
    let arc = |id: &str, net: &str, x: f64, bend: f64| {
        m("board.types.Arc")
            .with("id.value", id)
            .with("start", vector(x - 1.0, 10.0))
            .with("mid", vector(x, 10.0 + bend))
            .with("end", vector(x + 1.0, 10.0))
            .with("width.value_nm", 200_000)
            .with("layer", "BL_F_Cu")
            .with("net.name", net)
    };
    let kicad = channels(
        true,
        vec![
            arc("up", "CH1_A", 10.0, -1.0),
            arc("down", "CH1_A", 10.0, 1.0),
            arc("there", "CH2_A", 110.0, 1.0),
        ],
    );
    let done = kicad.run("repeat_layout", json!({"source": "Channel 1"}));
    assert_eq!(
        (&done["channels"][0]["copied"], kicad.count("Arc")),
        (&json!(1), 4)
    );
}

/// KT-TOOLS-3.3
#[test]
fn copper_does_not_lose_its_net_in_another_channel() {
    let kicad = channels(true, vec![track("t", "CH1_B", [10.0, 14.0], [12.0, 14.0])]);
    {
        let mut world = kicad.world();
        let place = world.place("r2");
        world.items[place].clear("definition.items");
        let bare = pad("r2b", "1", "", [110.0, 15.0]).pack();
        world.items[place].push("definition.items", bare);
    }
    let done = kicad.run("repeat_layout", json!({"source": "Channel 1"}));
    assert_eq!(done["channels"][0]["nets_left_out"], json!(["CH1_B"]));
    assert_eq!(kicad.count("Track"), 1);
}

/// KT-TOOLS-3.3: each copy is looked for among much other copper.
#[test]
fn copper_that_is_there_is_found_among_much() {
    let row = |n: u32, at: f64| [[at, 10.0], [at, 10.0 + f64::from(n) / 1000.0]];
    let mut copper = Vec::new();
    for n in 1..=400 {
        let [a, b] = row(n, 10.0);
        copper.push(track(&format!("a{n}"), "CH1_A", a, b));
        // Every other one is in the second channel already, from its other end.
        if n % 2 == 0 {
            let [a, b] = row(n, 110.0);
            copper.push(track(&format!("b{n}"), "CH2_A", b, a));
        }
    }
    for n in 0..4000 {
        let x = 200.0 + f64::from(n) / 100.0;
        copper.push(track(&format!("c{n}"), "GND", [x, 50.0], [x, 60.0]));
    }
    let kicad = channels(true, copper);
    let done = kicad.run("repeat_layout", json!({"source": "Channel 1"}));
    assert_eq!(done["channels"][0]["copied"], 200);
}

/// KT-TOOLS-3.7
#[test]
fn a_refresh_keeps_the_fields() {
    let mut world = board();
    let own = field("MPN", "CHOSEN").with("text.text.position", vector(1.0, 2.0));
    for item in [field("Note", "mine"), own] {
        world.items[0].push("definition.items", item.pack());
    }
    let kicad = KiCad::new(world);
    let done = kicad.run("refresh_footprints", json!({"footprints": ["U1"]}));
    assert_eq!(done["footprints"][0]["lost_nets"], json!(["2"]));
    let footprint = kicad.item("f1");
    let parts = footprint
        .messages("definition.items")
        .filter_map(Message::unpack);
    let fields: Vec<_> = parts.filter(|p| p.kind() == "Field").collect();
    let texts: Vec<_> = fields
        .iter()
        .map(|f| (f.text("name"), f.text("text.text.text")))
        .collect();
    assert_eq!(
        texts,
        [("MPN", "CHOSEN"), ("Series", "LIBRARY"), ("Note", "mine")]
    );
    assert_eq!(fields[0].int("text.text.position.y_nm"), 2_000_000);
    // The one that was looked at is gone.
    assert_eq!(kicad.count("FootprintInstance"), 4);
}

/// KT-TOOLS-3.7
#[test]
fn a_refresh_brings_the_model_with_its_link() {
    let mut world = board();
    let model = m("common.types.EmbeddedFile")
        .with("name", "case.step")
        .with("type", "EFT_MODEL")
        .with("data", vec![0_u8, 255, 17])
        .with("data_hash", "new");
    world.library_model = Some(model.clone());

    // U1 has no files. H1 has an older model and its own datasheet.
    let stale = model
        .clone()
        .with("data", vec![1_u8])
        .with("data_hash", "old");
    world.board_model = Some(stale.clone());
    let sheet = m("common.types.EmbeddedFile")
        .with("name", "sheet.pdf")
        .with("type", "EFT_DATASHEET")
        .with("data", vec![2_u8, 3])
        .with("data_hash", "sheet");
    let link = m("board.types.Footprint3DModel").with("filename", "kicad-embed://case.step");
    world.items[1]
        .set(
            "datasheet_field",
            field("Datasheet", "kicad-embed://sheet.pdf"),
        )
        .push("definition.items", link.pack())
        .push("embedded_files.files", stale)
        .push("embedded_files.files", sheet.clone());

    let model = model.with("name", "case_2.step");
    let link = link.with("filename", "kicad-embed://case_2.step");
    let before = world.items.clone();
    let kicad = KiCad::new(world);
    let refresh = |dry_run: bool| {
        kicad.run(
            "refresh_footprints",
            json!({"footprints": ["U1", "H1"], "dry_run": dry_run}),
        )
    };
    assert_eq!(refresh(true)["applied"], false);
    assert_eq!(kicad.world().items, before);
    for _ in 0..2 {
        assert_eq!(refresh(false)["applied"], true);
        assert_eq!(kicad.count("FootprintInstance"), 4);
        for (id, count) in [("f1", 1), ("f2", 2)] {
            let item = kicad.item(id);
            let mut models = item
                .messages("definition.items")
                .filter_map(Message::unpack)
                .filter(|part| part.kind() == "Footprint3DModel");
            assert_eq!(models.next().as_ref(), Some(&link));
            assert!(models.next().is_none());
            let files: Vec<_> = item.messages("embedded_files.files").collect();
            assert_eq!(files.len(), count);
            assert!(files.contains(&&model));
            if id == "f2" {
                assert!(files.contains(&&sheet));
                assert_eq!(
                    item.text("datasheet_field.text.text.text"),
                    "kicad-embed://sheet.pdf"
                );
            }
        }
    }
}

// ---- Reading ----

/// KT-TOOLS-1.9
#[test]
fn what_is_in_a_region() {
    let mut world = board();
    let shape = |id: &str, by: f64| {
        m("board.types.BoardGraphicShape")
            .with("id.value", id)
            .with("shape.segment.start", vector(1.0 + by, 1.0))
            .with("shape.segment.end", vector(2.0 + by, 2.0))
    };
    let group = m("board.types.Group").with("id.value", "group");
    let bow = m("board.types.Arc")
        .with("id.value", "bow")
        .with("start", vector(1.0, 9.0))
        .with("mid", vector(5.0, 12.0))
        .with("end", vector(9.0, 9.0));
    world.items.extend([
        zone("around", "ZT_COPPER", [-9.0, -9.0, 99.0, 99.0]),
        zone("far", "ZT_COPPER", [20.0, 20.0, 99.0, 99.0]),
        shape("line", 0.0),
        shape("off", 30.0),
        group,
        bow,
    ]);
    let kicad = KiCad::new(world);
    let found = kicad.run("list_items", json!({"region": [0, 0, 10, 10]}));
    let items = found["items"].as_array().unwrap();
    let mut ids: Vec<_> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["around", "f1", "line", "v2"]);
    let line = items.iter().find(|i| i["id"] == "line").unwrap();
    assert_eq!(line["box"], json!([1.0, 1.0, 2.0, 2.0]));
    assert_eq!(
        (&found["total"], &found["without_place"]),
        (&json!(4), &json!(1))
    );
}

/// KT-TOOLS-1.1
#[test]
fn a_pad_without_copper_is_listed_as_the_others() {
    let mut world = board();
    let mut bare = pad("p3", "3", "", [11.0, 10.0]);
    bare.clear("pad_stack.copper_layers");
    world.items[0].push("definition.items", bare.pack());
    let kicad = KiCad::new(world);
    let found = kicad.run("get_footprint_pads", json!({"footprints": ["U1"]}));
    let pads = found["footprints"][0]["pads"].as_array().unwrap();
    assert_eq!(
        (&pads[2]["number"], &pads[2]["kind"]),
        (&json!("3"), &Json::Null)
    );
    assert_eq!(
        (&pads[0]["size"], &pads[2]["size"]),
        (&json!([1.0, 1.0]), &Json::Null)
    );
}

// ---- Zones ----

const LOW: [f64; 4] = [0.0, 0.0, 100.0, 100.0];
const HIGH: [f64; 4] = [40.0, 40.0, 60.0, 60.0];

/// A pour on a net, filled on the front.
fn pour(id: &str, net: &str, priority: i64, place: [f64; 4]) -> Message {
    let fill = zone("", "ZT_COPPER", place).message("outline").cloned();
    zone(id, "ZT_COPPER", place)
        .with("name", id.to_uppercase())
        .with("priority", priority)
        .with("copper_settings.net.name", net)
        .with("copper_settings.min_thickness.value_nm", 250_000)
        .with("filled", true)
        .with(
            "filled_polygons",
            m("board.types.ZoneFilledPolygons")
                .with("layer", "BL_F_Cu")
                .with("shapes", fill.unwrap()),
        )
}

/// A board with zones: `a` below everything, and `b` and `c` over it with the same priority.
fn poured() -> World {
    World {
        documents: vec![("DOCTYPE_PCB", "a")],
        items: vec![
            pour("a", "GND", 0, LOW),
            pour("b", "VCC", 2, HIGH),
            pour("c", "CH1_A", 2, [55.0, 55.0, 70.0, 70.0]),
            zone("r", "ZT_RULE_AREA", HIGH).with("rule_area_settings.keepout_tracks", true),
            zone("t", "ZT_TEARDROP", HIGH),
        ],
        ..World::default()
    }
}

fn priorities(kicad: &KiCad) -> Vec<i64> {
    let ids = ["a", "b", "c"];
    ids.map(|id| kicad.item(id).int("priority")).to_vec()
}

/// KT-TOOLS-9.1
#[test]
fn zones_are_listed_in_the_order_of_filling() {
    let mut world = poured();
    world.locked = vec!["b".into()];
    let kicad = KiCad::new(world);
    let all = kicad.run("list_zones", json!({"outlines": true}));
    let zones = all["zones"].as_array().unwrap();
    let ids: Vec<_> = zones.iter().map(|z| z["id"].as_str().unwrap()).collect();
    // The larger identifier decides between b and c.
    assert_eq!(ids, ["c", "b", "a", "r"]);
    assert_eq!(all["teardrops"], 1);
    let b = &zones[1];
    assert_eq!((&b["locked"], &b["net"]), (&json!(true), &json!("VCC")));
    assert_eq!(b["filled"]["F.Cu"], json!({"area": 400.0, "pieces": 1}));
    assert_eq!(b["box"], json!([40.0, 40.0, 60.0, 60.0]));
    assert_eq!(b["outline"][2], json!([60.0, 60.0]));
    let over: Vec<_> = b["overlaps"].as_array().unwrap().iter().collect();
    assert_eq!(
        (&over[0]["id"], &over[0]["wins"]),
        (&json!("c"), &json!(true))
    );
    assert_eq!(
        (&over[0]["area"], &over[1]["wins"]),
        (&json!(25.0), &json!(false))
    );
    assert_eq!(zones[3]["keep_out"], json!(["tracks"]));

    let some = |args: Json| kicad.run("list_zones", args)["total"].clone();
    assert_eq!(some(json!({"nets": ["VCC", "CH?_*"]})), 2);
    assert_eq!(some(json!({"types": ["teardrop"]})), 1);
    assert_eq!(some(json!({"zones": ["A", "c"], "layers": ["F.Cu"]})), 2);
    assert_eq!(some(json!({"layers": ["B.Cu"]})), 0);
    let none = kicad.refusal("list_zones", json!({"zones": ["D"]}));
    assert!(none.contains("no zone D"), "{none}");
}

/// KT-TOOLS-9.2: what a tool is told comes back from `list_zones`.
#[test]
fn every_setting_goes_in_and_comes_out() {
    let kicad = KiCad::new(poured());
    let square = json!([[0, 0], [10, 0], [10, 10], [0, 10]]);
    let hatched = json!({
        "name": "H", "net": "GND", "layers": ["F.Cu", "In1.Cu"], "priority": 7, "clearance": 0.3, "min_width": 0.2,
        "pads": "thermal_for_through_holes", "thermal_gap": 0.4, "spoke_width": 0.6,
        "islands": "remove_small", "min_island_area": 2.5,
        "fill": "hatched",
        "hatch": {"width": 0.5, "gap": 0.8, "angle": 45.0, "min_hole": 0.3, "edge": "min_width",
            "offsets": [{"layer": "In1.Cu", "x": 0.1, "y": 0.2}]},
        "corner_smoothing": "fillet", "corner_radius": 1.5,
        "border": {"style": "full", "pitch": 0.7},
    });
    let thieving = json!({
        "layers": ["B.Cu"], "fill": "thieving",
        "thieving": {"pattern": "crosshatch", "size": 0.6, "gap": 0.9, "line_width": 0.2, "stagger": true, "angle": 30.0},
    });
    let rule = json!({
        "layers": ["F.Cu"], "keep_out": ["vias", "pads"],
        "placement": {"source": "component_class", "name": "Power", "enabled": true},
    });
    let graphic = json!({"layers": ["F.SilkS"], "min_width": 0.15, "fill": "solid"});
    let given = [hatched, thieving, rule, graphic];
    let zones = given.iter().map(|z| {
        let mut z = z.clone();
        z["outline"] = square.clone();
        z
    });
    let done = kicad.run("add_zones", json!({"zones": zones.collect::<Vec<_>>()}));
    assert!(done["filled"].is_array(), "{done}");
    let kinds = ["copper", "copper", "rule_area", "graphic"];
    for (at, (given, kind)) in given.iter().zip(kinds).enumerate() {
        let id = done["created"][at]["id"].clone();
        let listed = kicad.run("list_zones", json!({"zones": [id]}))["zones"][0].clone();
        assert_eq!(listed["type"], kind);
        for (key, value) in given.as_object().unwrap() {
            assert_eq!(&listed[key], value, "{key}");
        }
    }
    // The first numbers that no zone has: 0 and 2 are taken, and 7 by the first of the call.
    let priority = |id: &str| kicad.item(id).int("priority");
    assert_eq!([priority("new-2"), priority("new-4")], [1, 3]);
}

/// KT-TOOLS-9.2 and 9.3
#[test]
fn settings_that_do_not_fit_a_zone_are_refused() {
    let kicad = KiCad::new(poured());
    let square = json!([[0, 0], [10, 0], [10, 10], [0, 10]]);
    let add = |more: Json| {
        let mut zone = json!({"net": "GND", "layers": ["F.Cu"], "outline": square});
        for (key, value) in more.as_object().unwrap() {
            zone[key] = value.clone();
        }
        ("add_zones", json!({ "zones": [zone] }))
    };
    let edit = |more: Json| ("edit_zones", json!({ "changes": [more] }));
    for ((tool, args), says) in [
        (
            add(json!({"outline": [[0, 0], [9, 9], [9, 0], [0, 4]]})),
            "crosses or touches itself",
        ),
        (add(json!({"outline": null})), "needs an outline"),
        (add(json!({"layers": null})), "needs layers"),
        (add(json!({"net": null})), "net is missing"),
        (
            add(json!({"net": null, "layers": ["F.Cu", "F.SilkS"]})),
            "copper layers or on others",
        ),
        (
            add(json!({"net": null, "layers": ["F.SilkS"], "clearance": 1})),
            "clearance is for copper",
        ),
        (
            add(json!({"layers": ["In7.Cu"]})),
            "does not use the layer In7.Cu",
        ),
        (add(json!({"name": "A"})), "would be named A"),
        (add(json!({"covers_board": true})), "give one of outline"),
        (add(json!({"clearance": 101})), "KiCad takes 0 to 100"),
        (add(json!({"min_width": 0.01})), "KiCad takes 0.025 to 100"),
        (
            add(json!({"min_width": 0.6, "spoke_width": 0.5})),
            "below the min_width",
        ),
        (
            add(json!({"hatch": {"gap": 1}})),
            "for a zone with the fill hatched",
        ),
        (
            add(json!({"fill": "hatched", "hatch": {"gap": 0.1}})),
            "below the min_width",
        ),
        (
            add(json!({"fill": "hatched", "hatch": {"offsets": [{"layer": "B.Cu"}]}})),
            "not on the layer B.Cu",
        ),
        (add(json!({"fill": "thieving"})), "on no net"),
        (
            add(json!({"fill": "thieving", "net": null, "layers": ["*.Cu"]})),
            "on one layer",
        ),
        (
            add(json!({"corner_smoothing": "fillet"})),
            "need each other",
        ),
        (add(json!({"border": {"pitch": 5}})), "KiCad takes 0.1 to 2"),
        (
            add(json!({"net": null, "placement": {"source": "sheet"}})),
            "needs a source and the name",
        ),
        (edit(json!({"zones": ["A"]})), "nothing to change"),
        (
            edit(json!({"zones": ["A"], "keep_out": ["vias"]})),
            "keep_out is for rule areas",
        ),
        (
            edit(json!({"zones": ["r"], "net": "GND"})),
            "net is for copper",
        ),
        (
            edit(json!({"zones": ["r"], "keep_out": []})),
            "keeps something out",
        ),
        (
            edit(json!({"zones": ["*"], "name": "X"})),
            "is for one zone",
        ),
        (
            edit(json!({"zones": ["A"], "name": "B"})),
            "would be named B",
        ),
        (
            edit(json!({"zones": ["A"], "layers": ["F.SilkS"]})),
            "cannot be on",
        ),
        (edit(json!({"zones": ["t"], "net": "VCC"})), "is a teardrop"),
        (
            edit(json!({"zones": ["A"], "locked": true})),
            "only with its window",
        ),
        (("edit_zones", json!({})), "nothing to change or delete"),
        (
            (
                "edit_zones",
                json!({"delete": ["A"], "changes": [{"zones": ["A"], "net": "VCC"}]}),
            ),
            "changed and deleted",
        ),
    ] {
        let error = kicad.refusal(tool, args.clone());
        assert!(error.contains(says), "{args}: {error}");
    }
}

/// KT-TOOLS-9.2: outlines from what is on the board.
#[test]
fn a_zone_takes_its_outline_from_the_board() {
    let mut world = poured();
    let line = |id: &str, a: [f64; 2], b: [f64; 2]| {
        m("board.types.BoardGraphicShape")
            .with("id.value", id)
            .with("layer", "BL_Edge_Cuts")
            .with("shape.segment.start", vector(a[0], a[1]))
            .with("shape.segment.end", vector(b[0], b[1]))
    };
    let circle = m("board.types.BoardGraphicShape")
        .with("id.value", "circle")
        .with("layer", "BL_F_SilkS")
        .with("shape.circle.center", vector(5.0, 5.0))
        .with("shape.circle.radius_point", vector(8.0, 5.0));
    world.items.extend([
        line("e1", [0.0, 0.0], [30.0, 0.0]),
        line("e2", [30.0, 0.0], [30.0, 20.0]),
        circle,
    ]);
    let kicad = KiCad::new(world);
    kicad.run(
        "add_zones",
        json!({"zones": [
            {"net": "GND", "layers": ["*.Cu"], "covers_board": true},
            {"net": "GND", "layers": ["B.Cu"], "outline_from": "circle"},
            {"like": "B", "layers": ["B.Cu"], "dx": 10, "turn": 90},
        ]}),
    );
    let listed = |id: &str| {
        let args = json!({"zones": [id], "outlines": true});
        kicad.run("list_zones", args)["zones"][0].clone()
    };
    let board = listed("new-1");
    assert_eq!(board["box"], json!([0.0, 0.0, 30.0, 20.0]));
    assert_eq!(board["layers"].as_array().unwrap().len(), 4);
    let circle = listed("new-2");
    assert_eq!(
        (&circle["arcs"], &circle["box"]),
        (&json!(2), &json!([2.0, 2.0, 8.0, 8.0]))
    );
    let copy = listed("new-3");
    assert_eq!(
        (&copy["net"], &copy["layers"]),
        (&json!("VCC"), &json!(["B.Cu"]))
    );
    assert_eq!(copy["box"], json!([50.0, 40.0, 70.0, 60.0]));
    assert!(copy["name"].is_null() && copy["filled"] == json!({}));
    let error = kicad.refusal(
        "add_zones",
        json!({"zones": [{"net": "GND", "layers": ["F.Cu"], "outline_from": "e1"}]}),
    );
    assert!(error.contains("not a polygon"), "{error}");
}

/// KT-TOOLS-9.3
#[test]
fn zones_are_changed_cut_and_deleted_in_one_step() {
    let kicad = KiCad::new(poured());
    let slit = json!([[48, 30], [52, 30], [52, 70], [48, 70]]);
    let args = |dry_run: bool| {
        json!({
            "dry_run": dry_run,
            "changes": [
                {"zones": ["A"], "net": "VCC", "name": "Plane"},
                {"zones": ["B"], "cut_outs": [slit]},
            ],
            "delete": ["C"],
        })
    };
    let dry = kicad.run("edit_zones", args(true));
    assert_eq!(
        (&dry["applied"], &dry["filled"]),
        (&json!(false), &Json::Null)
    );
    assert!(kicad.has("c") && kicad.world().log.is_empty());

    let done = kicad.run("edit_zones", args(false));
    assert_eq!(done["deleted"][0]["name"], "C");
    let steps = kicad.world().log.clone();
    let commits = steps.iter().filter(|s| *s == "CMA_COMMIT").count();
    assert_eq!(
        (commits, steps.last().unwrap().as_str()),
        (1, "StartRefillZonesTask")
    );
    let (plane, part, piece) = (kicad.item("a"), kicad.item("b"), kicad.item("new-1"));
    assert_eq!(plane.text("copper_settings.net.name"), "VCC");
    assert!(!plane.flag("filled") && plane.list("filled_polygons").is_empty());
    let area = |z: &Message| {
        let area = kicad.run("list_zones", json!({"zones": [item_id(z)]}));
        area["zones"][0]["area"].as_f64().unwrap()
    };
    assert_eq!([area(&part), area(&piece)], [160.0, 160.0]);
    assert_eq!(
        (piece.text("copper_settings.net.name"), piece.text("name")),
        ("VCC", "")
    );

    // Only a name: no copper changes.
    let named = kicad.run(
        "edit_zones",
        json!({"changes": [{"zones": ["a"], "name": "P"}]}),
    );
    assert!(named["filled"].is_null(), "{named}");
    let same = kicad.run(
        "edit_zones",
        json!({"changes": [{"zones": ["a"], "name": "P"}]}),
    );
    assert_eq!(
        (&same["applied"], &same["unchanged"]),
        (&json!(false), &json!(["P"]))
    );
    let all = kicad.refusal(
        "edit_zones",
        json!({"changes": [{"zones": ["b"], "cut_outs": [[[0, 0], [99, 0], [99, 99], [0, 99]]]}]}),
    );
    assert!(all.contains("delete it instead"), "{all}");
}

/// KT-TOOLS-9.4
#[test]
fn a_locked_zone_stays_locked() {
    let mut world = poured();
    world.locked = vec!["b".into()];
    world.selected = Some(vec!["a".into()]);
    let kicad = KiCad::new(world);
    let change = json!([{"zones": ["B"], "clearance": 0.4}]);
    let error = kicad.refusal("edit_zones", json!({ "changes": change }));
    assert!(error.contains("B is locked"), "{error}");
    let args = json!({"changes": change, "include_locked": true});
    let done = kicad.run("edit_zones", args.clone());
    assert!(done["notes"].is_null(), "{done}");
    assert_eq!(kicad.world().locked, ["b"]);
    assert_eq!(
        kicad.world().selected.as_deref(),
        Some(&["a".to_owned()][..])
    );

    let lock = |locked: bool| json!({"changes": [{"zones": ["B"], "locked": locked}]});
    kicad.run("edit_zones", lock(false));
    assert_eq!(kicad.world().locked, Vec::<String>::new());
    kicad.run("edit_zones", lock(true));
    assert_eq!(kicad.world().locked, ["b"]);

    // Without a window it is said.
    kicad.world().selected = None;
    let mut args = args;
    args["changes"][0]["clearance"] = json!(0.5);
    let done = kicad.run("edit_zones", args);
    assert!(
        done["notes"][0]
            .as_str()
            .unwrap()
            .contains("not locked now"),
        "{done}"
    );
    kicad.world().locked = vec!["b".into()];
    let raw = kicad.run(
        "edit_items",
        json!({"document": "pcb", "update": [{"id": "b", "name": "N"}]}),
    );
    assert!(
        raw["notes"][0].as_str().unwrap().contains("was locked"),
        "{raw}"
    );
}

/// KT-TOOLS-9.4
#[test]
fn what_the_api_cannot_keep_is_said() {
    let mut world = poured();
    world.text = "(kicad_pcb (zone (uuid \"b\") (fill (hatch_smoothing_level 2) (hatch_smoothing_value 0.2)))
        (zone (uuid \"r\") (placement (enabled yes) (link \"x\"))))";
    let kicad = KiCad::new(world);
    let done = kicad.run(
        "edit_zones",
        json!({"changes": [{"zones": ["B", "r"], "border": {"style": "line"}}]}),
    );
    let notes = done["notes"].to_string();
    assert!(
        notes.contains("smoothing") && notes.contains("link to other"),
        "{notes}"
    );
}

/// KT-TOOLS-9.5
#[test]
fn zones_get_another_order() {
    let kicad = KiCad::new(poured());
    let order = |args: Json| {
        let done = kicad.run("reorder_zones", args);
        let ids = done["order"].as_array().unwrap().clone();
        let ids: Vec<_> = ids
            .iter()
            .map(|z| z["id"].as_str().unwrap().to_owned())
            .collect();
        (ids.join(""), done["changed"].clone())
    };
    assert_eq!(
        order(json!({"move": "A", "to": "top"})),
        ("acb".into(), json!(1))
    );
    assert_eq!(priorities(&kicad), [3, 2, 2]);
    assert_eq!(
        order(json!({"move": "A", "to": "bottom"})),
        ("cba".into(), json!(1))
    );
    assert_eq!(priorities(&kicad), [0, 2, 2]);
    // b passes c, which it overlaps.
    assert_eq!(
        order(json!({"move": "B", "to": "up"})),
        ("bca".into(), json!(1))
    );
    assert_eq!(priorities(&kicad), [0, 3, 2]);
    assert_eq!(
        order(json!({"move": "A", "above": "C"})),
        ("bac".into(), json!(2))
    );
    assert_eq!(order(json!({"order": ["C", "A", "B"]})).0, "cab");
    // Then it is as asked for.
    assert_eq!(order(json!({"order": ["C", "A", "B"]})).1, 0);
    // The small ones go over the large one, and the smaller of two that meet over the other.
    assert_eq!(order(json!({"automatic": true})).0, "cba");

    for (args, says) in [
        (json!({}), "give one of order"),
        (json!({"move": "A"}), "one of to, above and below"),
        (json!({"order": ["A", "a"]}), "twice"),
        (json!({"move": "r", "to": "top"}), "is not filled"),
        (json!({"move": "C", "to": "up"}), "on top there"),
    ] {
        let error = kicad.refusal("reorder_zones", args);
        assert!(error.contains(says), "{error}");
    }
    kicad.world().locked = vec!["a".into(), "b".into(), "c".into()];
    let error = kicad.refusal("reorder_zones", json!({"move": "C", "to": "bottom"}));
    assert!(error.contains("locked zone"), "{error}");
}

/// KT-TOOLS-9.5: more pads and vias of its own net put a zone over another one.
#[test]
fn a_zone_with_more_joints_goes_first() {
    let mut world = poured();
    world.items.truncate(2);
    let via = |id: &str, net: &str, x: f64| {
        m("board.types.Via")
            .with("id.value", id)
            .with("net.name", net)
            .with("position", vector(x, 50.0))
            .with_all("pad_stack.layers", ["BL_F_Cu", "BL_B_Cu"])
    };
    world.items.extend([
        via("v1", "GND", 45.0),
        via("v2", "GND", 50.0),
        via("v3", "VCC", 55.0),
        via("v4", "VCC", 90.0),
    ]);
    let kicad = KiCad::new(world);
    let done = kicad.run("reorder_zones", json!({"automatic": true}));
    assert_eq!(done["order"][0]["name"], "A");
}

/// KT-TOOLS-9.6
#[test]
fn zones_are_merged() {
    let mut world = poured();
    world
        .items
        .push(pour("d", "GND", 5, [90.0, 0.0, 120.0, 100.0]));
    world
        .items
        .push(pour("e", "GND", 0, [200.0, 0.0, 210.0, 10.0]));
    let kicad = KiCad::new(world);
    let error = |zones: Json| kicad.refusal("merge_zones", json!({ "zones": zones }));
    assert!(error(json!(["A", "B"])).contains("differ in net"));
    assert!(error(json!(["A", "E"])).contains("do not touch"));
    assert!(error(json!(["A"])).contains("two zones"));
    kicad.run("merge_zones", json!({"zones": ["A", "D"]}));
    assert!(!kicad.has("d"));
    assert_eq!(kicad.item("a").int("priority"), 5);
    let whole = kicad.run("list_zones", json!({"zones": ["A"]}))["zones"][0].clone();
    assert_eq!(whole["area"], 12000.0);
}

/// KT-TOOLS-9.7
#[test]
fn zones_are_filled_and_unfilled_by_name() {
    let kicad = KiCad::new(poured());
    let done = kicad.run("refill_zones", json!({"zones": ["B"]}));
    let filled = done["filled"].as_array().unwrap();
    assert_eq!((filled.len(), &filled[0]["name"]), (1, &json!("B")));
    let rule = kicad.refusal("refill_zones", json!({"zones": ["r"]}));
    assert!(rule.contains("has no copper"), "{rule}");
    kicad.run("refill_zones", json!({"zones": ["B"], "unfill": true}));
    assert!(!kicad.item("b").flag("filled") && kicad.item("a").flag("filled"));
    kicad.run("refill_zones", json!({"unfill": true}));
    assert!(!kicad.item("a").flag("filled"));
    let quiet = kicad.run(
        "edit_zones",
        json!({"changes": [{"zones": ["A"], "clearance": 1}], "refill": false}),
    );
    assert!(quiet["notes"][0].as_str().unwrap().contains("refill_zones"));
}
