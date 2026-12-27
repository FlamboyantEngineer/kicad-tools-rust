//! The connection: finding KiCad, sending commands, and what can go wrong.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::proto::Message;
use super::{Board, Document, Schematic};
use crate::ipc::{self, Parent, Session};

/// The first major version with every command that this library sends.
const FULL_API: u32 = 11;
/// How often a busy KiCad is asked again.
const BUSY_PAUSE: Duration = Duration::from_millis(200);

/// A kind of document that KiCad has open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DocumentKind {
    /// A board.
    Board,
    /// A schematic.
    Schematic,
    /// Either of the two.
    Any,
}

/// Why a command failed. [`ApiError::code`] is a short name for each reason.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApiError {
    /// No KiCad answers. Nothing was sent.
    NotRunning(String),
    /// KiCad answers and has no such document open.
    NoDocument(DocumentKind),
    /// This KiCad is older than [`Options::oldest`].
    TooOld {
        /// Its version.
        version: String,
        /// The major version that is needed.
        needed: u32,
    },
    /// The answer did not arrive. KiCad may have carried the command out all the same: read the
    /// document again before repeating a change.
    NoAnswer(String),
    /// KiCad refused.
    Refused {
        /// KiCad's status, such as `AS_UNHANDLED`.
        status: String,
        /// KiCad's reason.
        message: String,
    },
    /// KiCad took the command but not every item in it.
    Rejected {
        /// The item's place in the command, counted from 0.
        index: usize,
        /// The item's status, such as `ISC_INVALID_DATA`.
        status: String,
        /// KiCad's reason.
        message: String,
    },
    /// KiCad's answer, or a design that it gave, cannot be read.
    UnexpectedAnswer(String),
    /// What the caller gave makes no sense. Nothing was changed.
    Invalid(String),
    /// The document is not the one the caller has read: read it again and decide anew.
    Changed {
        /// The revision the caller has.
        expected: String,
        /// The revision of the document.
        now: String,
    },
    /// The document or the libraries do not have what the caller named.
    NotFound {
        /// What was looked for, such as `footprint`.
        what: &'static str,
        /// The name or identifier given.
        name: String,
        /// The names there are instead, where they are few.
        known: Vec<String>,
    },
    /// An item is locked. It can be changed once it is unlocked.
    Locked {
        /// What it is, such as `footprint`.
        what: &'static str,
        /// Its name or identifier.
        name: String,
    },
    /// A file or folder to write is there already.
    Exists(PathBuf),
    /// A file or folder could not be read or written.
    Io {
        /// The file.
        path: PathBuf,
        /// The kind of failure, such as [`std::io::ErrorKind::StorageFull`].
        kind: std::io::ErrorKind,
        /// The system's reason.
        reason: String,
    },
    /// A change failed, and KiCad did not confirm that it dropped the undo step
    /// ([`Document::commit`]): what was changed until then may still be there, and later changes
    /// may join it. Undo in KiCad, or load the file again.
    StepOpen {
        /// Why the change failed.
        cause: Box<ApiError>,
        /// Why the step could not be dropped.
        drop: Box<ApiError>,
    },
}

impl ApiError {
    /// A failure of the file system at `path`.
    pub fn io(path: &Path, e: &std::io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            kind: e.kind(),
            reason: e.to_string(),
        }
    }

    /// `name` is not there.
    pub(super) fn not_found(what: &'static str, name: impl Into<String>) -> Self {
        Self::NotFound {
            what,
            name: name.into(),
            known: Vec::new(),
        }
    }

    /// `name` is locked.
    pub(super) fn locked(what: &'static str, name: impl Into<String>) -> Self {
        Self::Locked {
            what,
            name: name.into(),
        }
    }

    /// A name for the reason that stays when the text is worded anew, such as `not_running`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotRunning(_) => "not_running",
            Self::NoDocument(_) => "no_document",
            Self::TooOld { .. } => "too_old",
            Self::NoAnswer(_) => "no_answer",
            Self::Refused { .. } if self.is_busy() => "busy",
            Self::Refused { .. } if self.is_unsupported() => "unsupported",
            Self::Refused { .. } if self.is_not_found() => "not_found",
            Self::Refused { .. } => "refused",
            Self::Rejected { .. } => "rejected",
            Self::UnexpectedAnswer(_) => "unexpected_answer",
            Self::Invalid(_) => "invalid",
            Self::Changed { .. } => "changed",
            Self::NotFound { .. } => "not_found",
            Self::Locked { .. } => "locked",
            Self::Exists(_) => "exists",
            Self::Io { .. } => "io",
            Self::StepOpen { .. } => "step_open",
        }
    }

    /// Whether no KiCad that answers has the document. One that was opened since the last look may have it.
    pub fn is_not_open(&self) -> bool {
        matches!(self, Self::NotRunning(_) | Self::NoDocument(_))
    }

    /// Whether what was named is not there, by this library's search or by KiCad's own words.
    pub fn is_not_found(&self) -> bool {
        match self {
            Self::NotFound { .. } => true,
            Self::Refused { status, message } => {
                status == "AS_BAD_REQUEST"
                    && message.contains("none of the requested items were found")
            }
            _ => false,
        }
    }

    /// Whether KiCad could not read the file of a 3D model during an export.
    pub fn is_unreadable_model(&self) -> bool {
        matches!(self, Self::Refused { message, .. }
            if message.contains("Cannot identify actual file type"))
    }

    /// Whether this KiCad does not have the command, or its editor is not open.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Refused { status, .. }
            if status == "AS_UNHANDLED" || status == "AS_UNIMPLEMENTED")
    }

    /// Whether KiCad was still busy, with a dialog or a running tool, after
    /// [`Options::busy_wait`].
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Refused { status, .. }
            if status == "AS_BUSY" || status == "AS_NOT_READY")
    }

    /// Whether a change may have been made although the command failed.
    pub fn is_uncertain(&self) -> bool {
        matches!(self, Self::NoAnswer(_) | Self::StepOpen { .. })
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning(why) => write!(
                f,
                "No KiCad to talk to: {why}. Open the project in KiCad and turn on its API in \
                 Preferences > Plugins"
            ),
            Self::NoDocument(kind) => {
                let kind = match kind {
                    DocumentKind::Board => "board",
                    DocumentKind::Schematic => "schematic",
                    DocumentKind::Any => "board or schematic",
                };
                write!(f, "no {kind} is open in KiCad")
            }
            Self::TooOld { version, needed } => {
                write!(f, "KiCad {version} is open, and KiCad {needed} is needed")
            }
            Self::NoAnswer(why) => write!(
                f,
                "KiCad did not answer ({why}). It may have carried the command out; read the \
                 document again before repeating a change"
            ),
            Self::Refused { status, message } if message.is_empty() => {
                write!(f, "KiCad refused the command: {status}")
            }
            Self::Refused { status, message } => write!(f, "KiCad refused: {message} ({status})"),
            Self::Rejected {
                index,
                status,
                message,
            } => write!(f, "KiCad rejected item {index}: {status} {message}"),
            Self::UnexpectedAnswer(why) | Self::Invalid(why) => f.write_str(why),
            Self::Changed { expected, now } => write!(
                f,
                "the document has changed since revision {expected}: read it again; it is {now} now"
            ),
            Self::NotFound { what, name, known } => {
                write!(f, "there is no {what} {name}")?;
                if known.is_empty() {
                    return Ok(());
                }
                write!(f, "; the {what}s are {}", known.join(" "))
            }
            Self::Locked { what, name } => write!(f, "{what} {name} is locked"),
            Self::Exists(path) => write!(f, "{} exists already", path.display()),
            Self::Io { path, reason, .. } => write!(f, "{}: {reason}", path.display()),
            Self::StepOpen { cause, drop } => write!(
                f,
                "{cause}. The changes made until then could not be dropped ({drop}): undo them in \
                 KiCad or load the file again"
            ),
        }
    }
}

impl std::error::Error for ApiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::StepOpen { cause, .. } => Some(cause),
            _ => None,
        }
    }
}

/// How to connect.
#[derive(Debug, Clone)]
pub struct Options {
    /// The name KiCad logs for this program. KiCad allows one open undo step for each name, so the
    /// number of the process and of the [`Client`] in it are added.
    pub name: String,
    /// The token to send to every instance. Empty, the default, sends the one of `KICAD_API_TOKEN` to the KiCad
    /// that `KICAD_API_SOCKET` names, as it does for the plugins it starts, and accepts whichever other
    /// instance answers.
    pub token: String,
    /// How long one answer may take, but for what [`Options::long_timeout`] is for.
    pub timeout: Duration,
    /// How long to keep asking while KiCad says it is busy. A busy KiCad has not run the command,
    /// so asking again does not repeat a change.
    pub busy_wait: Duration,
    /// How long exports, checks and loading may take, each.
    pub long_timeout: Duration,
    /// The oldest major version to talk to. Default 11, which has all that this library uses. KiCad 9 and 10 have
    /// the commands to read, create, change and delete the items of a board, not those for schematics,
    /// libraries, exports and checks. What a version lacks fails with [`ApiError::is_unsupported`].
    pub oldest: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            name: "kicad-tools".into(),
            token: String::new(),
            timeout: Duration::from_secs(15),
            busy_wait: Duration::from_secs(10),
            long_timeout: Duration::from_mins(10),
            oldest: FULL_API,
        }
    }
}

/// KiCad's version.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    /// 11 in 11.0.2.
    pub major: u32,
    /// 0 in 11.0.2.
    pub minor: u32,
    /// 2 in 11.0.2.
    pub patch: u32,
    /// The version with its build.
    pub full: String,
}

/// A connection to one running KiCad. Clones share it, and commands run one after the other. Clones
/// also share the undo step [`Document::commit`] opens: only one of them can have one at a time.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    socket: PathBuf,
    options: Options,
    /// The name sent. No other client has it.
    name: String,
    state: Mutex<State>,
}

/// When a wait of `limit` ends. `None` is never: the limit is beyond what the clock can count.
pub(super) fn deadline(limit: Duration) -> Option<Instant> {
    Instant::now().checked_add(limit)
}

/// Whether [`deadline`] has passed.
pub(super) fn is_over(end: Option<Instant>) -> bool {
    end.is_some_and(|end| Instant::now() >= end)
}

/// Checks that KiCad's answer to `command` has the fields that will be read. A later KiCad may answer
/// with another message, and reading a field a message does not have panics.
fn has_fields(command: &Message, reply: Message, fields: &[&str]) -> Result<Message, ApiError> {
    if fields.iter().all(|f| reply.has_field(f)) {
        return Ok(reply);
    }
    Err(ApiError::UnexpectedAnswer(format!(
        "KiCad answered {} with {}, which this version cannot read",
        command.name(),
        reply.name()
    )))
}

struct State {
    session: Option<Session>,
    token: String,
    /// The major version; 0 until it is known.
    major: u32,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Client").field(&self.0.socket).finish()
    }
}

/// Connects to those of `sockets` that answer, and says why the others do not.
fn answering(
    sockets: &[PathBuf],
    options: &Options,
    parent: &Parent,
) -> (Vec<Client>, Vec<ApiError>) {
    let (mut clients, mut why) = (Vec::new(), Vec::new());
    for socket in sockets {
        match Client::open_as(socket, options.clone(), parent) {
            Ok(client) => clients.push(client),
            Err(e) => why.push(e),
        }
    }
    (clients, why)
}

/// The error that tells most of why no KiCad can be used.
fn none(why: Vec<ApiError>) -> ApiError {
    let rank = |e: &ApiError| match e {
        ApiError::TooOld { .. } => 0,
        ApiError::NotRunning(_) => 2,
        _ => 1,
    };
    let found = why.into_iter().min_by_key(rank);
    let found = found.filter(|e| rank(e) < 2);
    found.unwrap_or_else(|| ApiError::NotRunning("its API does not answer".into()))
}

/// How long to wait for a KiCad when only looking whether it is there.
const LOOK: Duration = Duration::from_secs(2);

/// `clients` without those that ended, and with those of `sockets` that are new.
pub(super) fn renewed(clients: &[Client], sockets: &[PathBuf]) -> Result<Vec<Client>, ApiError> {
    let options = clients.first().map(|c| c.0.options.clone());
    let options = options.unwrap_or_default();
    let mut out: Vec<_> = clients.iter().filter(|c| c.still_runs()).cloned().collect();
    let new = sockets
        .iter()
        .filter(|s| !out.iter().any(|c| c.socket() == *s));
    let new: Vec<PathBuf> = new.cloned().collect();
    let (new, why) = answering(&new, &options, &Parent::current());
    out.extend(new);
    if out.is_empty() {
        return Err(none(why));
    }
    Ok(out)
}

impl Client {
    /// Connects to the running KiCad: the one `KICAD_API_SOCKET` names when it answers, else the first
    /// that does.
    ///
    /// # Errors
    /// When none answers. The error is the one of [`Client::connect_any`].
    pub fn connect() -> Result<Self, ApiError> {
        let mut why = Vec::new();
        for socket in ipc::sockets() {
            match Self::open(&socket, Options::default()) {
                Ok(client) => return Ok(client),
                Err(e) => why.push(e),
            }
        }
        Err(none(why))
    }

    /// Connects to every running KiCad that answers. The board and schematic editor of one project
    /// can run as two instances. [`Client::connect_any`] says why when there is none.
    pub fn connect_all(options: &Options) -> Vec<Self> {
        answering(&ipc::sockets(), options, &Parent::current()).0
    }

    /// [`Client::connect_all`] for a caller that needs at least one.
    ///
    /// # Errors
    /// When none answers: [`ApiError::TooOld`] when one is older than [`Options::oldest`], else what a KiCad that runs
    /// said, such as that it is busy, else [`ApiError::NotRunning`].
    pub fn connect_any(options: &Options) -> Result<Vec<Self>, ApiError> {
        let (clients, why) = answering(&ipc::sockets(), options, &Parent::current());
        if clients.is_empty() {
            return Err(none(why));
        }
        Ok(clients)
    }

    /// Asks once, without waiting for a KiCad that is busy, whether this one still runs. One that is busy or
    /// slow does; another program at the same socket is not the same KiCad.
    fn still_runs(&self) -> bool {
        let command = Message::new("common.commands.GetVersion");
        let limit = self.0.options.timeout.min(LOOK);
        match self.call_once(&command, limit) {
            Err(ApiError::NotRunning(_)) => false,
            Err(ApiError::Refused { status, .. }) => status != "AS_TOKEN_MISMATCH",
            _ => true,
        }
    }

    /// Connects to the KiCad behind `socket`, a path that may start with `ipc://`.
    ///
    /// # Errors
    /// When it is older than [`Options::oldest`], does not answer or belongs to an instance with another token.
    pub fn open(socket: &Path, options: Options) -> Result<Self, ApiError> {
        Self::open_as(socket, options, &Parent::current())
    }

    /// [`Client::open`] for a program that `parent` started.
    fn open_as(socket: &Path, options: Options, parent: &Parent) -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let socket = match socket.to_str().and_then(|s| s.strip_prefix("ipc://")) {
            Some(path) => PathBuf::from(path),
            None => socket.to_owned(),
        };
        let (token, of_parent) = match parent.token_for(&socket) {
            token if options.token.is_empty() && !token.is_empty() => (token.to_owned(), true),
            _ => (options.token.clone(), false),
        };
        let name = format!(
            "{} {}-{}",
            options.name,
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let client = Self(Arc::new(Inner {
            socket,
            options,
            name,
            state: Mutex::new(State {
                session: None,
                token,
                major: 0,
            }),
        }));
        let mut version = client.version();
        if matches!(version, Err(ApiError::NotRunning(_))) && of_parent {
            // The KiCad that started this program was closed, and another one may be at its socket by now.
            client.state().token.clear();
            version = client.version();
        }
        let version = version?;
        let needed = client.0.options.oldest;
        if version.major < needed {
            return Err(ApiError::TooOld {
                version: version.full,
                needed,
            });
        }
        client.state().major = version.major;
        Ok(client)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        let state = self.0.state.lock();
        state.unwrap_or_else(PoisonError::into_inner)
    }

    /// How this client was asked to connect.
    pub fn options(&self) -> &Options {
        &self.0.options
    }

    /// The socket this client uses.
    pub fn socket(&self) -> &Path {
        &self.0.socket
    }

    /// Sends a command and returns KiCad's answer.
    ///
    /// # Errors
    /// When KiCad refuses or does not answer.
    pub fn call(&self, command: &Message) -> Result<Message, ApiError> {
        self.call_within(command, self.0.options.timeout)
    }

    /// [`Client::call`] with its own limit for the answer.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn call_within(&self, command: &Message, limit: Duration) -> Result<Message, ApiError> {
        let end = deadline(self.0.options.busy_wait);
        loop {
            match self.call_once(command, limit) {
                Err(e) if e.is_busy() && !is_over(end) => std::thread::sleep(BUSY_PAUSE),
                other => return other,
            }
        }
    }

    /// [`Client::call`] for an answer of which `fields` are read.
    pub(super) fn call_for(&self, command: &Message, fields: &[&str]) -> Result<Message, ApiError> {
        has_fields(command, self.call(command)?, fields)
    }

    /// [`Client::call_for`] for what may take long.
    pub(super) fn call_long_for(
        &self,
        command: &Message,
        fields: &[&str],
    ) -> Result<Message, ApiError> {
        let reply = self.call_within(command, self.0.options.long_timeout)?;
        has_fields(command, reply, fields)
    }

    fn call_once(&self, command: &Message, limit: Duration) -> Result<Message, ApiError> {
        let mut state = self.state();
        if state.session.as_ref().is_none_or(Session::is_dead) {
            // Nothing was sent, so asking again repeats nothing.
            let not_running = |e: std::io::Error| match e.kind() {
                std::io::ErrorKind::WouldBlock => ApiError::Refused {
                    status: "AS_BUSY".into(),
                    message: e.to_string(),
                },
                _ => ApiError::NotRunning(e.to_string()),
            };
            let stream = ipc::open(&self.0.socket).map_err(not_running)?;
            let session = Session::start(stream, self.0.options.timeout.min(limit));
            state.session = Some(session.map_err(not_running)?);
        }
        let request = Message::new("common.ApiRequest")
            .with("header.kicad_token", state.token.as_str())
            .with("header.client_name", self.0.name.as_str())
            .with("message", command.pack());
        let Some(session) = state.session.as_mut() else {
            unreachable!("connected above")
        };
        session.timeout = limit;
        let reply = session.exchange(request.encode()).map_err(|e| {
            if ipc::is_unsent(&e) {
                // This KiCad was closed since the last command.
                return ApiError::NotRunning(e.to_string());
            }
            ApiError::NoAnswer(e.to_string())
        })?;
        let reply = Message::decode("common.ApiResponse", &reply)
            .map_err(|e| ApiError::NoAnswer(e.to_string()))?;
        let status = reply.enumeration("status.status");
        if status == "AS_TOKEN_MISMATCH" && self.0.options.token.is_empty() {
            // The token was learned from the KiCad that was at this socket before.
            return Err(ApiError::NotRunning(
                "it was closed, and another KiCad was started".into(),
            ));
        }
        if status != "AS_OK" {
            let refused = |message: String| ApiError::Refused {
                status: status.clone(),
                message,
            };
            let why = refused(reply.text("status.error_message").into());
            if (1..FULL_API).contains(&state.major) && why.is_unsupported() {
                return Err(refused(format!(
                    "KiCad {} does not have {}, and KiCad {FULL_API} may be needed",
                    state.major,
                    command.kind()
                )));
            }
            return Err(why);
        }
        if state.token.is_empty() {
            state.token = reply.text("header.kicad_token").into();
        }
        let Some(any) = reply.message("message") else {
            return Ok(Message::new("google.protobuf.Empty"));
        };
        any.unpack().ok_or_else(|| {
            let what = any.text("type_url");
            ApiError::UnexpectedAnswer(format!("KiCad answered with an unknown message {what}"))
        })
    }

    /// KiCad's version.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn version(&self) -> Result<Version, ApiError> {
        let command = Message::new("common.commands.GetVersion");
        let v = self.call_for(&command, &["version.full_version"])?;
        let part = |name: &str| u32::try_from(v.int(name)).unwrap_or_default();
        Ok(Version {
            major: part("version.major"),
            minor: part("version.minor"),
            patch: part("version.patch"),
            full: v.text("version.full_version").into(),
        })
    }

    /// The open documents of a type such as `DOCTYPE_PCB`; none when this KiCad has no editor for it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn documents(&self, kind: &str) -> Result<Vec<Document>, ApiError> {
        let command = Message::new("common.commands.GetOpenDocuments").try_with("type", kind)?;
        match self.call_for(&command, &["documents.type"]) {
            Ok(reply) => Ok(reply
                .messages("documents")
                .map(|d| Document::new(self.clone(), d.clone()))
                .collect()),
            Err(e) if e.is_unsupported() => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The open board.
    ///
    /// # Errors
    /// When none is open, or as [`Client::call`].
    pub fn board(&self) -> Result<Board, ApiError> {
        let mut found = self.documents("DOCTYPE_PCB")?;
        if found.is_empty() {
            return Err(ApiError::NoDocument(DocumentKind::Board));
        }
        Ok(Board::new(found.swap_remove(0)))
    }

    /// The open schematic, all its sheets.
    ///
    /// # Errors
    /// When none is open, or as [`Client::call`].
    pub fn schematic(&self) -> Result<Schematic, ApiError> {
        let mut found = self.documents("DOCTYPE_SCHEMATIC")?;
        if found.is_empty() {
            return Err(ApiError::NoDocument(DocumentKind::Schematic));
        }
        Ok(Schematic::new(&found.swap_remove(0)))
    }

    /// Opens a file of type `kind`, such as `DOCTYPE_SCHEMATIC`. Only a KiCad without a window
    /// ([`Server`](super::Server)) can.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn open_document(&self, path: &Path, kind: &str) -> Result<Document, ApiError> {
        self.document_command("OpenDocument", path, kind)
    }

    /// Makes a document, with its project if there is none, in memory until it is saved. Only a
    /// KiCad without a window can.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn create_document(&self, path: &Path, kind: &str) -> Result<Document, ApiError> {
        self.document_command("CreateDocument", path, kind)
    }

    fn document_command(&self, name: &str, path: &Path, kind: &str) -> Result<Document, ApiError> {
        let command = Message::new(&format!("common.commands.{name}"))
            .try_with("type", kind)?
            .with("path", super::document::full(path)?);
        let reply = self.call_long_for(&command, &["document.type"])?;
        let spec = reply.message("document").cloned();
        let spec =
            spec.ok_or_else(|| ApiError::UnexpectedAnswer("KiCad opened no document".into()))?;
        Ok(Document::new(self.clone(), spec))
    }

    /// Runs an action of an editor by its internal name, such as `pcbnew.InteractiveSelection.ClearSelection`.
    /// Returns KiCad's status: `RAS_OK`, `RAS_INVALID` or `RAS_FRAME_NOT_OPEN`. KiCad does not
    /// promise that these names stay.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn run_action(&self, action: &str) -> Result<String, ApiError> {
        let command = Message::new("common.commands.RunAction").with("action", action);
        let reply = self.call_for(&command, &["status"])?;
        Ok(reply.enumeration("status"))
    }

    /// Redraws an editor, such as `FT_PCB_EDITOR`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn refresh(&self, frame: &str) -> Result<(), ApiError> {
        let command = Message::new("common.commands.RefreshEditor").try_with("frame", frame)?;
        self.call(&command).map(drop)
    }

    /// Where a program of this KiCad is, such as `kicad-cli`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn program(&self, name: &str) -> Result<PathBuf, ApiError> {
        let command = Message::new("common.commands.GetKiCadBinaryPath").with("binary_name", name);
        Ok(self.call_for(&command, &["path"])?.text("path").into())
    }

    /// The folder for a plugin's settings.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn plugin_settings(&self, identifier: &str) -> Result<PathBuf, ApiError> {
        let command = Message::new("common.commands.GetPluginSettingsPath");
        let reply = self.call_for(&command.with("identifier", identifier), &["response"])?;
        Ok(reply.text("response").into())
    }

    /// KiCad's folders by kind, such as `PATH_STOCK_FOOTPRINTS`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn paths(&self) -> Result<Vec<(String, PathBuf)>, ApiError> {
        let command = Message::new("common.commands.GetPaths");
        let reply = self.call_for(&command, &["paths.type", "paths.path"])?;
        Ok(reply
            .messages("paths")
            .map(|p| (p.enumeration("type"), p.text("path").into()))
            .collect())
    }

    /// The box around a text (`common.types.Text`) as KiCad draws it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn text_extents(&self, text: &Message) -> Result<Message, ApiError> {
        let command = Message::new("common.commands.GetTextExtents");
        self.call(&command.try_with("text", text.clone())?)
    }

    /// Texts and text boxes (`common.types.Text`, `common.types.TextBox`) as the shapes KiCad draws, one
    /// `common.types.CompoundShape` each.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn text_shapes(&self, texts: &[Message]) -> Result<Vec<Message>, ApiError> {
        let mut command = Message::new("common.commands.GetTextAsShapes");
        for text in texts {
            let field = if text.kind() == "TextBox" {
                "textbox"
            } else {
                "text"
            };
            let text = Message::new("common.commands.TextOrTextBox").try_with(field, text.clone());
            command.push("text", text?);
        }
        let reply = self.call_for(&command, &["text_with_shapes.shapes"])?;
        Ok(reply
            .messages("text_with_shapes")
            .filter_map(|t| t.message("shapes").cloned())
            .collect())
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;

    use super::*;

    /// What the stand-in for KiCad does with a command.
    pub(crate) enum Answer {
        Reply(&'static str, Message),
        Hang,
        /// Answers `AS_OK` and ends the connection, as a KiCad that is closed does. An empty message is logged then.
        Quit,
    }

    fn ok() -> Answer {
        Answer::Reply("AS_OK", Message::new("google.protobuf.Empty"))
    }

    pub(crate) fn version(major: i64) -> Answer {
        let version = Message::new("common.commands.GetVersionResponse");
        Answer::Reply("AS_OK", version.with("version.major", major))
    }

    /// Answers one connection as KiCad does.
    fn serve(
        mut stream: UnixStream,
        token: &str,
        answer: &impl Fn(&Message) -> Answer,
        log: &mpsc::Sender<Message>,
    ) {
        let mut hello = [0; 8];
        stream.read_exact(&mut hello).unwrap();
        stream.write_all(b"\0SP\0\0\x31\0\0").unwrap();
        let mut head = [0; 9];
        while stream.read_exact(&mut head).is_ok() {
            let len = u64::from_be_bytes(head[1..].try_into().unwrap());
            let mut body = vec![0; len as usize];
            stream.read_exact(&mut body).unwrap();
            let request = Message::decode("common.ApiRequest", &body[4..]).unwrap();
            let command = request.message("message").and_then(Message::unpack);
            let command = command.unwrap();
            let _ = log.send(command.clone());
            let given = request.text("header.kicad_token");
            let answer = if given.is_empty() || given == token {
                answer(&command)
            } else {
                Answer::Reply("AS_TOKEN_MISMATCH", Message::new("google.protobuf.Empty"))
            };
            let quits = matches!(answer, Answer::Quit);
            let (status, message) = match answer {
                Answer::Reply(status, message) => (status, message),
                Answer::Quit => ("AS_OK", Message::new("google.protobuf.Empty")),
                Answer::Hang => continue,
            };
            let reply = Message::new("common.ApiResponse")
                .with("header.kicad_token", token)
                .with("status.status", status)
                .with("status.error_message", "why")
                .with("message", message.pack())
                .encode();
            let mut out = vec![1];
            out.extend_from_slice(&(reply.len() as u64 + 4).to_be_bytes());
            out.extend_from_slice(&body[..4]);
            out.extend_from_slice(&reply);
            stream.write_all(&out).unwrap();
            if quits {
                drop(stream);
                let _ = log.send(Message::new("google.protobuf.Empty"));
                return;
            }
        }
    }

    /// Removes the socket's file.
    pub(crate) struct Socket(PathBuf);

    impl Drop for Socket {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Connects to a stand-in for KiCad. The commands it gets arrive at the receiver.
    pub(crate) fn kicad(
        answer: impl Fn(&Message) -> Answer + Send + Sync + 'static,
    ) -> (Result<Client, ApiError>, mpsc::Receiver<Message>, Socket) {
        kicad_with("token", answer)
    }

    /// [`kicad`] whose token is `token`.
    fn kicad_with(
        token: &'static str,
        answer: impl Fn(&Message) -> Answer + Send + Sync + 'static,
    ) -> (Result<Client, ApiError>, mpsc::Receiver<Message>, Socket) {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("kicad-tools-test-{}-{count}.sock", std::process::id());
        let path = std::env::temp_dir().join(name);
        let listener = UnixListener::bind(&path).unwrap();
        let (log, seen) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::scope(|scope| {
                for stream in listener.incoming() {
                    scope.spawn(|| serve(stream.unwrap(), token, &answer, &log));
                }
            });
        });
        let options = Options {
            timeout: Duration::from_millis(300),
            busy_wait: Duration::from_secs(5),
            ..Options::default()
        };
        (Client::open(&path, options), seen, Socket(path))
    }

    fn names(seen: &mpsc::Receiver<Message>) -> Vec<String> {
        seen.try_iter().map(|m| m.kind().to_owned()).collect()
    }

    /// KT-LIVE-1.2
    #[test]
    fn refuses_a_kicad_before_11() {
        let (client, _, _socket) = kicad(|_| version(10));
        let why = client.unwrap_err();
        assert!(matches!(why, ApiError::TooOld { needed: 11, .. }), "{why}");
    }

    /// KT-LIVE-1.2
    #[test]
    fn a_host_can_talk_to_an_older_kicad_and_learns_what_it_lacks() {
        let (_, _, socket) = kicad(|command| match command.kind() {
            "GetVersion" => version(9),
            "Ping" => ok(),
            _ => Answer::Reply("AS_UNHANDLED", Message::new("google.protobuf.Empty")),
        });
        let options = Options {
            timeout: Duration::from_secs(20),
            oldest: 9,
            ..Options::default()
        };
        let client = Client::open(&socket.0, options).unwrap();
        client.call(&Message::new("common.commands.Ping")).unwrap();
        let lacks = client.paths().unwrap_err();
        assert_eq!(
            (lacks.is_unsupported(), lacks.code()),
            (true, "unsupported")
        );
        let text = lacks.to_string();
        assert!(text.contains("KiCad 9 does not have GetPaths"), "{text}");
    }

    /// KT-LIVE-2.7
    #[test]
    fn a_failure_has_a_code_and_the_words_for_a_person() {
        let what = "footprint";
        let known = vec!["/".into(), "/A/".into()];
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        for (error, code, text) in [
            (
                ApiError::not_found(what, "U1"),
                "not_found",
                "there is no footprint U1",
            ),
            (
                ApiError::NotFound {
                    what: "sheet",
                    name: "B".into(),
                    known,
                },
                "not_found",
                "there is no sheet B; the sheets are / /A/",
            ),
            (
                ApiError::locked(what, "U1"),
                "locked",
                "footprint U1 is locked",
            ),
            (
                ApiError::Exists("a.pdf".into()),
                "exists",
                "a.pdf exists already",
            ),
            (
                ApiError::io(Path::new("a.pdf"), &full),
                "io",
                &format!("a.pdf: {full}"),
            ),
            (
                ApiError::NoDocument(DocumentKind::Board),
                "no_document",
                "no board is open in KiCad",
            ),
        ] {
            assert_eq!((error.code(), error.to_string().as_str()), (code, text));
        }
        let refused = |message: &str| ApiError::Refused {
            status: "AS_BAD_REQUEST".into(),
            message: message.into(),
        };
        assert_eq!(
            refused("none of the requested items were found").code(),
            "not_found"
        );
        assert!(refused("Cannot identify actual file type").is_unreadable_model());
        assert_eq!(refused("no").code(), "refused");
    }

    /// KT-LIVE-2.2, 2.4
    #[test]
    fn waits_for_a_busy_kicad_and_names_a_refusal() {
        let tries = AtomicU32::new(0);
        let (client, seen, _socket) = kicad(move |command| match command.kind() {
            "GetVersion" => version(11),
            "Ping" if tries.fetch_add(1, Ordering::Relaxed) == 0 => {
                Answer::Reply("AS_BUSY", Message::new("google.protobuf.Empty"))
            }
            "Ping" => ok(),
            _ => Answer::Reply("AS_UNHANDLED", Message::new("google.protobuf.Empty")),
        });
        let client = client.unwrap();
        client.call(&Message::new("common.commands.Ping")).unwrap();
        assert_eq!(names(&seen), ["GetVersion", "Ping", "Ping"]);
        let refused = client.run_action("x").unwrap_err();
        assert!(refused.is_unsupported() && refused.to_string().contains("why"));
        // An editor that is not there has no documents.
        assert!(client.documents("DOCTYPE_PCB").unwrap().is_empty());
        assert!(matches!(
            client.board(),
            Err(ApiError::NoDocument(DocumentKind::Board))
        ));
    }

    fn board(command: &Message) -> Answer {
        match command.kind() {
            "GetVersion" => version(11),
            "GetOpenDocuments" => {
                let document = Message::new("common.types.DocumentSpecifier")
                    .with("type", "DOCTYPE_PCB")
                    .with("board_filename", "a.kicad_pcb");
                let reply = Message::new("common.commands.GetOpenDocumentsResponse");
                Answer::Reply("AS_OK", reply.with_all("documents", [document]))
            }
            "BeginCommit" => Answer::Reply(
                "AS_OK",
                Message::new("common.commands.BeginCommitResponse").with("id.value", "step"),
            ),
            "DeleteItems" => {
                let failed = Message::new("common.commands.ItemDeletionResult")
                    .with("status", "IDS_NONEXISTENT");
                let reply = Message::new("common.commands.DeleteItemsResponse")
                    .with("status", "IRS_OK")
                    .with_all("deleted_items", [failed]);
                Answer::Reply("AS_OK", reply)
            }
            "SaveDocument" => Answer::Hang,
            _ => ok(),
        }
    }

    /// KT-LIVE-4.1, 4.2
    #[test]
    fn a_failed_change_leaves_nothing() {
        let (client, seen, _socket) = kicad(board);
        let board = client.unwrap().board().unwrap();
        names(&seen);
        board.commit("Nothing", |_| Ok(())).unwrap();
        let sent: Vec<_> = seen.try_iter().collect();
        assert_eq!(sent[1].enumeration("action"), "CMA_COMMIT");
        assert_eq!(sent[1].text("message"), "Nothing");
        assert_eq!(sent[1].text("id.value"), "step");
        let failed = board.commit("Delete", |b| b.delete(&["gone"]));
        assert!(matches!(failed, Err(ApiError::Rejected { index: 0, .. })));
        let sent: Vec<_> = seen.try_iter().collect();
        assert_eq!(sent.last().unwrap().enumeration("action"), "CMA_DROP");
    }

    /// KT-LIVE-2.3
    #[test]
    fn a_missing_answer_is_uncertain_and_the_next_command_connects_again() {
        let (client, seen, _socket) = kicad(board);
        let board = client.unwrap().board().unwrap();
        let limit = Duration::from_millis(50);
        let save = Message::new("common.commands.SaveDocument");
        let lost = board.client().call_within(&save, limit).unwrap_err();
        assert!(lost.is_uncertain());
        names(&seen);
        board.clear_selection().unwrap();
        assert_eq!(names(&seen), ["ClearSelection"]);
    }

    /// KT-LIVE-2.3, KT-TOOLS-1.10
    #[test]
    fn a_kicad_closed_since_the_last_command_is_not_running() {
        let (client, seen, socket) = kicad(|command| match command.kind() {
            "Ping" => Answer::Quit,
            _ => version(11),
        });
        let client = client.unwrap();
        let ping = Message::new("common.commands.Ping");
        client.call(&ping).unwrap();
        while seen.recv().unwrap().kind() != "Empty" {}
        std::fs::remove_file(&socket.0).unwrap();
        let lost = client.call(&ping).unwrap_err();
        assert!(matches!(lost, ApiError::NotRunning(_)), "{lost}");
        assert!(!lost.is_uncertain());
        assert_eq!(names(&seen), [""; 0]);
        assert!(!client.still_runs());
    }

    fn sockets(sockets: &[&Socket]) -> Vec<PathBuf> {
        sockets.iter().map(|s| s.0.clone()).collect()
    }

    /// KT-LIVE-1.6
    #[test]
    fn a_client_without_a_kicad_says_why() {
        let options = Options {
            timeout: Duration::from_millis(100),
            busy_wait: Duration::ZERO,
            ..Options::default()
        };
        let why = |all: &[&Socket]| none(answering(&sockets(all), &options, &Parent::default()).1);
        let gone = Socket("/nothing/here.sock".into());
        let (_, _, old) = kicad(|_| version(10));
        let (_, _, busy) =
            kicad(|_| Answer::Reply("AS_NOT_READY", Message::new("google.protobuf.Empty")));
        let (_, _, good) = kicad(|_| version(11));
        assert!(matches!(why(&[]), ApiError::NotRunning(_)));
        assert!(matches!(why(&[&gone]), ApiError::NotRunning(_)));
        assert!(why(&[&gone, &busy]).is_busy());
        assert!(matches!(
            why(&[&busy, &old, &gone]),
            ApiError::TooOld { .. }
        ));
        assert_eq!(
            answering(
                &sockets(&[&old, &good, &gone]),
                &options,
                &Parent::default()
            )
            .0
            .len(),
            1
        );
    }

    /// KT-LIVE-1.3: with the variables that a plugin gets from the KiCad that started it.
    #[test]
    fn a_plugin_reaches_every_kicad_with_the_token_of_each() {
        let (_, _, own) = kicad_with("own", |_| version(11));
        let (_, _, other) = kicad_with("other", |_| version(11));
        let options = Options {
            timeout: Duration::from_secs(20),
            ..Options::default()
        };
        let plugin = Parent::of(Some(own.0.clone().into()), Some("own".into()));
        let both = sockets(&[&own, &other]);
        let (found, why) = answering(&both, &options, &plugin);
        assert_eq!((found.len(), why), (2, Vec::new()));
        // The one that started this program was closed, and another one is at its socket.
        let late = Parent::of(Some(own.0.clone().into()), Some("closed".into()));
        assert_eq!(answering(&both, &options, &late).0.len(), 2);
        // Without the socket it is not known whose token it is.
        let token_only = Parent::of(None, Some("own".into()));
        assert_eq!(answering(&both, &options, &token_only).0.len(), 2);
        // One that the caller names is for every instance.
        let named = Options {
            token: "own".into(),
            ..options
        };
        let (found, _) = answering(&both, &named, &Parent::default());
        assert_eq!(
            found.iter().map(Client::socket).collect::<Vec<_>>(),
            [&own.0]
        );
    }

    /// KT-TOOLS-1.10
    #[test]
    fn a_refresh_keeps_what_runs_and_finds_what_is_new() {
        let quiet = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hangs = quiet.clone();
        let (slow, _, slow_socket) = kicad(move |_| {
            if hangs.load(Ordering::Relaxed) {
                Answer::Hang
            } else {
                version(11)
            }
        });
        let (_, _, new) = kicad(|_| version(11));
        let slow = slow.unwrap();
        let there = sockets(&[&slow_socket, &new]);
        let all = renewed(std::slice::from_ref(&slow), &there).unwrap();
        assert_eq!(all.iter().map(Client::socket).collect::<Vec<_>>(), there);
        // The same connection, and with it the open undo step.
        assert!(Arc::ptr_eq(&all[0].0, &slow.0));

        // One that gives no answer may still have the document.
        quiet.store(true, Ordering::Relaxed);
        let still = renewed(&all, &[]).unwrap();
        assert_eq!(still.len(), 2);

        // One that was closed is gone, and another at its socket is another.
        let gone = Client(Arc::new(Inner {
            socket: "/nothing/here.sock".into(),
            options: slow.0.options.clone(),
            name: "gone".into(),
            state: Mutex::new(State {
                session: None,
                token: String::new(),
                major: 0,
            }),
        }));
        assert_eq!(
            renewed(&[gone.clone(), all[1].clone()], &[]).unwrap().len(),
            1
        );
        assert!(matches!(
            renewed(&[gone], &[]),
            Err(ApiError::NotRunning(_))
        ));
    }

    /// KT-TOOLS-1.10
    #[test]
    fn another_kicad_at_the_same_socket_is_connected_anew() {
        let restarted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let new = restarted.clone();
        let (client, _, socket) = kicad(move |_| {
            // It refuses the old token once.
            if new.swap(false, Ordering::Relaxed) {
                Answer::Reply("AS_TOKEN_MISMATCH", Message::new("google.protobuf.Empty"))
            } else {
                version(11)
            }
        });
        let client = client.unwrap();
        // A command for the first one is not carried out by the second.
        restarted.store(true, Ordering::Relaxed);
        let refused = client.call(&Message::new("common.commands.Ping"));
        assert!(matches!(refused, Err(ApiError::NotRunning(_))));
        restarted.store(true, Ordering::Relaxed);
        let found = renewed(std::slice::from_ref(&client), &sockets(&[&socket])).unwrap();
        assert_eq!(found.len(), 1);
        assert!(!Arc::ptr_eq(&found[0].0, &client.0));
    }
}
