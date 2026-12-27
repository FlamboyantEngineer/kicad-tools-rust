//! The open board and schematic as tools for an agent: a name, a description and a JSON schema for
//! each, and [`Toolbox::call`] to run one. A server for the Model Context Protocol, or a program
//! that talks to a language model, passes them on as they are.
//!
//! Lengths are millimetres with Y down and angles are degrees, as KiCad's editors show them. Every
//! tool that edits makes one undo step, and takes `dry_run` to say what it would do.
//!
//! ```no_run
//! use kicad_tools::live::tools::{Toolbox, tools};
//! use serde_json::json;
//!
//! for tool in tools() {
//!     println!("{}: {}", tool.name, tool.description);
//! }
//! let kicad = Toolbox::connect()?;
//! kicad.call("edit_footprints", &json!({"changes": [{"reference": "U1", "x": 40, "y": 25}]}))?;
//! # Ok::<(), kicad_tools::live::ApiError>(())
//! ```

mod arguments;
mod board;
mod files;
mod items;
mod librarian;
mod library;
mod models;
mod pictures;
mod review;
mod routing;
mod schematic;
mod session;
mod settings;
mod sheets;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value as Json, json};

pub use pictures::{Picture, PictureFormat};
pub use session::Session;

use super::client::renewed;
use super::proto::Message;
use super::{
    ApiError, Board, Client, Document, DocumentKind, LibraryType, Options, Schematic, Sheet, nm,
    to_mm,
};

/// One tool.
#[derive(Debug, Clone)]
pub struct Tool {
    /// Its name.
    pub name: &'static str,
    /// What it does, for the agent.
    pub description: &'static str,
    /// What it may change.
    pub effect: Effect,
    /// What it works on. [`Toolbox::target`] gives the document that a call changes.
    pub scope: Scope,
    /// The JSON schema of its arguments.
    pub schema: Json,
}

/// What a tool may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nothing in the design. The view and selection count as nothing.
    Reads,
    /// The open document, in one step of KiCad's undo.
    Edits,
    /// Files, or settings that KiCad's undo does not cover.
    Writes,
}

/// What a tool works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The open board.
    Board,
    /// The open schematic.
    Schematic,
    /// The open board or schematic, or the project it is of.
    Either,
    /// Libraries, and every design that uses them.
    Libraries,
    /// Every KiCad that runs.
    Session,
}

/// A tool with its code.
struct Entry {
    name: &'static str,
    description: &'static str,
    effect: Effect,
    scope: Scope,
    /// The properties of the arguments' schema, as the inside of a JSON object.
    properties: &'static str,
    required: &'static [&'static str],
    run: fn(&Toolbox, &Args) -> Result<Json, ApiError>,
}

/// The kinds of documents the tools work on.
const KINDS: [&str; 2] = ["DOCTYPE_PCB", "DOCTYPE_SCHEMATIC"];

const GROUPS: [&[Entry]; 12] = [
    items::TOOLS,
    board::TOOLS,
    schematic::TOOLS,
    settings::TOOLS,
    library::TOOLS,
    librarian::TOOLS,
    librarian::extract::TOOLS,
    routing::TOOLS,
    review::TOOLS,
    sheets::TOOLS,
    pictures::TOOLS,
    models::TOOLS,
];

/// What every tool that edits takes besides its own arguments.
const EDIT: &str = r#"
    "description": {"type": "string", "description": "The name of the undo step."},
    "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."},
    "expected_revision": {"type": "string", "description": "The revision get_session gave. The edit is refused when the document has changed since."}"#;

/// Every tool.
///
/// # Panics
/// Never: a test reads every schema.
pub fn tools() -> Vec<Tool> {
    let entries = GROUPS.iter().copied().flatten();
    entries
        .map(|e| Tool {
            name: e.name,
            description: e.description,
            effect: e.effect,
            scope: e.scope,
            schema: schema(e),
        })
        .collect()
}

/// The schema of a tool's arguments, in which every object with named members allows no others.
fn schema(tool: &Entry) -> Json {
    let mut properties = Map::new();
    if tool.effect == Effect::Edits {
        properties.extend(object(EDIT));
    }
    properties.extend(object(tool.properties));
    // A tool that has no use for one of them says null.
    properties.retain(|_, p| !p.is_null());
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "required": tool.required,
    });
    arguments::close(&mut schema);
    schema
}

fn object(inside: &str) -> Map<String, Json> {
    serde_json::from_str(&format!("{{{inside}}}")).expect("the schemas in this module are JSON")
}

/// The tools with the running KiCad they work on. The board and the schematic may be open in one
/// instance or two.
#[derive(Debug, Clone)]
pub struct Toolbox {
    clients: Vec<Client>,
    snapshots: Arc<review::Snapshots>,
    /// The documents it is limited to, when it is.
    chosen: Option<Vec<Document>>,
    outputs: Vec<PathBuf>,
}

impl Toolbox {
    /// Uses every running KiCad 11 that answers.
    ///
    /// # Errors
    /// When none answers.
    pub fn connect() -> Result<Self, ApiError> {
        Client::connect_any(&Options::default()).map(Self::new)
    }

    /// Uses these instances, such as the one of a [`Server`](super::Server).
    pub fn new(clients: Vec<Client>) -> Self {
        Self {
            clients,
            snapshots: Arc::default(),
            chosen: None,
            outputs: Vec::new(),
        }
    }

    /// Limits the tools to these documents and their libraries, for when several boards or projects are open. Only the
    /// KiCad of each is asked, also after [`Toolbox::refresh`], which finds a document by its file.
    #[must_use]
    pub fn on(mut self, documents: Vec<Document>) -> Self {
        self.clients.clear();
        for document in &documents {
            let client = document.client();
            if !self.clients.iter().any(|c| c.socket() == client.socket()) {
                self.clients.push(client.clone());
            }
        }
        self.chosen = Some(documents);
        self
    }

    /// Lets the tool `export_file` write into these folders too, by a whole path. Without them it writes
    /// into the project's folder only.
    #[must_use]
    pub fn output_folders(mut self, folders: Vec<PathBuf>) -> Self {
        self.outputs = folders;
        self
    }

    /// The connections, one for each KiCad.
    pub fn clients(&self) -> &[Client] {
        &self.clients
    }

    /// Lets go of every KiCad that was closed and takes in those that were opened since. A connection to
    /// one that still runs stays, with what [`Toolbox::call`] remembers for comparing, also when that KiCad is
    /// busy or gives no answer just now.
    ///
    /// # Errors
    /// When no KiCad is left. The toolbox then stays as it is, so that it can be tried again.
    pub fn refresh(&mut self) -> Result<(), ApiError> {
        self.refresh_from(&crate::ipc::sockets())
    }

    fn refresh_from(&mut self, sockets: &[PathBuf]) -> Result<(), ApiError> {
        let mut clients = renewed(&self.clients, sockets)?;
        if self.chosen.is_some() {
            // One that is busy or gives no answer may have a chosen document.
            clients.retain(|c| {
                let open = KINDS.map(|kind| c.documents(kind));
                let mut open = open.iter();
                open.any(|found| {
                    let found = found.as_deref();
                    found.map_or(true, |all| all.iter().any(|d| self.takes(d)))
                })
            });
            if clients.is_empty() {
                return Err(ApiError::NotRunning(
                    "none of the chosen documents is open".into(),
                ));
            }
        }
        self.clients = clients;
        Ok(())
    }

    /// Whether the tools may work on this document.
    fn takes(&self, document: &Document) -> bool {
        let same = |a: &Document, b: &Document| {
            a.folder() == b.folder() && a.project_name() == b.project_name()
        };
        let kind = |d: &Document| d.spec().enumeration("type");
        self.chosen.as_ref().is_none_or(|chosen| {
            chosen.iter().any(|c| match kind(document).as_str() {
                "DOCTYPE_PROJECT" => same(c, document),
                kind_of => kind_of == kind(c) && same(c, document) && c.path() == document.path(),
            })
        })
    }

    /// Runs a tool.
    ///
    /// # Errors
    /// When there is no such tool, an argument does not fit, or KiCad refuses. The text is for the
    /// agent. After [`ApiError::is_uncertain`] it has to look before it tries again.
    pub fn call(&self, name: &str, arguments: &Json) -> Result<Json, ApiError> {
        let tool = entry(name)?;
        with_args(tool, arguments, |args| (tool.run)(self, args))
    }

    /// The document that [`Toolbox::call`] with these arguments changes, or whose project it changes, for a host that
    /// saves, locks or logs it before. It is `None` for a call that changes no open document of its own: one that only
    /// reads, a dry run, an export, and one that changes libraries with all designs that use them.
    ///
    /// # Errors
    /// When there is no such tool, an argument does not fit, or the document cannot be told, as for the call.
    pub fn target(&self, name: &str, arguments: &Json) -> Result<Option<Document>, ApiError> {
        let tool = entry(name)?;
        with_args(tool, arguments, |args| {
            if tool.effect == Effect::Reads || is_dry(args)? {
                return Ok(None);
            }
            Ok(match (tool.scope, name) {
                (Scope::Libraries | Scope::Session, _) | (_, "export_file") => None,
                (Scope::Board, _) => Some((*self.board()?).clone()),
                (Scope::Schematic, _) => Some((*self.schematic()?).clone()),
                (Scope::Either, "update_settings" | "update_net_classes") => {
                    Some(settings::document(self, args)?)
                }
                (Scope::Either, "send_command") if !items::is_change(args)? => None,
                (Scope::Either, _) => Some(self.document(args)?),
            })
        })
    }

    /// Takes the picture that the tool `capture_image` with these arguments takes, and returns it instead of
    /// a file. No file stays.
    ///
    /// # Errors
    /// As [`Toolbox::call`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use kicad_tools::live::tools::Toolbox;
    /// use serde_json::json;
    ///
    /// let picture = Toolbox::connect()?.capture(&json!({"document": "pcb"}))?;
    /// std::fs::write("board.svg", picture.with_background("#fff").bytes).unwrap();
    /// # Ok::<(), kicad_tools::live::ApiError>(())
    /// ```
    pub fn capture(&self, arguments: &Json) -> Result<Picture, ApiError> {
        with_args(&pictures::CAPTURE, arguments, |args| {
            pictures::take(self, args)?.read()
        })
    }

    /// Asks every KiCad that still runs. One that was closed takes its documents with it, so it does not
    /// get in the way of the others; one that is busy or gives no answer may have the document.
    ///
    /// # Errors
    /// The one of `ask`, or when no KiCad runs any more.
    fn each<T>(&self, ask: impl Fn(&Client) -> Result<T, ApiError>) -> Result<Vec<T>, ApiError> {
        let (mut answers, mut closed) = (Vec::new(), None);
        for client in &self.clients {
            match ask(client) {
                Ok(answer) => answers.push(answer),
                Err(e @ ApiError::NotRunning(_)) => closed = Some(e),
                Err(e) => return Err(e),
            }
        }
        if self.clients.is_empty() {
            closed = Some(ApiError::NotRunning("nothing is open".into()));
        }
        closed
            .filter(|_| answers.is_empty())
            .map_or(Ok(answers), Err)
    }

    fn find(&self, kind: &str) -> Result<Vec<Document>, ApiError> {
        let mut found = self.each(|c| c.documents(kind))?.concat();
        found.retain(|d| self.takes(d));
        Ok(found)
    }

    /// The open board, such as for a [`BurstBoard`](super::BurstBoard).
    ///
    /// # Errors
    /// When none or more than one is open, or a KiCad is busy or gives no answer.
    pub fn board(&self) -> Result<Board, ApiError> {
        only_board(self.find("DOCTYPE_PCB")?)
    }

    /// The open schematic.
    ///
    /// # Errors
    /// As [`Toolbox::board`].
    pub fn schematic(&self) -> Result<Schematic, ApiError> {
        only_schematic(self.find("DOCTYPE_SCHEMATIC")?)
    }

    /// The document an argument `document` names: `pcb` or `schematic`; without it, the only open
    /// one.
    fn document(&self, args: &Args) -> Result<Document, ApiError> {
        match args.text("document")? {
            Some("pcb") => Ok((*self.board()?).clone()),
            Some("schematic") => Ok((*self.schematic()?).clone()),
            Some(_) => Err(invalid("document is pcb or schematic")),
            None => {
                // An error of one is no sign that the other is meant.
                let boards = self.find("DOCTYPE_PCB")?;
                let schematics = self.find("DOCTYPE_SCHEMATIC")?;
                match (boards.is_empty(), schematics.is_empty()) {
                    (true, true) => Err(ApiError::NoDocument(DocumentKind::Any)),
                    (false, true) => Ok((*only_board(boards)?).clone()),
                    (true, false) => Ok((*only_schematic(schematics)?).clone()),
                    (false, false) => Err(invalid(
                        "a board and a schematic are open: name one with document",
                    )),
                }
            }
        }
    }
}

fn entry(name: &str) -> Result<&'static Entry, ApiError> {
    let mut entries = GROUPS.iter().copied().flatten();
    let tool = entries.find(|e| e.name == name);
    tool.ok_or_else(|| invalid(format!("there is no tool {name}")))
}

/// Runs `run` with the arguments of a tool once they fit its schema.
fn with_args<T>(
    tool: &Entry,
    arguments: &Json,
    run: impl FnOnce(&Args) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let empty = Map::new();
    let map = match arguments {
        Json::Null => &empty,
        Json::Object(map) => map,
        _ => return Err(invalid("the arguments are not an object")),
    };
    arguments::check(tool.name, &schema(tool), map)?;
    run(&Args(map))
}

fn only_board(mut found: Vec<Document>) -> Result<Board, ApiError> {
    match found.len() {
        1 => Ok(Board::new(found.remove(0))),
        0 => Err(ApiError::NoDocument(DocumentKind::Board)),
        _ => Err(several("board", &found)),
    }
}

fn only_schematic(mut found: Vec<Document>) -> Result<Schematic, ApiError> {
    found.dedup_by_key(|d| (d.folder(), d.project_name().to_owned()));
    match found.len() {
        1 => Ok(Schematic::new(&found[0])),
        0 => Err(ApiError::NoDocument(DocumentKind::Schematic)),
        _ => Err(several("schematic", &found)),
    }
}

fn several(kind: &str, found: &[Document]) -> ApiError {
    let files = found.iter().map(|d| match d.path() {
        Some(path) => path.display().to_string(),
        None => d.project_name().to_owned(),
    });
    let files = files.collect::<Vec<_>>().join(", ");
    invalid(format!(
        "more than one {kind} is open: {files}; close the others"
    ))
}

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::Invalid(why.into())
}

/// Whether a document is a board.
fn is_board(document: &Document) -> bool {
    document.spec().enumeration("type") == "DOCTYPE_PCB"
}

/// A text that is the same as long as the items of the document are. Zone fills do not count, nor do
/// settings, so that a refill or a changed page does not get in the way of an edit.
fn revision(document: &Document) -> Result<String, ApiError> {
    Ok(review::revision_of(&review::read_items(document)?))
}

/// A short text that differs when the bytes do.
fn digest(bytes: &[u8]) -> String {
    let add = |hash: u64, byte: &u8| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{:016x}", bytes.iter().fold(0xcbf2_9ce4_8422_2325, add))
}

/// Refuses when the document is not the one `expected_revision` names.
fn expect_revision(document: &Document, args: &Args) -> Result<(), ApiError> {
    if let Some(expected) = args.text("expected_revision")? {
        let now = revision(document)?;
        if now != expected {
            return Err(ApiError::Changed {
                expected: expected.to_owned(),
                now,
            });
        }
    }
    Ok(())
}

fn is_dry(args: &Args) -> Result<bool, ApiError> {
    Ok(args.flag("dry_run")?.unwrap_or(false))
}

/// The result of a tool with `applied` in front.
fn done(applied: bool, result: Json) -> Json {
    let mut out = json!({ "applied": applied });
    if let (Some(out), Json::Object(result)) = (out.as_object_mut(), result) {
        out.extend(result);
    }
    out
}

/// Makes the changes of `change` one undo step, or takes them back in a dry run, and says which.
fn step(
    document: &Document,
    args: &Args,
    title: &str,
    change: impl FnOnce() -> Result<Json, ApiError>,
) -> Result<Json, ApiError> {
    expect_revision(document, args)?;
    if is_dry(args)? {
        return Ok(done(false, tried(document, change)?));
    }
    let title = args.text("description")?.unwrap_or(title);
    Ok(done(true, document.commit(title, |_| change())?))
}

/// [`step`] for a change that sends all it changes through [`created`], [`delete`] and [`update`]. They
/// send nothing in a dry run, so that there is no step to take back.
fn edit_step(
    document: &Document,
    args: &Args,
    title: &str,
    change: impl FnOnce() -> Result<Json, ApiError>,
) -> Result<Json, ApiError> {
    if is_dry(args)? {
        expect_revision(document, args)?;
        return Ok(done(false, change()?));
    }
    step(document, args, title, change)
}

/// Makes changes to see what KiCad makes of them, and takes them back. When KiCad refuses that, they are
/// on the document, and the error says so.
fn tried<T>(
    document: &Document,
    change: impl FnOnce() -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let mut seen = None;
    let dropped = document.commit("Look", |_| {
        seen = Some(change()?);
        // An error is what makes `commit` take the changes back.
        Err::<(), _>(invalid(
            "changes made only to look at them could not be taken back",
        ))
    });
    match (seen, dropped) {
        (_, Err(open @ ApiError::StepOpen { .. })) | (None, Err(open)) => Err(open),
        (Some(seen), _) => Ok(seen),
        (None, Ok(())) => Err(invalid("KiCad made nothing to look at")),
    }
}

/// Adds items inside an [`edit_step`] and gives a row about each. In a dry run they have no id.
fn created(document: &Document, args: &Args, items: &[Message]) -> Result<Json, ApiError> {
    if !is_dry(args)? {
        return Ok(items::rows(&document.create(items)?));
    }
    let mut rows = items::rows(items);
    for row in rows.as_array_mut().into_iter().flatten() {
        if let Some(row) = row.as_object_mut() {
            row.remove("id");
        }
    }
    Ok(rows)
}

/// Deletes items inside an [`edit_step`].
fn delete(document: &Document, args: &Args, ids: &[&str]) -> Result<(), ApiError> {
    if is_dry(args)? {
        return Ok(());
    }
    document.delete(ids)
}

/// The items with these ids. One that is not there is an error.
fn existing(document: &Document, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let found = document.items_by_id(&ids)?;
    if found.len() < ids.len() {
        let known: Vec<_> = found.iter().map(super::item_id).collect();
        ids.retain(|i| !known.contains(i));
        return Err(ApiError::not_found("item", ids.join(", ")));
    }
    Ok(found)
}

/// Changes items inside a [`step`]. A dry run sends nothing: when a change of a footprint in a group
/// is dropped, KiCad 11.0.0-rc1 crashes at the next save.
fn update(document: &Document, args: &Args, items: Vec<Message>) -> Result<Vec<Message>, ApiError> {
    if is_dry(args)? {
        return Ok(items);
    }
    document.update(&items)
}

/// `Device:R` as its two parts.
fn library_id(id: &str) -> Result<(&str, &str), ApiError> {
    let parts = id
        .split_once(':')
        .filter(|(l, n)| !l.is_empty() && !n.is_empty());
    parts.ok_or_else(|| invalid(format!("{id} names no library: write it like Device:R")))
}

/// Has a KiCad without a window load its libraries; asking again is cheap. An editor loads them
/// itself and refuses. What is missing afterwards shows in the command that needs it.
fn load_libraries(client: &Client, kind: LibraryType) {
    // Told by the command that needs the library, see above.
    let _ = client.load_libraries(&[kind]);
}

/// The part of a list `offset` and `limit` ask for.
fn page(args: &Args, name: &str, rows: Vec<Json>, usual: usize) -> Result<Json, ApiError> {
    let total = rows.len();
    let count = |key: &str, usual: usize| {
        let given = args.number(key)?;
        Ok::<_, ApiError>(given.map_or(usual, |n| n.max(0.0) as usize))
    };
    let (offset, limit) = (count("offset", 0)?, count("limit", usual)?.max(1));
    let rows: Vec<_> = rows.into_iter().skip(offset).take(limit).collect();
    let next = offset + rows.len();
    let mut out = json!({ "total": total, name: rows });
    if next < total {
        out["next_offset"] = json!(next);
    }
    Ok(out)
}

/// Whether `text` fits a pattern with `*` and `?`, or holds it when it has neither; case does not
/// count.
fn fits(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());
    if !pattern.contains(['*', '?']) {
        return text.contains(&pattern);
    }
    let (p, t): (Vec<_>, Vec<_>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    // The last star, and where in the text its part ends so far.
    let mut star = None;
    while j < t.len() {
        if p.get(i) == Some(&'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == '?' || *c == t[j]) {
            i += 1;
            j += 1;
        } else if let Some((at, end)) = star {
            star = Some((at, end + 1));
            i = at + 1;
            j = end + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The farthest a place can be from the origin and the longest a length can be, in nanometres (KT-LIMIT-3).
const FARTHEST: i64 = 2_147_483_637;

/// Millimetres as nanometres, when `what` can be that long.
fn nanometres(what: &str, mm: f64) -> Result<i64, ApiError> {
    let length = nm(mm);
    if mm.is_finite() && length.unsigned_abs() <= FARTHEST.unsigned_abs() {
        return Ok(length);
    }
    Err(invalid(format!(
        "{what} is {mm}: lengths are millimetres, at most 2147"
    )))
}

/// A place that was worked out, when a document reaches that far.
fn on_document(what: &str, place: [i64; 2]) -> Result<[i64; 2], ApiError> {
    for value in place {
        nanometres(what, to_mm(value))?;
    }
    Ok(place)
}

/// A place or size in nanometres as KiCad's message.
fn vector_nm([x, y]: [i64; 2]) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", x)
        .with("y_nm", y)
}

/// The arguments of a call, or one object in them.
struct Args<'a>(&'a Map<String, Json>);

impl<'a> Args<'a> {
    fn get(&self, key: &str) -> Option<&'a Json> {
        self.0.get(key).filter(|v| !v.is_null())
    }

    fn typed<T>(
        &self,
        key: &str,
        what: &str,
        read: impl FnOnce(&'a Json) -> Option<T>,
    ) -> Result<Option<T>, ApiError> {
        self.get(key)
            .map(|v| read(v).ok_or_else(|| invalid(format!("{key} is not {what}"))))
            .transpose()
    }

    fn text(&self, key: &str) -> Result<Option<&'a str>, ApiError> {
        self.typed(key, "a text", Json::as_str)
    }

    fn needs_text(&self, key: &str) -> Result<&'a str, ApiError> {
        let text = self.text(key)?;
        text.ok_or_else(|| invalid(format!("{key} is missing")))
    }

    fn number(&self, key: &str) -> Result<Option<f64>, ApiError> {
        self.typed(key, "a number", Json::as_f64)
    }

    /// A length in millimetres as nanometres.
    fn length(&self, key: &str) -> Result<Option<i64>, ApiError> {
        let given = self.number(key)?;
        given.map(|mm| nanometres(key, mm)).transpose()
    }

    /// A length that is not below 0, such as a clearance.
    fn distance(&self, key: &str) -> Result<Option<i64>, ApiError> {
        match self.length(key)? {
            Some(length) if length < 0 => Err(invalid(format!("{key} cannot be below 0"))),
            length => Ok(length),
        }
    }

    /// A length above 0, such as a width.
    fn size(&self, key: &str) -> Result<Option<i64>, ApiError> {
        match self.length(key)? {
            Some(length) if length <= 0 => Err(invalid(format!("{key} is a length above 0"))),
            length => Ok(length),
        }
    }

    /// A point in nanometres.
    fn place(&self, key: &str) -> Result<Option<[i64; 2]>, ApiError> {
        let point = self.point(key)?;
        point.map(|p| nanometres_of(key, p)).transpose()
    }

    /// Points in nanometres.
    fn places(&self, key: &str) -> Result<Vec<[i64; 2]>, ApiError> {
        let points = self.points(key)?.into_iter();
        points.map(|p| nanometres_of(key, p)).collect()
    }

    fn flag(&self, key: &str) -> Result<Option<bool>, ApiError> {
        self.typed(key, "true or false", Json::as_bool)
    }

    /// A list of texts; one text alone is a list of one.
    fn texts(&self, key: &str) -> Result<Vec<&'a str>, ApiError> {
        let read = |v: &'a Json| match v {
            Json::String(s) => Some(vec![s.as_str()]),
            _ => v.as_array()?.iter().map(Json::as_str).collect(),
        };
        Ok(self
            .typed(key, "a list of texts", read)?
            .unwrap_or_default())
    }

    /// A list that limits what a tool takes; empty when it is not given. One that is given and empty
    /// fits nothing, so it must not pass for one that is left out, which means all.
    fn filter(&self, key: &str) -> Result<Vec<&'a str>, ApiError> {
        let list = self.texts(key)?;
        if list.is_empty() && self.get(key).is_some() {
            return Err(invalid(format!("{key} is empty, so it fits nothing")));
        }
        Ok(list)
    }

    fn objects(&self, key: &str) -> Result<Vec<Args<'a>>, ApiError> {
        let read = |v: &'a Json| {
            let list = v.as_array()?.iter();
            list.map(|o| o.as_object().map(Args)).collect()
        };
        Ok(self
            .typed(key, "a list of objects", read)?
            .unwrap_or_default())
    }

    fn object(&self, key: &str) -> Result<Option<Args<'a>>, ApiError> {
        self.typed(key, "an object", |v| v.as_object().map(Args))
    }

    /// `[x, y]` in millimetres.
    fn point(&self, key: &str) -> Result<Option<[f64; 2]>, ApiError> {
        self.typed(key, "a point [x, y]", point)
    }

    fn points(&self, key: &str) -> Result<Vec<[f64; 2]>, ApiError> {
        let read = |v: &Json| v.as_array()?.iter().map(point).collect();
        let points = self.typed(key, "a list of points [x, y]", read)?;
        Ok(points.unwrap_or_default())
    }

    /// Several lists of points, such as the holes of an area.
    fn point_lists(&self, key: &str) -> Result<Vec<Vec<[f64; 2]>>, ApiError> {
        let list = |v: &Json| v.as_array()?.iter().map(point).collect::<Option<Vec<_>>>();
        let read = |v: &Json| v.as_array()?.iter().map(list).collect();
        let lists = self.typed(key, "a list of lists of points [x, y]", read)?;
        Ok(lists.unwrap_or_default())
    }

    /// `[left, top, right, bottom]` in millimetres.
    fn region(&self, key: &str) -> Result<Option<[f64; 4]>, ApiError> {
        self.typed(key, "a region [left, top, right, bottom]", |v| {
            let n: Vec<_> = v
                .as_array()?
                .iter()
                .map(Json::as_f64)
                .collect::<Option<_>>()?;
            let [a, b, c, d] = n[..] else { return None };
            Some([a.min(c), b.min(d), a.max(c), b.max(d)])
        })
    }
}

fn nanometres_of(what: &str, [x, y]: [f64; 2]) -> Result<[i64; 2], ApiError> {
    Ok([nanometres(what, x)?, nanometres(what, y)?])
}

fn point(v: &Json) -> Option<[f64; 2]> {
    match v.as_array()?.as_slice() {
        [x, y] => Some([x.as_f64()?, y.as_f64()?]),
        _ => None,
    }
}

/// Millimetres without the noise of a conversion.
fn mm(nm: i64) -> Json {
    json!(to_mm(nm))
}

/// A point in millimetres.
fn at([x, y]: [i64; 2]) -> Json {
    json!([to_mm(x), to_mm(y)])
}

/// The sheet with this path of identifiers or of names, or this name.
fn sheet(schematic: &Schematic, name: &str) -> Result<Sheet, ApiError> {
    let sheets = schematic.sheets()?;
    let wanted = name.trim_end_matches('/');
    let root = name == "/";
    let mut found = sheets.iter().filter(|s| {
        s.path == name
            || s.names.trim_end_matches('/') == wanted && (root || !wanted.is_empty())
            || s.name == name
    });
    match (found.next(), found.next()) {
        (Some(sheet), None) => Ok(sheet.clone()),
        (Some(_), Some(_)) => Err(invalid(format!(
            "more than one sheet is named {name}: give its path"
        ))),
        (None, _) => {
            let known = sheets.iter().map(|s| s.names.clone());
            Err(ApiError::NotFound {
                what: "sheet",
                name: name.to_owned(),
                known: known.collect(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::Path;

    use super::*;

    /// KT-TOOLS-1.1
    #[test]
    fn every_tool_has_a_name_of_its_own_and_a_schema() {
        let all = tools();
        let names: std::collections::BTreeSet<_> = all.iter().map(|t| t.name).collect();
        assert_eq!(names.len(), all.len());
        for tool in all {
            let properties = tool.schema["properties"].as_object().unwrap();
            for name in tool.schema["required"].as_array().unwrap() {
                assert!(properties.contains_key(name.as_str().unwrap()), "{name}");
            }
            for (key, property) in properties {
                let typed = property.get("type").is_some() || property.get("enum").is_some();
                assert!(typed, "{}.{key}", tool.name);
            }
        }
    }

    /// KT-TOOLS-1.2
    #[test]
    fn arguments_are_checked_before_kicad_is_asked() {
        let kicad = Toolbox::new(Vec::new());
        let error = |name: &str, args: Json| kicad.call(name, &args).unwrap_err().to_string();
        assert!(error("nothing", json!({})).contains("no tool"));
        assert!(error("get_items", json!({})).contains("needs the argument ids"));
        assert!(error("get_session", json!({"x": 1})).contains("no argument x"));
        assert!(error("get_session", json!([])).contains("not an object"));
    }

    /// KT-TOOLS-1.1
    #[test]
    fn objects_in_lists_allow_no_other_members_either() {
        fn all_closed(schema: &Json) -> bool {
            match schema {
                Json::Object(map) => {
                    let named = map.get("properties").is_some_and(Json::is_object);
                    (!named || map.get("additionalProperties") == Some(&json!(false)))
                        && map.values().all(all_closed)
                }
                Json::Array(list) => list.iter().all(all_closed),
                _ => true,
            }
        }
        for tool in tools() {
            assert!(all_closed(&tool.schema), "{}", tool.name);
        }
    }

    /// KT-TOOLS-1.2: what is inside lists and objects, for the tools of every group.
    #[test]
    fn members_and_values_inside_lists_are_checked() {
        let kicad = Toolbox::new(Vec::new());
        for (name, args, says) in [
            (
                "edit_footprints",
                json!({"changes": [{"reference": "U1"}, {"reference": "U2", "side": "bottom"}]}),
                "changes[1].side cannot be \"bottom\"; it is one of front, back",
            ),
            (
                "edit_footprints",
                json!({"changes": [{"reference": "U1", "fields": {"Value": {"siz": 2}}}]}),
                "changes[0].fields.Value has no member siz",
            ),
            (
                "edit_footprints",
                json!({"changes": [{"reference": "U1", "add_models": [{"file": "a", "scal": 1}]}]}),
                "changes[0].add_models[0] has no member scal",
            ),
            (
                "add_tracks",
                json!({"net": "A", "tracks": [{"layer": "F.Cu", "points": [[0, "1"]]}]}),
                "tracks[0].points[0][1] is not a number",
            ),
            (
                "add_tracks",
                json!({"net": "A", "vias": [{"at": null}]}),
                "vias[0] needs the member at",
            ),
            (
                "add_tracks",
                json!({"net": null}),
                "add_tracks needs the argument net",
            ),
            (
                "add_tracks",
                json!({"net": "A", "tracks": [{"layer": "F.Cu", "width": 1e300, "points": []}]}),
                "tracks[0].width is 1e+300: out of range",
            ),
            (
                "edit_tracks",
                json!({"kinds": ["tracks"]}),
                "kinds[0] cannot be \"tracks\"",
            ),
            (
                "edit_tracks",
                json!({"kinds": "tracks"}),
                "kinds cannot be \"tracks\"",
            ),
            (
                "run_design_checks",
                json!({"severity": "errors"}),
                "severity cannot be \"errors\"",
            ),
            (
                "connect_pins",
                json!({"connections": [{"reference": "R1", "pin": "1", "net": "A", "kind": "Global"}]}),
                "connections[0].kind cannot be \"Global\"",
            ),
            (
                "edit_symbols",
                json!({"changes": [{"reference": "R1", "Value": "4k7"}]}),
                "changes[0] has no member Value",
            ),
            (
                "edit_symbols",
                json!({"changes": [{"reference": "R1", "angle": -90}]}),
                "changes[0].angle cannot be -90",
            ),
            (
                "place_symbols",
                json!({"symbols": [{"library_id": "a:b", "x": 0, "y": 0, "unit": 1.9}]}),
                "symbols[0].unit is not a whole number",
            ),
            (
                "add_sheets",
                json!({"sheets": [{"name": "a", "file": "b", "x": 0, "y": 0, "pins": [{"name": "p", "side": "Right"}]}]}),
                "sheets[0].pins[0].side cannot be \"Right\"",
            ),
            (
                "update_net_classes",
                json!({"classes": [{"name": "A", "clearence": 1}]}),
                "classes[0] has no member clearence",
            ),
            (
                "manage_library_items",
                json!({"action": "copy", "kind": "symbol", "items": [{"id": "a:b", "too": "c:d"}]}),
                "items[0] has no member too",
            ),
        ] {
            let error = kicad.call(name, &args).unwrap_err().to_string();
            assert!(error.contains(says), "{name} {args}: {error}");
        }
    }

    /// KT-TOOLS-1.2: what the check leaves to the tools.
    #[test]
    fn what_fits_the_schema_goes_through() {
        let kicad = Toolbox::new(Vec::new());
        for (name, args) in [
            (
                "edit_symbols",
                json!({"changes": [{"reference": "R1", "angle": 90.0, "fields": {"MPN": null}, "x": null}]}),
            ),
            (
                "edit_tracks",
                json!({"kinds": "track", "delete": true, "net": null}),
            ),
            (
                "edit_items",
                json!({"document": "pcb", "create": [{"@type": "board.types.Track", "width": {"valueNm": "1"}}]}),
            ),
        ] {
            let error = kicad.call(name, &args).unwrap_err();
            assert!(
                matches!(error, ApiError::NotRunning(_)),
                "{name} {args}: {error}"
            );
        }
    }

    #[test]
    fn patterns() {
        assert!(fits("r*", "R12") && fits("*NET?", "a net1") && fits("12", "R123"));
        assert!(!fits("r?", "R12") && !fits("r*", "CR1"));
        assert!(!fits(&"*a".repeat(30), &format!("{}b", "a".repeat(200))));
    }

    /// Documents by type, project name and folder, as one KiCad has them open.
    #[cfg(unix)]
    type Open = &'static [(&'static str, &'static str, &'static str)];

    #[cfg(unix)]
    fn with_open(
        open: Open,
    ) -> (
        Client,
        std::sync::mpsc::Receiver<Message>,
        super::super::fake::Socket,
    ) {
        use super::super::fake::{Answer, kicad, ok, version};
        let (client, seen, file) = kicad(move |c| match c.kind() {
            "GetVersion" => version(11),
            "GetOpenDocuments" => {
                let kind = c.enumeration("type");
                let open = open.iter().filter(|(k, ..)| *k == kind);
                let open = open.map(|(kind, name, folder)| {
                    let document = Message::new("common.types.DocumentSpecifier")
                        .with("type", *kind)
                        .with("project.name", *name)
                        .with("project.path", *folder);
                    if *kind == "DOCTYPE_PCB" {
                        document.with("board_filename", format!("{name}.kicad_pcb"))
                    } else {
                        document
                    }
                });
                let reply = Message::new("common.commands.GetOpenDocumentsResponse");
                Answer::Reply("AS_OK", reply.with_all("documents", open))
            }
            "GetItems" => Answer::Reply(
                "AS_OK",
                Message::new("common.commands.GetItemsResponse").with("status", "IRS_OK"),
            ),
            _ => ok(),
        });
        (client.unwrap(), seen, file)
    }

    #[cfg(unix)]
    const BOTH: Open = &[
        ("DOCTYPE_PCB", "a", "/work"),
        ("DOCTYPE_SCHEMATIC", "a", "/work"),
    ];

    /// A value that fits a schema.
    #[cfg(unix)]
    fn sample(schema: &Json) -> Json {
        if let Some(one) = schema["enum"].as_array() {
            return one[0].clone();
        }
        match schema["type"].as_str().unwrap_or("array") {
            "string" => json!("a"),
            "number" | "integer" => json!(1),
            "boolean" => json!(true),
            "array" => json!([sample(&schema["items"])]),
            _ => {
                let required = schema["required"].as_array().into_iter().flatten();
                let members = required.map(|key| {
                    let key = key.as_str().unwrap();
                    (key.to_owned(), sample(&schema["properties"][key]))
                });
                Json::Object(members.collect())
            }
        }
    }

    /// KT-TOOLS-1.11
    #[cfg(unix)]
    #[test]
    fn a_host_learns_which_document_a_call_changes() {
        let (client, _seen, _file) = with_open(BOTH);
        let kicad = Toolbox::new(vec![client]);
        let target = |name: &str, args: &Json| {
            let found = kicad.target(name, args);
            let found = found.unwrap_or_else(|e| panic!("{name} {args}: {e}"));
            found.map(|d| is_board(&d))
        };
        for tool in tools() {
            let mut args = sample(&tool.schema);
            if tool.schema["properties"].get("document").is_some() {
                args["document"] = json!("schematic");
            }
            let expected = match (tool.effect, tool.scope) {
                (Effect::Reads, _) | (_, Scope::Libraries | Scope::Session) => None,
                // Tested below.
                (_, Scope::Either) if tool.effect == Effect::Writes => continue,
                (_, Scope::Board) => Some(true),
                (_, Scope::Schematic | Scope::Either) => Some(false),
            };
            assert_eq!(target(tool.name, &args), expected, "{}", tool.name);
            if tool.schema["properties"].get("dry_run").is_some() {
                args["dry_run"] = json!(true);
                assert_eq!(target(tool.name, &args), None, "{}", tool.name);
            }
        }
        let set = |section: &str, more: Json| {
            let mut args = json!({"section": section, "values": {"a": 1}});
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            target("update_settings", &args)
        };
        assert_eq!(set("title_block", json!({})), Some(true));
        assert_eq!(set("page", json!({"document": "schematic"})), Some(false));
        // The board's, whatever the argument says.
        assert_eq!(set("rules", json!({"document": "schematic"})), Some(true));
        let of = json!({"document": "schematic"});
        assert_eq!(target("save_document", &of), Some(false));
        assert_eq!(target("update_net_classes", &json!({})), Some(true));
        let out = json!({"kind": "gerbers", "output": "out"});
        assert_eq!(target("export_file", &out), None);
        let send = |command: &str| {
            target(
                "send_command",
                &json!({"command": command, "document": "pcb"}),
            )
        };
        assert_eq!(send("GetTitleBlockInfo"), None);
        assert_eq!(send("SetTitleBlockInfo"), Some(true));
        assert_eq!(send("GetVersion"), None);
        // The call would be refused too.
        assert!(kicad.target("edit_items", &json!({"create": []})).is_err());
        assert!(kicad.target("edit_items", &json!({"x": 1})).is_err());
    }

    /// KT-TOOLS-1.12
    #[cfg(unix)]
    #[test]
    fn tools_can_be_limited_to_one_of_several_boards() {
        let (client, seen, _file) = with_open(&[
            ("DOCTYPE_PCB", "a", "/work/a"),
            ("DOCTYPE_PCB", "b", "/work/b"),
            ("DOCTYPE_SCHEMATIC", "a", "/work/a"),
        ]);
        let (other, other_seen, other_file) = with_open(&[("DOCTYPE_PCB", "c", "/work/c")]);
        let all = Toolbox::new(vec![client.clone(), other]);
        let error = all.board().unwrap_err().to_string();
        for name in ["a", "b", "c"] {
            let file = Path::new("/work").join(name);
            let file = file.join(format!("{name}.kicad_pcb"));
            assert!(error.contains(&file.display().to_string()), "{error}");
        }
        let args = json!({"document": "pcb"});
        assert!(all.call("list_items", &args).is_err());

        let boards = client.documents("DOCTYPE_PCB").unwrap();
        let mut one = all.on(vec![boards[1].clone()]);
        assert_eq!(one.board().unwrap().project_name(), "b");
        assert!(one.schematic().unwrap_err().is_not_open());
        while seen.try_recv().is_ok() {}
        while other_seen.try_recv().is_ok() {}
        one.call("list_items", &args).unwrap();
        let asked = seen.try_iter().find(|c| c.kind() == "GetItems").unwrap();
        assert_eq!(asked.text("header.document.project.name"), "b");
        assert!(other_seen.try_recv().is_err());

        // A look for new ones does not bring back the others.
        one.refresh_from(&[client.socket().into(), other_file.0.clone()])
            .unwrap();
        assert_eq!(one.clients().len(), 1);
        assert_eq!(one.board().unwrap().project_name(), "b");
    }
}
