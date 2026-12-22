//! Keeps a running KiCad in step with library files changed on disk.
//!
//! KiCad's API has no command that writes a symbol or footprint into a library, so the caller
//! writes the file and KiCad 11 is told to load it again. Earlier versions cannot be told: they
//! would go on showing the old library, and could write it back over the new one. The order is
//!
//! 1. [`prepare`] before writing: it refuses when KiCad runs but cannot follow the change, or
//!    has unsaved edits of its own in that library;
//! 2. write the files;
//! 3. [`Prepared::reload`].
//!
//! The API of KiCad 11.0 declares commands that change library tables but does not handle
//! them, so a new library is listed by changing the table file
//! ([`crate::library::put_table_row`]); an open KiCad shows it once the project is opened again.

mod wire;

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use crate::library::LibraryKind;
use wire::{Fields, Message};

/// How long KiCad may take to answer one request.
const TIMEOUT: Duration = Duration::from_secs(5);
/// The first version with library commands.
const LIBRARY_COMMANDS: u64 = 11;

/// Why a library cannot be changed while KiCad runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    /// KiCad runs but its API does not answer.
    NoApi,
    /// This version has no library commands; holds its full version text.
    TooOld(String),
    /// The library has unsaved edits in KiCad; holds the symbol or footprint being edited.
    Unsaved(String),
    /// KiCad refused a request or the connection failed.
    Failed(String),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoApi => f.write_str(
                "KiCad is open but its API does not answer. Close KiCad, or with KiCad 11 turn on \
                 the API server in Preferences > Plugins",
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
            Self::Failed(why) => write!(f, "KiCad did not update the library: {why}"),
        }
    }
}

impl std::error::Error for IpcError {}

impl From<io::Error> for IpcError {
    fn from(e: io::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

/// What [`prepare`] found: the KiCad instances to tell about the change, if any.
#[derive(Debug, Default)]
pub struct Prepared {
    sessions: Vec<Listed>,
}

/// One KiCad instance and the rows of its tables that name the library.
#[derive(Debug)]
struct Listed {
    session: Session,
    kind: LibraryKind,
    /// Nickname and table scope.
    rows: Vec<(String, u64)>,
}

impl Prepared {
    /// Whether a KiCad instance is running.
    pub fn kicad_is_open(&self) -> bool {
        !self.sessions.is_empty()
    }

    /// Whether every running KiCad lists the library, so that [`Prepared::reload`] shows the
    /// change. When not, KiCad has to open the project again to show it.
    pub fn kicad_lists_it(&self) -> bool {
        self.sessions.iter().all(|l| !l.rows.is_empty())
    }

    /// Tells KiCad to load the library again, where it lists it.
    ///
    /// # Errors
    /// When KiCad refuses. The files are already written then.
    pub fn reload(&mut self) -> Result<(), IpcError> {
        for l in &mut self.sessions {
            for (name, scope) in &l.rows {
                let m = Message::default()
                    .number(1, type_number(l.kind))
                    .number(2, *scope)
                    .bytes(3, name);
                l.session.library_command("ReloadLibrary", &m)?;
            }
        }
        Ok(())
    }
}

/// Checks that the library at `path` (a `.kicad_sym` file or `.pretty` directory, which need
/// not exist yet) can be changed now.
///
/// # Errors
/// When KiCad runs and could not follow the change, or has unsaved edits in the library.
pub fn prepare(path: &Path, kind: LibraryKind) -> Result<Prepared, IpcError> {
    let mut sessions = Vec::new();
    for socket in sockets() {
        // A socket left behind by a KiCad that is gone refuses the connection.
        if let Ok(session) = Session::connect(&socket) {
            sessions.push(session);
        }
    }
    if sessions.is_empty() && kicad_runs() {
        return Err(IpcError::NoApi);
    }
    prepare_with(sessions, path, kind)
}

fn prepare_with(
    sessions: Vec<Session>,
    path: &Path,
    kind: LibraryKind,
) -> Result<Prepared, IpcError> {
    let mut out = Prepared::default();
    for mut session in sessions {
        let (major, full) = session.version()?;
        if major < LIBRARY_COMMANDS {
            return Err(IpcError::TooOld(full));
        }
        let mut rows = Vec::new();
        for scope in [GLOBAL, PROJECT] {
            let listed = session.libraries(kind, scope)?;
            let found = listed.into_iter().filter(|(_, uri)| names(uri, path));
            rows.extend(found.map(|(name, _)| (name, scope)));
        }
        if let Some(name) = session.unsaved(kind, &rows)? {
            return Err(IpcError::Unsaved(name));
        }
        out.sessions.push(Listed {
            session,
            kind,
            rows,
        });
    }
    Ok(out)
}

const GLOBAL: u64 = 1;
const PROJECT: u64 = 2;
/// `DMS_MODIFIED`.
const MODIFIED: u64 = 2;

/// `LT_SYMBOL` or `LT_FOOTPRINT`.
fn type_number(kind: LibraryKind) -> u64 {
    match kind {
        LibraryKind::Symbol => 1,
        LibraryKind::Footprint => 2,
    }
}

/// Whether a library table's location `uri` is `path`. KiCad gives locations with variables
/// such as `${KIPRJMOD}` in them, whose values only it knows; then the rest has to match. A
/// wrong match only loads a library again.
fn names(uri: &str, path: &Path) -> bool {
    match uri.rsplit_once('}') {
        Some((_, rest)) => {
            let rest = rest.trim_start_matches(['/', '\\']).replace('\\', "/");
            !rest.is_empty() && path.ends_with(rest)
        }
        None => same(Path::new(uri), path),
    }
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

/// A connection to one KiCad instance.
struct Session {
    requests: mpsc::Sender<(u32, Vec<u8>)>,
    replies: mpsc::Receiver<io::Result<Vec<u8>>>,
    next: u32,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl Session {
    fn connect(socket: &Path) -> io::Result<Self> {
        Self::start(open(socket)?)
    }

    /// Runs the stream on its own thread: named pipes on Windows have no read timeout.
    fn start(mut stream: impl Read + Write + Send + 'static) -> io::Result<Self> {
        let (requests, todo) = mpsc::channel::<(u32, Vec<u8>)>();
        let (done, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("kicad-api".into())
            .spawn(move || {
                let hello = wire::greet(&mut stream).map(|()| Vec::new());
                let failed = hello.is_err();
                if done.send(hello).is_err() || failed {
                    return;
                }
                while let Ok((id, request)) = todo.recv() {
                    let reply = wire::exchange(&mut stream, id, &request);
                    let failed = reply.is_err();
                    if done.send(reply).is_err() || failed {
                        return;
                    }
                }
            })?;
        let session = Self {
            requests,
            replies,
            next: 1,
        };
        session.wait()?;
        Ok(session)
    }

    fn wait(&self) -> io::Result<Vec<u8>> {
        self.replies
            .recv_timeout(TIMEOUT)
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "KiCad does not answer"))?
    }

    /// Sends `command` of `kiapi.common.commands`; returns the reply message's fields, or
    /// `None` when no editor in this instance handles the command.
    fn call(&mut self, command: &str, body: &Message) -> Result<Option<Vec<u8>>, IpcError> {
        let any = Message::default()
            .bytes(
                1,
                format!("type.googleapis.com/kiapi.common.commands.{command}"),
            )
            .bytes(2, &body.0);
        let header = Message::default().bytes(2, "kicad-tools");
        let request = Message::default().bytes(1, header.0).bytes(2, any.0);
        self.next = self.next.wrapping_add(1);
        self.requests
            .send((self.next, request.0))
            .map_err(|_| IpcError::Failed("the connection closed".into()))?;
        let reply = self.wait()?;
        let reply = Fields(&reply);
        let status = reply.message(2);
        match status.number(1) {
            1 => Ok(Some(reply.message(3).message(2).0.to_vec())),
            // AS_UNHANDLED and AS_UNIMPLEMENTED.
            5 | 8 => Ok(None),
            code => {
                let text = status.text(2);
                Err(IpcError::Failed(if text.is_empty() {
                    format!("status {code}")
                } else {
                    text
                }))
            }
        }
    }

    /// Major version and full version text.
    fn version(&mut self) -> Result<(u64, String), IpcError> {
        let reply = self.call("GetVersion", &Message::default())?;
        let reply = reply.ok_or(IpcError::NoApi)?;
        let v = Fields(&reply).message(1);
        Ok((
            v.number(1),
            format!("{}.{}.{}", v.number(1), v.number(2), v.number(3)),
        ))
    }

    /// Nickname and location of the libraries in a table. Empty when no editor that uses such
    /// libraries is open: then nothing in KiCad shows them.
    fn libraries(
        &mut self,
        kind: LibraryKind,
        scope: u64,
    ) -> Result<Vec<(String, String)>, IpcError> {
        let m = Message::default()
            .number(1, type_number(kind))
            .number(2, scope);
        let reply = self.call("GetLibraryStatuses", &m)?.unwrap_or_default();
        Ok(Fields(&reply)
            .all(1)
            .map(|library| {
                let entry = Fields(library).message(1);
                (entry.text(1), entry.text(2))
            })
            .collect())
    }

    /// The item of one of these libraries that is open in its editor with unsaved changes.
    fn unsaved(
        &mut self,
        kind: LibraryKind,
        rows: &[(String, u64)],
    ) -> Result<Option<String>, IpcError> {
        let document_type = match kind {
            LibraryKind::Symbol => 2,
            LibraryKind::Footprint => 4,
        };
        let m = Message::default().number(1, document_type);
        let open = self.call("GetOpenDocuments", &m)?.unwrap_or_default();
        for document in Fields(&open).all(1) {
            let id = Fields(document).message(2);
            let library = id.text(1);
            if !rows.iter().any(|(name, _)| *name == library) {
                continue;
            }
            let m = Message::default().bytes(1, document);
            let state = self.call("GetDocumentModifiedState", &m)?;
            if state.is_some_and(|s| Fields(&s).number(1) == MODIFIED) {
                return Ok(Some(id.text(2)));
            }
        }
        Ok(None)
    }

    /// Sends a command answered by a `LibraryCommandStatus`.
    fn library_command(&mut self, command: &str, m: &Message) -> Result<(), IpcError> {
        let reply = self.call(command, m)?;
        let reply = reply.ok_or_else(|| IpcError::Failed(format!("{command} is not handled")))?;
        let reply = Fields(&reply);
        if reply.number(1) == 1 {
            return Ok(());
        }
        let text = reply.text(2);
        Err(IpcError::Failed(if text.is_empty() {
            format!("{command} failed")
        } else {
            text
        }))
    }
}

/// The API sockets of the KiCad instances of this user, running or not.
fn sockets() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path) = std::env::var_os("KICAD_API_SOCKET") {
        let path = PathBuf::from(path);
        let path = path
            .to_str()
            .and_then(|p| p.strip_prefix("ipc://"))
            .map_or(path.clone(), PathBuf::from);
        return vec![path];
    }
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/tmp/kicad"));
    } else {
        dirs.push(std::env::temp_dir().join("kicad"));
    }
    if cfg!(target_os = "linux")
        && let Some(home) = std::env::var_os("HOME")
    {
        // The Flatpak build has its own temporary directory.
        dirs.push(Path::new(&home).join(".var/app/org.kicad.KiCad/cache/tmp/kicad"));
    }
    if cfg!(windows) {
        return windows_pipes(&dirs[0]);
    }
    let mut out = Vec::new();
    for dir in dirs {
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

/// Named pipes carry the socket's path in their name.
fn windows_pipes(dir: &Path) -> Vec<PathBuf> {
    let prefix = dir.to_string_lossy().to_lowercase();
    let Ok(entries) = std::fs::read_dir(r"\\.\pipe\") else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let p = p.to_string_lossy().to_lowercase();
            p.contains(&prefix) && is_api_socket(p.rsplit(['\\', '/']).next().unwrap_or_default())
        })
        .collect()
}

#[cfg(unix)]
fn open(socket: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    Ok(stream)
}

#[cfg(not(unix))]
fn open(socket: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(socket)
}

/// Programs of KiCad that open libraries.
const PROGRAMS: [&str; 3] = ["kicad", "eeschema", "pcbnew"];

/// Whether a KiCad program is running, with or without its API.
fn kicad_runs() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir("/proc").is_ok_and(|entries| {
            entries.flatten().any(|e| {
                std::fs::read_to_string(e.path().join("comm"))
                    .is_ok_and(|name| PROGRAMS.contains(&name.trim()))
            })
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        process_list().is_some_and(|list| {
            list.lines().any(|line| {
                let name = line.trim_start_matches('"').split('"').next();
                let name = name.unwrap_or_default().trim().to_lowercase();
                let name = name.rsplit('/').next().unwrap_or_default();
                PROGRAMS.contains(&name.trim_end_matches(".exe"))
            })
        })
    }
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
        c.args(["-axo", "comm="]);
        c
    };
    let out = command.output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// A stand-in for KiCad: answers each command with `reply(name, body)` as `(status,
    /// message)` and reports the commands it got.
    fn kicad(
        reply: impl Fn(&str, Fields) -> (u64, Message) + Send + 'static,
    ) -> (Session, mpsc::Receiver<String>) {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        let (log, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let mut hello = [0; 8];
            theirs.read_exact(&mut hello).unwrap();
            assert_eq!(hello, *b"\0SP\0\0\x30\0\0");
            theirs.write_all(b"\0SP\0\0\x31\0\0").unwrap();
            let mut head = [0; 9];
            while theirs.read_exact(&mut head).is_ok() {
                let len = u64::from_be_bytes(head[1..].try_into().unwrap());
                let mut body = vec![0; len as usize];
                theirs.read_exact(&mut body).unwrap();
                let any = Fields(&body[4..]).message(2);
                let url = any.text(1);
                let name = url.rsplit('.').next().unwrap();
                let (status, m) = reply(name, any.message(2));
                let _ = log.send(name.to_owned());
                let reply = Message::default()
                    .bytes(2, Message::default().number(1, status).0)
                    .bytes(3, Message::default().bytes(1, "x/y").bytes(2, m.0).0);
                let mut out = vec![1];
                out.extend_from_slice(&(reply.0.len() as u64 + 4).to_be_bytes());
                out.extend_from_slice(&body[..4]);
                out.extend_from_slice(&reply.0);
                theirs.write_all(&out).unwrap();
            }
        });
        (Session::start(ours).unwrap(), seen)
    }

    fn version(major: u64) -> Message {
        Message::default().bytes(1, Message::default().number(1, major).0)
    }

    /// KiCad 11 with `/p/Parts.kicad_sym` in its project table and one of its symbols open.
    fn eleven(modified: bool) -> impl Fn(&str, Fields) -> (u64, Message) + Send + 'static {
        move |name, body| {
            let m = Message::default();
            match name {
                "GetVersion" => (1, version(11)),
                "GetLibraryStatuses" if body.number(2) == PROJECT => {
                    let row = Message::default()
                        .bytes(1, "Parts")
                        .bytes(2, "${KIPRJMOD}/Parts.kicad_sym");
                    (1, m.bytes(1, Message::default().bytes(1, row.0).0))
                }
                "GetLibraryStatuses" => (1, m),
                "GetOpenDocuments" => {
                    let id = Message::default().bytes(1, "Parts").bytes(2, "OPAMP");
                    (
                        1,
                        m.bytes(1, Message::default().number(1, 2).bytes(2, id.0).0),
                    )
                }
                "GetDocumentModifiedState" => (1, m.number(1, 1 + u64::from(modified))),
                "ReloadLibrary" => {
                    assert_eq!((body.number(1), body.number(2)), (1, PROJECT));
                    assert_eq!(body.text(3), "Parts");
                    (1, m.number(1, 1))
                }
                _ => (5, m),
            }
        }
    }

    #[test]
    fn reloads_a_listed_library() {
        let (session, seen) = kicad(eleven(false));
        let path = Path::new("/p/Parts.kicad_sym");
        let mut p = prepare_with(vec![session], path, LibraryKind::Symbol).unwrap();
        assert!(p.kicad_is_open() && p.kicad_lists_it());
        p.reload().unwrap();
        assert_eq!(seen.try_iter().last().as_deref(), Some("ReloadLibrary"));
    }

    #[test]
    fn leaves_libraries_kicad_does_not_list() {
        let (session, seen) = kicad(eleven(false));
        let path = Path::new("/p/New.kicad_sym");
        let mut p = prepare_with(vec![session], path, LibraryKind::Symbol).unwrap();
        assert!(!p.kicad_lists_it());
        p.reload().unwrap();
        assert!(!seen.try_iter().any(|c| c == "ReloadLibrary"));
    }

    #[test]
    fn locations_match_with_and_without_variables() {
        let path = Path::new("/p/lib/Parts.kicad_sym");
        assert!(names("${KIPRJMOD}/lib/Parts.kicad_sym", path));
        assert!(names("/p/lib/Parts.kicad_sym", path));
        assert!(!names("${KIPRJMOD}/lib/OtherParts.kicad_sym", path));
        assert!(!names("${KIPRJMOD}", path));
    }

    #[test]
    fn refuses_unsaved_edits_and_old_versions() {
        let path = Path::new("/p/Parts.kicad_sym");
        let (session, _) = kicad(eleven(true));
        let e = prepare_with(vec![session], path, LibraryKind::Symbol).unwrap_err();
        assert_eq!(e, IpcError::Unsaved("OPAMP".into()));
        let (session, _) = kicad(|_, _| (1, version(10)));
        let e = prepare_with(vec![session], path, LibraryKind::Symbol).unwrap_err();
        assert_eq!(e, IpcError::TooOld("10.0.0".into()));
    }
}
