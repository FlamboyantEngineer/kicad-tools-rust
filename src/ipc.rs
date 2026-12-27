//! Keeps a running KiCad in step with library files changed on disk.
//!
//! KiCad's API has no command that writes a symbol or footprint into a library, so the caller
//! writes the file and KiCad 11 is told to load it again. Earlier versions cannot be told: they
//! would go on showing the old library, and could write it back over the new one. The order is
//!
//! 1. [`prepare`] before writing: it refuses when KiCad runs but cannot follow the change, has
//!    unsaved edits of its own in that library, or does not say whether it has;
//! 2. write the files;
//! 3. [`Prepared::reload`].
//!
//! The API of KiCad 11.0 declares commands that change library tables but does not handle
//! them, so a new library is listed by changing the table file
//! ([`crate::library::put_table_row`]); an open KiCad shows it once the project is opened again.
//!
//! ```no_run
//! use kicad_tools::{ipc, library::LibraryKind};
//!
//! let path = std::path::Path::new("parts.kicad_sym");
//! let mut kicad = ipc::prepare(path, LibraryKind::Symbol)?;
//! // Write the library here.
//! kicad.reload()?;
//! # Ok::<(), ipc::IpcError>(())
//! ```

mod wire;

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::Duration;

use crate::library::LibraryKind;
use crate::live::proto::Message;
use crate::live::{ApiError, Client, LibraryScope, LibraryType, Options};

/// How long KiCad may take to answer one request.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Most connections that wait for a KiCad that hangs, where they cannot be closed (Windows). Each
/// holds a thread and a handle until KiCad answers or ends.
const MAX_ABANDONED: usize = 8;
/// The first version with library commands.
const LIBRARY_COMMANDS: u32 = 11;

/// Why a library cannot be changed while KiCad runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IpcError {
    /// A KiCad runs whose API does not answer.
    NoApi,
    /// This version has no library commands; holds its version number.
    TooOld(String),
    /// The library has unsaved edits in KiCad; holds the symbol or footprint being edited.
    Unsaved(String),
    /// KiCad does not say whether a symbol or footprint of the library, open in its editor, has
    /// unsaved edits; holds its name.
    Unknown(String),
    /// KiCad refused a request or the connection failed.
    Failed(ApiError),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoApi => f.write_str(
                "A KiCad is open whose API does not answer. Close every KiCad, or with KiCad 11 \
                 turn on the API server in Preferences > Plugins and try again",
            ),
            Self::TooOld(v) => write!(
                f,
                "KiCad {v} is open and cannot reload libraries. Close KiCad and try again; \
                 KiCad 11 can stay open"
            ),
            Self::Unsaved(name) => write!(
                f,
                "KiCad has unsaved changes to {name} in this library. Save or discard them there \
                 and try again"
            ),
            Self::Unknown(name) => write!(
                f,
                "KiCad has {name} of this library open and does not say whether it has unsaved \
                 changes. Close its editor and try again"
            ),
            Self::Failed(why) => {
                f.write_str("KiCad did not update the library: ")?;
                match why {
                    ApiError::Refused { message, .. } if !message.is_empty() => {
                        f.write_str(message)
                    }
                    why => why.fmt(f),
                }
            }
        }
    }
}

impl std::error::Error for IpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Failed(why) => Some(why),
            _ => None,
        }
    }
}

impl From<ApiError> for IpcError {
    fn from(e: ApiError) -> Self {
        Self::Failed(e)
    }
}

/// What [`prepare`] found: the KiCad instances to tell about the change, if any.
#[derive(Debug, Default)]
pub struct Prepared {
    instances: Vec<Listed>,
}

/// One KiCad instance and the rows of its tables that name the library.
#[derive(Debug)]
struct Listed {
    client: Client,
    kind: LibraryType,
    rows: Vec<Row>,
}

/// A row of a library table that names the library, or may do so.
#[derive(Debug)]
struct Row {
    nickname: String,
    /// The table.
    scope: LibraryScope,
    /// Whether the row names the library for certain.
    sure: bool,
}

impl Prepared {
    /// Whether a KiCad instance is running.
    pub fn kicad_is_open(&self) -> bool {
        !self.instances.is_empty()
    }

    /// Whether KiCad runs and every running instance lists the library, so that
    /// [`Prepared::reload`] shows the change. When not, KiCad has to open the project again to
    /// show it.
    pub fn kicad_lists_it(&self) -> bool {
        self.kicad_is_open() && self.instances.iter().all(|l| l.rows.iter().any(|r| r.sure))
    }

    /// Tells KiCad to load the library again, where it lists it. KiCad answers at once and
    /// loads in the background, so the change shows a moment later.
    ///
    /// # Errors
    /// When KiCad refuses. The files are already written then.
    pub fn reload(&mut self) -> Result<(), IpcError> {
        for l in &self.instances {
            for row in &l.rows {
                (l.client).reload_libraries(l.kind, row.scope, &[&row.nickname])?;
            }
        }
        Ok(())
    }
}

/// Checks that the library at `path` (a `.kicad_sym` file or `.pretty` directory, which need
/// not exist yet) can be changed now.
///
/// # Errors
/// When a KiCad runs and could not follow the change, has unsaved edits in the library, or
/// does not answer a question about them.
pub fn prepare(path: &Path, kind: LibraryKind) -> Result<Prepared, IpcError> {
    prepare_with(&connect(&sockets(), running())?, path, kind)
}

/// Connects to every KiCad behind `sockets`, of which `running` instances run.
fn connect(sockets: &[PathBuf], running: usize) -> Result<Vec<Client>, IpcError> {
    let options = Options {
        timeout: TIMEOUT,
        long_timeout: TIMEOUT,
        // An older one is told apart below.
        oldest: 0,
        ..Options::default()
    };
    let parent = Parent::current();
    let mut clients = Vec::new();
    for socket in sockets {
        let found = Client::open_if_there(socket, options.clone(), &parent);
        // A socket without a KiCad was left behind by one that is gone, or is another user's.
        clients.extend(found.map_err(|_| IpcError::NoApi)?);
    }
    // One that runs without the API could hold unsaved edits and write them later.
    if running > clients.len() {
        return Err(IpcError::NoApi);
    }
    Ok(clients)
}

/// [`prepare`] for the instances of KiCad that the caller is connected to. Whether others run, which could hold
/// unsaved edits of the library, is for the caller to know.
///
/// # Errors
/// As [`prepare`].
pub fn prepare_with(
    clients: &[Client],
    path: &Path,
    kind: LibraryKind,
) -> Result<Prepared, IpcError> {
    // KiCad's tables hold full paths.
    let path = &std::path::absolute(path).map_err(|e| ApiError::io(path, &e))?;
    let (kind, document) = match kind {
        LibraryKind::Symbol => (LibraryType::Symbol, "DOCTYPE_SYMBOL"),
        LibraryKind::Footprint => (LibraryType::Footprint, "DOCTYPE_FOOTPRINT"),
    };
    let mut out = Prepared::default();
    for client in clients {
        let version = client.version()?;
        if version.major < LIBRARY_COMMANDS {
            let (major, minor, patch) = (version.major, version.minor, version.patch);
            return Err(IpcError::TooOld(format!("{major}.{minor}.{patch}")));
        }
        let mut rows = Vec::new();
        for scope in [LibraryScope::Global, LibraryScope::Project] {
            for (nickname, uri) in table(client, kind, scope)? {
                if let Some(sure) = names(&uri, path) {
                    rows.push(Row {
                        nickname,
                        scope,
                        sure,
                    });
                }
            }
        }
        check_saved(client, document, &rows)?;
        out.instances.push(Listed {
            client: client.clone(),
            kind,
            rows,
        });
    }
    Ok(out)
}

/// The answer to a command, or `None` when no editor in this instance handles it.
fn handled<T>(answer: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match answer {
        Err(e) if e.is_unsupported() => Ok(None),
        answer => answer.map(Some),
    }
}

/// Nickname and location of the libraries in a table. Empty when no editor that uses such
/// libraries is open: then nothing in KiCad shows them.
fn table(
    client: &Client,
    kind: LibraryType,
    scope: LibraryScope,
) -> Result<Vec<(String, String)>, ApiError> {
    let text = |m: &Message, field: &str| m.text(field).to_owned();
    let listed = handled(client.libraries(&[kind], scope))?.unwrap_or_default();
    let listed = listed.iter();
    let listed = listed.map(|l| (text(l, "entry.nickname"), text(l, "entry.uri")));
    let mut rows: Vec<_> = listed.collect();
    if rows.iter().any(|(_, uri)| uri.contains("${")) {
        // The table command gives the locations with their variables expanded; without it
        // they stay as they are.
        let table = handled(client.library_table(kind, scope, true))?;
        for known in table.unwrap_or_default() {
            if let Some(row) = rows
                .iter_mut()
                .find(|(name, _)| name == known.text("nickname"))
                && !known.text("uri").is_empty()
            {
                row.1 = text(&known, "uri");
            }
        }
    }
    Ok(rows)
}

/// Fails when an item of one of these libraries is open in its editor and KiCad does not
/// say that it is saved.
fn check_saved(client: &Client, kind: &str, rows: &[Row]) -> Result<(), IpcError> {
    if rows.is_empty() {
        return Ok(());
    }
    let ask = |name: &str| Message::new(&format!("common.commands.{name}"));
    let open = ask("GetOpenDocuments").with("type", kind);
    // Not handled when no editor of such items is open.
    let Some(open) = handled(client.call_for(&open, &["documents.lib_id.entry_name"]))? else {
        return Ok(());
    };
    for document in open.messages("documents") {
        let library = document.text("lib_id.library_nickname");
        if !rows.iter().any(|r| r.nickname == library) {
            continue;
        }
        let state = ask("GetDocumentModifiedState").with("document", document.clone());
        let state = handled(client.call_for(&state, &["state"]))?;
        let name = document.text("lib_id.entry_name").to_owned();
        match state.map(|s| s.enumeration("state")).as_deref() {
            Some("DMS_UNMODIFIED") => {}
            Some("DMS_MODIFIED") => return Err(IpcError::Unsaved(name)),
            _ => return Err(IpcError::Unknown(name)),
        }
    }
    Ok(())
}

/// Whether a library table's location `uri` is `path`: `Some(true)` when it is, `Some(false)`
/// when it may be. A location can hold a variable such as `${KIPRJMOD}` whose value only KiCad
/// knows; then the rest has to match, and a rest that does not rule the library out is a maybe.
/// A wrong match checks and loads one library too many.
fn names(uri: &str, path: &Path) -> Option<bool> {
    let Some((_, rest)) = uri.rsplit_once('}') else {
        return same(Path::new(uri), path).then_some(true);
    };
    let rest = rest.replace('\\', "/");
    // What follows the last `..` is below a folder that is not known either.
    let rest = rest.rsplit_once("../").map_or(rest.as_str(), |(_, r)| r);
    let rest = Path::new(rest.trim_start_matches('/'));
    let Some(file) = rest.file_name() else {
        return Some(false);
    };
    if path.ends_with(rest) {
        return Some(true);
    }
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(file))
        .then_some(false)
}

/// Whether two paths name the same file, which may not exist yet.
fn same(a: &Path, b: &Path) -> bool {
    let full = |p: &Path| {
        p.canonicalize().ok().or_else(|| {
            let dir = p.parent()?.canonicalize().ok()?;
            Some(dir.join(p.file_name()?))
        })
    };
    a == b || full(a).is_some_and(|a| Some(a) == full(b))
}

/// What a [`Session`] talks over.
pub(crate) trait Stream: Read + Write + Send + 'static {
    /// A function that ends a read another thread waits in, by closing the connection. `None`
    /// where that cannot be done.
    fn closer(&self) -> Option<Closer>;
}

/// See [`Stream::closer`].
pub(crate) type Closer = Box<dyn FnOnce() + Send>;

#[cfg(unix)]
impl Stream for std::os::unix::net::UnixStream {
    fn closer(&self) -> Option<Closer> {
        let stream = self.try_clone().ok()?;
        Some(Box::new(move || {
            // It fails when the other side closed first, which is what is wanted.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }))
    }
}

/// A named pipe: the standard library cannot end a read of it.
#[cfg(not(unix))]
impl Stream for std::fs::File {
    fn closer(&self) -> Option<Closer> {
        None
    }
}

/// The connections given up that still wait for an answer. Each is alive as long as its thread.
#[derive(Default)]
struct Abandoned(Mutex<Vec<Weak<()>>>);

impl Abandoned {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    fn add(&self, thread: Weak<()>) {
        let mut threads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        threads.push(thread);
    }

    fn is_full(&self) -> bool {
        let mut threads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        threads.retain(|t| t.strong_count() > 0);
        threads.len() >= MAX_ABANDONED
    }
}

/// A connection to one KiCad instance.
pub(crate) struct Session {
    requests: mpsc::Sender<(u32, Vec<u8>)>,
    replies: mpsc::Receiver<io::Result<Vec<u8>>>,
    next: u32,
    pub(crate) timeout: Duration,
    /// Set once an answer failed to arrive. A late one would be taken for the next answer.
    dead: bool,
    /// Closes the connection. Taken when it was given up.
    closer: Option<Closer>,
    /// Alive as long as the connection's thread.
    thread: Weak<()>,
    abandoned: &'static Abandoned,
}

/// The thread waits for KiCad, perhaps for ever: it must not outlive the session.
impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl Session {
    /// Runs the stream on its own thread: named pipes on Windows have no read timeout.
    ///
    /// # Errors
    /// [`io::ErrorKind::WouldBlock`] when too many connections given up still wait for KiCad.
    pub(crate) fn start(stream: impl Stream, timeout: Duration) -> io::Result<Self> {
        static ABANDONED: Abandoned = Abandoned::new();
        Self::start_beside(stream, timeout, &ABANDONED)
    }

    fn start_beside(
        mut stream: impl Stream,
        timeout: Duration,
        abandoned: &'static Abandoned,
    ) -> io::Result<Self> {
        if abandoned.is_full() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "KiCad still works on earlier commands",
            ));
        }
        let closer = stream.closer();
        let alive = Arc::new(());
        let thread = Arc::downgrade(&alive);
        let (requests, todo) = mpsc::channel::<(u32, Vec<u8>)>();
        let (done, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("kicad-api".into())
            .spawn(move || {
                Self::talk(&mut stream, &todo, &done);
                drop(alive);
            })?;
        let mut session = Self {
            requests,
            replies,
            next: 1,
            timeout,
            dead: false,
            closer,
            thread,
            abandoned,
        };
        session.wait()?;
        Ok(session)
    }

    /// What the thread does: greets KiCad, then sends each request and waits for its answer.
    fn talk(
        stream: &mut impl Stream,
        todo: &mpsc::Receiver<(u32, Vec<u8>)>,
        done: &mpsc::Sender<io::Result<Vec<u8>>>,
    ) {
        let hello = wire::greet(stream).map(|()| Vec::new());
        let failed = hello.is_err();
        if done.send(hello).is_err() || failed {
            return;
        }
        while let Ok((id, request)) = todo.recv() {
            let reply = wire::exchange(stream, id, &request);
            let failed = reply.is_err();
            if done.send(reply).is_err() || failed {
                return;
            }
        }
    }

    /// Gives the connection up. KiCad's answer, if it comes, is not read.
    fn close(&mut self) {
        match self.closer.take() {
            Some(close) => close(),
            // An idle thread ends by itself when the session goes.
            None if self.dead => self.abandoned.add(std::mem::take(&mut self.thread)),
            None => {}
        }
    }

    fn wait(&mut self) -> io::Result<Vec<u8>> {
        let reply = self.replies.recv_timeout(self.timeout).unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "KiCad does not answer",
            ))
        });
        if reply.is_err() {
            self.dead = true;
            self.close();
        }
        reply
    }

    /// Whether an answer failed to arrive, so that the connection cannot be used again.
    pub(crate) fn is_dead(&self) -> bool {
        self.dead
    }

    /// Sends an encoded request and returns the encoded answer. `is_unsent` tells of an error whether KiCad can have
    /// got the request.
    pub(crate) fn exchange(&mut self, request: Vec<u8>) -> io::Result<Vec<u8>> {
        self.next = self.next.wrapping_add(1);
        self.requests
            .send((self.next, request))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the connection closed"))?;
        self.wait()
    }
}

/// Whether KiCad cannot have carried out the request that [`Session::exchange`] failed with.
pub(crate) fn is_unsent(e: &io::Error) -> bool {
    wire::is_unsent(e)
}

/// The KiCad that started this program as a plugin, by the variables it sets for one. A program that such a
/// plugin starts has them too.
#[derive(Debug, Clone, Default)]
pub(crate) struct Parent {
    socket: Option<PathBuf>,
    token: String,
}

impl Parent {
    /// The one in this program's environment.
    pub(crate) fn current() -> Self {
        Self::of(
            std::env::var_os("KICAD_API_SOCKET"),
            std::env::var("KICAD_API_TOKEN").ok(),
        )
    }

    /// `socket` and `token` are the values of the variables. An empty one counts as not set.
    pub(crate) fn of(socket: Option<OsString>, token: Option<String>) -> Self {
        let socket = socket.filter(|v| !v.is_empty()).map(PathBuf::from);
        Self {
            socket: socket.map(
                |path| match path.to_str().and_then(|p| p.strip_prefix("ipc://")) {
                    Some(plain) => plain.into(),
                    None => path,
                },
            ),
            token: token.unwrap_or_default(),
        }
    }

    /// The token for the KiCad at `socket`. That of the variable is of the KiCad which set it, and every other
    /// one refuses it. Empty when none is known.
    pub(crate) fn token_for(&self, socket: &Path) -> &str {
        let own = self
            .socket
            .as_deref()
            .is_some_and(|s| same_socket(s, socket));
        if own { &self.token } else { "" }
    }

    /// Its socket, then those of `listed` that are others.
    fn first(self, listed: Vec<PathBuf>) -> Vec<PathBuf> {
        let Some(own) = self.socket else {
            return listed;
        };
        let others = listed.into_iter().filter(|s| !same_socket(s, &own));
        let others: Vec<_> = others.collect();
        std::iter::once(own).chain(others).collect()
    }
}

/// Whether two names are of one socket.
fn same_socket(a: &Path, b: &Path) -> bool {
    // A pipe has the name of a path and no file.
    let pipe = |path: &Path| {
        let name = path.to_string_lossy().replace('/', r"\").to_lowercase();
        name.strip_prefix(PIPE_PREFIX)
            .map_or(name.clone(), str::to_owned)
    };
    same(a, b) || cfg!(windows) && pipe(a) == pipe(b)
}

/// The API sockets of the KiCad instances of this user, running or not. The one that started this program as a
/// plugin comes first.
pub(crate) fn sockets() -> Vec<PathBuf> {
    let temp = std::env::temp_dir();
    let listed = if cfg!(windows) {
        windows_pipes(&temp.join("kicad"))
    } else {
        listening(&folders(&temp, std::env::var_os("HOME").as_deref()))
    };
    Parent::current().first(listed)
}

/// The folders KiCad puts its sockets in, for a program with this temporary and home folder.
fn folders(temp: &Path, home: Option<&OsStr>) -> Vec<PathBuf> {
    // Where a KiCad is that was started without a `TMPDIR` of its own, whatever this program has.
    let usual = PathBuf::from("/tmp/kicad");
    if cfg!(target_os = "macos") {
        return vec![usual];
    }
    let mut out = vec![temp.join("kicad")];
    if cfg!(target_os = "linux") {
        out.push(usual);
        // The Flatpak build has its own temporary directory.
        out.extend(home.map(|h| Path::new(h).join(".var/app/org.kicad.KiCad/cache/tmp/kicad")));
    }
    out
}

/// The API sockets in `folders`, each once although two of the folders may be the same.
fn listening(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in folders {
        if !dir.canonicalize().is_ok_and(|full| seen.insert(full)) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        out.extend(
            entries
                .flatten()
                .filter(|e| is_api_socket(&e.file_name().to_string_lossy()))
                .map(|e| e.path()),
        );
    }
    out
}

/// `api.sock` for the first instance, `api-<process>.sock` for others.
fn is_api_socket(name: &str) -> bool {
    name.starts_with("api") && Path::new(name).extension().is_some_and(|e| e == "sock")
}

const PIPE_PREFIX: &str = r"\\.\pipe\";

/// Named pipes carry the socket's path in their name.
fn windows_pipes(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(PIPE_PREFIX) else {
        return Vec::new();
    };
    entries
        .flatten()
        // `DirEntry::path` would lose the folder of the pipes: a name with a drive replaces it.
        .map(|e| PathBuf::from(e.file_name()))
        .filter(|p| editor_pipe(&dir.to_string_lossy(), &p.to_string_lossy()))
        .collect()
}

/// Only direct children of the editor directory count. What is in a folder below it
/// is no editor's.
fn editor_pipe(dir: &str, name: &str) -> bool {
    let plain = |path: &str| path.replace('/', r"\").trim_end_matches('\\').to_owned();
    let Some((parent, file)) = name.rsplit_once(['\\', '/']) else {
        return false;
    };
    let (parent, dir) = (plain(parent), plain(dir));
    is_api_socket(&file.to_ascii_lowercase())
        && (parent.to_lowercase() == dir.to_lowercase()
            // TEMP and the editor can differ by a short (8.3) directory name.
            || ((dir.contains('~') || parent.contains('~'))
                && Path::new(&parent).components().next() == Path::new(&dir).components().next()
                && same(Path::new(&parent), Path::new(&dir))))
}

/// NNG names the pipe after the full socket path. `Path::join` would discard
/// the pipe prefix when the socket starts with a drive letter.
#[cfg(any(windows, test))]
fn pipe_path(socket: &Path) -> PathBuf {
    let is_pipe = socket
        .to_string_lossy()
        .get(..PIPE_PREFIX.len())
        .is_some_and(|start| start.replace('/', r"\").eq_ignore_ascii_case(PIPE_PREFIX));
    if is_pipe {
        return socket.to_owned();
    }
    let mut name = OsString::from(PIPE_PREFIX);
    name.push(socket);
    PathBuf::from(name)
}

#[cfg(unix)]
pub(crate) fn open(socket: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    std::os::unix::net::UnixStream::connect(socket)
}

#[cfg(not(unix))]
pub(crate) fn open(socket: &Path) -> io::Result<std::fs::File> {
    #[cfg(windows)]
    let socket = pipe_path(socket);
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(socket)
}

/// Programs of KiCad that open libraries.
const PROGRAMS: [&str; 3] = ["kicad", "eeschema", "pcbnew"];

/// How many KiCad programs of this user run, with or without their API.
fn running() -> usize {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = |path: &Path| std::fs::metadata(path).ok().map(|m| m.uid());
        let me = owner(Path::new("/proc/self"));
        std::fs::read_dir("/proc").map_or(0, |entries| {
            entries
                .flatten()
                .filter(|e| {
                    std::fs::read_to_string(e.path().join("comm"))
                        .is_ok_and(|name| PROGRAMS.contains(&name.trim()))
                        && owner(&e.path()) == me
                })
                .count()
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        process_list().map_or(0, |list| {
            let lines = if cfg!(windows) {
                of_session(&list, std::process::id())
            } else {
                list.lines().collect()
            };
            lines
                .iter()
                .filter(|line| {
                    let name = line.trim_start_matches('"').split('"').next();
                    let name = name.unwrap_or_default().trim().to_lowercase();
                    let name = name.rsplit('/').next().unwrap_or_default();
                    PROGRAMS.contains(&name.trim_end_matches(".exe"))
                })
                .count()
        })
    }
}

/// The lines of `tasklist` for the session that the program `me` runs in. It lists those of every user who is signed
/// in, and a KiCad of another one neither answers nor has this user's libraries open. All lines when `me` is not there.
#[cfg(not(target_os = "linux"))]
fn of_session(list: &str, me: u32) -> Vec<&str> {
    // "kicad.exe","4711","Console","1","847,684 K"
    fn field(line: &str, n: usize) -> Option<&str> {
        line.trim().trim_matches('"').split("\",\"").nth(n)
    }
    let me = me.to_string();
    let own = list.lines().find(|l| field(l, 1) == Some(me.as_str()));
    let Some(session) = own.and_then(|l| field(l, 3)) else {
        return list.lines().collect();
    };
    let same = |l: &&str| field(l, 3) == Some(session);
    list.lines().filter(same).collect()
}

/// The names of running programs, one per line.
#[cfg(not(target_os = "linux"))]
fn process_list() -> Option<String> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        /// Keeps a console window from flashing up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = std::process::Command::new("tasklist");
        c.args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut c = std::process::Command::new("ps");
        // Every process of this user.
        c.args(["-xo", "comm="]);
        c
    };
    let out = command.output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod pipe_tests {
    use super::*;

    /// KT-IPC-2.3
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_kicad_of_another_session_does_not_count() {
        let list = "\"kicad.exe\",\"10\",\"Console\",\"1\",\"847,684 K\"\r\n\
            \"me.exe\",\"11\",\"Console\",\"1\",\"9,000 K\"\r\n\
            \"kicad.exe\",\"12\",\"RDP-Tcp#3\",\"2\",\"800,000 K\"\r\n";
        let programs = |me| -> Vec<_> {
            let lines = of_session(list, me).into_iter();
            lines.map(|l| l.split('"').nth(3).unwrap()).collect()
        };
        assert_eq!(programs(11), ["10", "11"]);
        assert_eq!(programs(12), ["12"]);
        assert_eq!(programs(99), ["10", "11", "12"]);
        // This program is in the list that Windows gives.
        #[cfg(windows)]
        {
            let me = format!("\"{}\"", std::process::id());
            let list = process_list().unwrap();
            assert!(
                of_session(&list, std::process::id())
                    .iter()
                    .any(|l| l.contains(&me))
            );
        }
    }

    #[test]
    fn opens_the_named_pipe_for_a_socket() {
        let socket = Path::new(r"C:\Temp folder\kicad\kicad-tools\api-123-1.sock");
        let pipe = Path::new(r"\\.\pipe\C:\Temp folder\kicad\kicad-tools\api-123-1.sock");
        assert_eq!(pipe_path(socket), pipe);
        assert_eq!(pipe_path(pipe), pipe);
        let other_case = Path::new(r"\\.\PIPE\x");
        assert_eq!(pipe_path(other_case), other_case);
    }

    #[test]
    fn discovers_only_editors_in_the_kicad_folder() {
        let dir = r"c:\tém p\kicad";
        assert!(editor_pipe(dir, r"C:\Tém p\KiCad\api.sock"));
        assert!(editor_pipe(dir, r"C:\Tém p\KiCad\api-123.sock"));
        assert!(!editor_pipe(
            dir,
            r"C:\Tém p\KiCad\kicad-tools\api-123-1.sock"
        ));
        assert!(!editor_pipe(dir, r"C:\Tém p\KiCad2\api.sock"));
        assert!(!editor_pipe(dir, r"C:\Tém p\KiCad\api.lock"));
        assert!(!editor_pipe(dir, r"D:\C:\Tém p\KiCad\api.sock"));
        assert!(!editor_pipe(dir, "api.sock"));
        // Either slash, and a folder that ends with one.
        assert!(editor_pipe(dir, "C:/Tém p/KiCad/api.sock"));
        assert!(editor_pipe(r"c:\tém p\kicad\", r"C:\Tém p\KiCad\api.sock"));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::live::fake::{Answer, Socket, kicad, version};

    fn m(name: &str) -> Message {
        Message::new(&format!("common.{name}"))
    }

    fn give(message: Message) -> Answer {
        Answer::Reply("AS_OK", message)
    }

    fn unhandled() -> Answer {
        Answer::Reply("AS_UNHANDLED", Message::new("google.protobuf.Empty"))
    }

    fn is_project(command: &Message) -> bool {
        command.enumeration("scope") == "LTS_PROJECT"
    }

    /// KiCad 11 with `/p/Parts.kicad_sym` in its project table and one of its symbols open, whose state is
    /// `state`.
    fn eleven(state: &str) -> impl Fn(&Message) -> Answer + Send + Sync + 'static {
        let state = state.to_owned();
        move |command| match command.kind() {
            "GetVersion" => version(11),
            "GetLibraryStatuses" => {
                assert_eq!(command.enums("types"), ["LT_SYMBOL"]);
                let entry = m("types.LibraryStatusEntry")
                    .with("entry.nickname", "Parts")
                    .with("entry.uri", "${KIPRJMOD}/Parts.kicad_sym");
                let entries = is_project(command).then_some(entry);
                give(m("commands.LibraryStatusResponse").with_all("libraries", entries))
            }
            "GetOpenDocuments" => {
                assert_eq!(command.enumeration("type"), "DOCTYPE_SYMBOL");
                let document = m("types.DocumentSpecifier")
                    .with("type", "DOCTYPE_SYMBOL")
                    .with("lib_id.library_nickname", "Parts")
                    .with("lib_id.entry_name", "OPAMP");
                give(m("commands.GetOpenDocumentsResponse").with_all("documents", [document]))
            }
            "GetDocumentModifiedState" if state.is_empty() => unhandled(),
            "GetDocumentModifiedState" => {
                give(m("commands.GetDocumentModifiedStateResponse").with("state", state.as_str()))
            }
            "ReloadLibrary" => {
                assert_eq!(command.enumeration("type"), "LT_SYMBOL");
                assert!(is_project(command));
                assert_eq!(command.texts("nickname"), ["Parts"]);
                give(m("types.LibraryCommandStatus").with("code", "LCS_OK"))
            }
            _ => unhandled(),
        }
    }

    const SAVED: &str = "DMS_UNMODIFIED";

    /// [`eleven`] that expands the variables of its project table: it has `rows`.
    fn listing(
        rows: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&Message) -> Answer + Send + Sync + 'static {
        let raw = eleven(SAVED);
        move |command| match command.kind() {
            "GetLibraryStatuses" if is_project(command) => {
                let entries = rows.iter().map(|(name, _)| {
                    m("types.LibraryStatusEntry")
                        .with("entry.nickname", *name)
                        .with("entry.uri", "${KIPRJMOD}/Parts.kicad_sym")
                });
                give(m("commands.LibraryStatusResponse").with_all("libraries", entries))
            }
            "GetLibraryTable" => {
                assert!(command.flag("substituted"));
                let entries = rows.iter().map(|(name, uri)| {
                    m("types.LibraryTableEntry")
                        .with("nickname", *name)
                        .with("uri", *uri)
                });
                give(m("commands.LibraryTableResponse").with_all("rows", entries))
            }
            _ => raw(command),
        }
    }

    /// Prepares a change of the symbol library at `path` with one KiCad, and gives the names of the commands sent
    /// to it. The socket goes with the last value.
    fn prepared(
        path: &str,
        answer: impl Fn(&Message) -> Answer + Send + Sync + 'static,
    ) -> (Result<Prepared, IpcError>, impl Fn() -> Vec<String>, Socket) {
        let (client, seen, socket) = kicad(answer);
        let done = prepare_with(&[client.unwrap()], Path::new(path), LibraryKind::Symbol);
        let sent = move || seen.try_iter().map(|c| c.kind().to_owned()).collect();
        (done, sent, socket)
    }

    const PARTS: &str = "/p/Parts.kicad_sym";

    #[test]
    fn reloads_a_listed_library() {
        let (p, sent, _socket) = prepared(PARTS, eleven(SAVED));
        let mut p = p.unwrap();
        assert!(p.kicad_is_open() && p.kicad_lists_it());
        p.reload().unwrap();
        assert_eq!(sent().last().map(String::as_str), Some("ReloadLibrary"));
    }

    #[test]
    fn leaves_libraries_kicad_does_not_list() {
        let (p, sent, _socket) = prepared("/p/New.kicad_sym", eleven(SAVED));
        let mut p = p.unwrap();
        assert!(!p.kicad_lists_it());
        p.reload().unwrap();
        assert!(!sent().contains(&"ReloadLibrary".to_owned()));
    }

    /// KT-IPC-5.3
    #[test]
    fn a_busy_kicad_is_asked_again() {
        let busy = std::sync::atomic::AtomicBool::new(true);
        let ready = eleven(SAVED);
        let (p, _, _socket) = prepared(PARTS, move |command| {
            let once = command.kind() == "GetOpenDocuments"
                && busy.swap(false, std::sync::atomic::Ordering::Relaxed);
            if once {
                return Answer::Reply("AS_BUSY", Message::new("google.protobuf.Empty"));
            }
            ready(command)
        });
        assert!(p.unwrap().kicad_lists_it());
    }

    /// KT-IPC-5.2
    #[test]
    fn a_refusal_is_told_with_its_reason() {
        let (p, _, _socket) = prepared(PARTS, |command| match command.kind() {
            "GetVersion" => version(11),
            _ => Answer::Reply("AS_BAD_REQUEST", Message::new("google.protobuf.Empty")),
        });
        let e = p.unwrap_err();
        assert_eq!(e.to_string(), "KiCad did not update the library: why");
        assert!(std::error::Error::source(&e).is_some());
    }

    #[test]
    fn locations_match_with_and_without_variables() {
        let path = Path::new("/p/lib/Parts.kicad_sym");
        for (uri, expected) in [
            ("${KIPRJMOD}/lib/Parts.kicad_sym", Some(true)),
            ("${KIPRJMOD}/../lib/Parts.kicad_sym", Some(true)),
            ("/p/lib/Parts.kicad_sym", Some(true)),
            ("/q/lib/Parts.kicad_sym", None),
            ("${KIPRJMOD}/lib/OtherParts.kicad_sym", None),
            // Only KiCad knows where these are.
            ("${KIPRJMOD}/libs/Parts.kicad_sym", Some(false)),
            ("${KIPRJMOD}/lib/parts.kicad_sym", Some(false)),
            ("${MY_PARTS}", Some(false)),
        ] {
            assert_eq!(names(uri, path), expected, "{uri}");
        }
    }

    #[test]
    fn asks_kicad_for_the_value_of_variables() {
        let (p, _, _socket) = prepared(PARTS, listing(&[("Parts", "/elsewhere/Parts.kicad_sym")]));
        let p = p.unwrap();
        assert!(!p.kicad_lists_it() && p.instances[0].rows.is_empty());
        let listed = &[("Other", "/p/x.kicad_sym"), ("Parts", "/p/Parts.kicad_sym")];
        let (p, _, _socket) = prepared(PARTS, listing(listed));
        let p = p.unwrap();
        assert!(p.kicad_lists_it() && p.instances[0].rows.len() == 1);
    }

    #[test]
    fn a_relative_path_is_found() {
        let (p, _, _socket) = prepared("Parts.kicad_sym", eleven(SAVED));
        assert!(p.unwrap().kicad_lists_it());
        assert!(!Prepared::default().kicad_lists_it());
    }

    #[test]
    fn refuses_when_the_state_is_not_known() {
        for state in ["", "DMS_UNKNOWN"] {
            let (p, _, _socket) = prepared(PARTS, eleven(state));
            assert_eq!(p.unwrap_err(), IpcError::Unknown("OPAMP".into()), "{state}");
        }
    }

    #[test]
    fn a_late_answer_is_not_the_next_one() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let mut hello = [0; 8];
            theirs.read_exact(&mut hello).unwrap();
            theirs.write_all(b"\0SP\0\0\x31\0\0").unwrap();
            let mut request = [0; 14];
            theirs.read_exact(&mut request).unwrap();
            // anti-slop: allow(sleep-in-test) -- KiCad answers after the limit
            std::thread::sleep(Duration::from_millis(200));
            // The connection may be closed by now.
            let _ = theirs.write_all(&request);
        });
        let mut session = Session::start(ours, TIMEOUT).unwrap();
        session.timeout = Duration::from_millis(20);
        assert!(session.exchange(vec![1]).is_err());
        // anti-slop: allow(sleep-in-test) -- the late answer has come by then
        std::thread::sleep(Duration::from_millis(400));
        assert!(session.is_dead() && session.exchange(vec![1]).is_err());
    }

    /// A stream that cannot be closed from another thread, as a named pipe on Windows.
    struct Pipe(UnixStream);

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Write for Pipe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl Stream for Pipe {
        fn closer(&self) -> Option<Closer> {
            None
        }
    }

    #[test]
    fn a_connection_given_up_is_closed() {
        for give_up in [true, false] {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            let (answered, answer) = mpsc::channel();
            let server = std::thread::spawn(move || {
                let mut hello = [0; 8];
                theirs.read_exact(&mut hello).unwrap();
                theirs.write_all(b"\0SP\0\0\x31\0\0").unwrap();
                answered.send(()).unwrap();
                // Takes the command, if any, and never answers it. Ends when the socket closes.
                theirs.read_to_end(&mut Vec::new()).unwrap();
            });
            let mut session = Session::start(ours, TIMEOUT).unwrap();
            answer.recv().unwrap();
            let thread = session.thread.clone();
            if give_up {
                session.timeout = Duration::from_millis(20);
                assert!(session.exchange(vec![1]).is_err());
            } else {
                drop(session);
            }
            server.join().unwrap();
            let end = std::time::Instant::now() + Duration::from_secs(20);
            while thread.strong_count() > 0 {
                assert!(std::time::Instant::now() < end, "the thread goes on");
                // anti-slop: allow(sleep-in-test) -- asks again until the limit above
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn connections_that_cannot_be_closed_are_few() {
        let abandoned: &'static Abandoned = Box::leak(Box::default());
        let mut mute = Vec::new();
        let start = |mute: &mut Vec<UnixStream>| {
            let (ours, theirs) = UnixStream::pair().unwrap();
            mute.push(theirs);
            Session::start_beside(Pipe(ours), Duration::from_millis(5), abandoned)
        };
        for _ in 0..MAX_ABANDONED {
            let e = start(&mut mute).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        }
        let e = start(&mut mute).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        // KiCad ends, and with it the threads.
        mute.clear();
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while abandoned.is_full() {
            assert!(std::time::Instant::now() < end, "the threads go on");
            // anti-slop: allow(sleep-in-test) -- asks again until the limit above
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// KT-IPC-2.1
    #[test]
    fn a_plugin_finds_its_own_kicad_first_and_the_others_too() {
        let listed: Vec<PathBuf> = vec!["/a/api.sock".into(), "/a/api-7.sock".into()];
        for unset in [None, Some("".into())] {
            assert_eq!(Parent::of(unset, None).first(listed.clone()), listed);
        }
        for name in ["/a/api-7.sock", "ipc:///a/api-7.sock"] {
            let plugin = Parent::of(Some(name.into()), Some("secret".into()));
            assert_eq!(plugin.token_for(&listed[1]), "secret");
            assert_eq!(plugin.token_for(&listed[0]), "");
            assert_eq!(plugin.first(listed.clone()), [&*listed[1], &*listed[0]]);
        }
        let elsewhere = Parent::of(Some("/b/api.sock".into()), None);
        assert_eq!(elsewhere.first(listed.clone()).len(), 3);
        // Whose token it is cannot be told.
        let token_only = Parent::of(None, Some("secret".into()));
        assert_eq!(token_only.token_for(&listed[0]), "");
    }

    #[test]
    fn a_program_with_its_own_temporary_folder_finds_kicad() {
        let usual = PathBuf::from("/tmp/kicad");
        assert!(folders(Path::new("/run/sandbox"), None).contains(&usual));
        let dir = std::env::temp_dir().join(format!("kicad-tools-find-{}", std::process::id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for file in [a.join("api.sock"), b.join("api-7.sock"), b.join("x.sock")] {
            std::fs::write(file, "").unwrap();
        }
        // A folder named twice, also by another spelling, gives its sockets once.
        let found = listening(&[a.clone(), dir.join("b/../a"), b.clone(), dir.join("gone")]);
        assert_eq!(found, [a.join("api.sock"), b.join("api-7.sock")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_running_kicad_has_to_answer() {
        let dir = std::env::temp_dir().join(format!("kicad-tools-ipc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (gone, mute) = (dir.join("api.sock"), dir.join("api-1.sock"));
        // A socket nobody listens on any more is no KiCad.
        drop(std::os::unix::net::UnixListener::bind(&gone).unwrap());
        let sockets = [gone, dir.join("api-2.sock")];
        assert_eq!(connect(&sockets, 0).unwrap().len(), 0);
        assert_eq!(connect(&sockets, 1).unwrap_err(), IpcError::NoApi);
        // One that hangs up before the greeting is.
        let listener = std::os::unix::net::UnixListener::bind(&mute).unwrap();
        let server = std::thread::spawn(move || drop(listener.accept()));
        assert_eq!(connect(&[mute], 0).unwrap_err(), IpcError::NoApi);
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_unsaved_edits_and_old_versions() {
        let (p, _, _socket) = prepared(PARTS, eleven("DMS_MODIFIED"));
        assert_eq!(p.unwrap_err(), IpcError::Unsaved("OPAMP".into()));
        let (_, _, socket) = kicad(|_| version(10));
        let old = connect(std::slice::from_ref(&socket.0), 1).unwrap();
        let e = prepare_with(&old, Path::new(PARTS), LibraryKind::Symbol).unwrap_err();
        assert_eq!(e, IpcError::TooOld("10.0.0".into()));
    }
}
