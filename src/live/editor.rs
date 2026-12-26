//! Opening a design in KiCad's own editor, so that the API can work on it.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

use super::client::{deadline, is_over};
use super::{ApiError, Client, Document, Options};
use crate::install::{Environment, Program, cli_version, reap, start};
use crate::paths::without_prefix;

/// How often a starting editor is asked.
const PAUSE: Duration = Duration::from_millis(250);
/// How long a KiCad may take to answer when all are asked for their documents.
const PROBE: Duration = Duration::from_secs(1);

/// An editor of KiCad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Editor {
    /// For a `.kicad_pcb`.
    Board,
    /// For the root `.kicad_sch` of a project.
    Schematic,
}

impl Editor {
    fn program(self) -> Program {
        match self {
            Self::Board => Program::Board,
            Self::Schematic => Program::Schematic,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Board => "DOCTYPE_PCB",
            Self::Schematic => "DOCTYPE_SCHEMATIC",
        }
    }
}

/// How [`open`] works.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// How long to wait until a started editor has the file open and answers. Default 30 seconds.
    pub wait: Duration,
    /// How the returned document is connected.
    pub client: Options,
    /// Where KiCad is looked for.
    pub environment: Environment,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            wait: Duration::from_secs(30),
            client: Options::default(),
            environment: Environment::current(),
        }
    }
}

/// A design that is open in an editor.
#[derive(Debug, Clone)]
pub struct Opened {
    /// The document, with a connection to its KiCad.
    pub document: Document,
    /// Whether the editor was started for it. Otherwise it was open already.
    pub launched: bool,
}

/// Why a design could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenError {
    /// The file cannot be read; holds the reason.
    File(String),
    /// KiCad's lock file is beside the design, but no KiCad with its API on has it open.
    Locked,
    /// An editor of this kind has another design open; its file, when KiCad tells it.
    OtherDesign(Option<PathBuf>),
    /// No KiCad with this editor was found.
    NotInstalled,
    /// The installed KiCad, of the given version, is older than 11.
    TooOld(String),
    /// The editor did not start, or ended at once; holds the reason.
    Failed(String),
    /// The editor started, but its API did not name the file in this time. A dialog may be open, or the
    /// API may be off.
    NoAnswer(Duration),
    /// A running KiCad refused or gave no answer. Nothing was started.
    Api(ApiError),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(why) => write!(f, "the design cannot be opened: {why}"),
            Self::Locked => f.write_str(
                "KiCad has locked this file, and its API does not answer. Turn it on in Preferences > \
                 Plugins of the open editor",
            ),
            Self::OtherDesign(Some(path)) => {
                write!(f, "{} is open in that editor: close it first", path.display())
            }
            Self::OtherDesign(None) => {
                f.write_str("another design is open in that editor: close it first")
            }
            Self::NotInstalled => f.write_str("KiCad was not found"),
            Self::TooOld(version) => {
                write!(f, "KiCad {version} is installed, and KiCad 11 is needed")
            }
            Self::Failed(why) => write!(f, "KiCad did not start: {why}"),
            Self::NoAnswer(time) => write!(
                f,
                "KiCad started, but its API did not name the file in {} seconds. Look for a dialog, and turn \
                 the API on in Preferences > Plugins",
                time.as_secs()
            ),
            Self::Api(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

/// The document of `file` in one of these instances of KiCad. `None` when none has a design of that kind open.
///
/// # Errors
/// [`OpenError::OtherDesign`] when one has another design open, or the same board is open twice: which one
/// a command would reach is then not certain. [`OpenError::Api`] when one is busy or gives no answer. A KiCad
/// that was closed is left out.
pub fn find(
    clients: &[Client],
    editor: Editor,
    file: &Path,
) -> Result<Option<Document>, OpenError> {
    let file = real(file)?;
    let mut found = None;
    for client in clients {
        let documents = match client.documents(editor.kind()) {
            Err(ApiError::NotRunning(_)) => continue,
            other => other.map_err(OpenError::Api)?,
        };
        for document in documents {
            let path = document.path();
            let same = path.as_deref().and_then(|p| p.canonicalize().ok()) == Some(file.clone());
            // A schematic can be listed once for each of its sheets.
            if !same || (found.is_some() && editor == Editor::Board) {
                return Err(OpenError::OtherDesign(path));
            }
            found = Some(document);
        }
    }
    Ok(found)
}

/// Opens `file` in its editor and waits until KiCad's API names it. One that is open already is used as it
/// is. The editor goes on when this program ends; nothing is saved or closed.
///
/// Two calls at one time may start two editors: make them one after the other. A
/// [`Toolbox`](super::tools::Toolbox) made before sees the new editor after
/// [`refresh`](super::tools::Toolbox::refresh).
///
/// # Errors
/// See [`OpenError`].
///
/// # Examples
///
/// ```no_run
/// use kicad_tools::live::{Editor, OpenOptions, open_in_editor};
///
/// let opened = open_in_editor(Editor::Board, "demo.kicad_pcb".as_ref(), &OpenOptions::default())?;
/// println!("open in {}", opened.document.client().socket().display());
/// # Ok::<(), kicad_tools::live::OpenError>(())
/// ```
pub fn open(editor: Editor, file: &Path, options: &OpenOptions) -> Result<Opened, OpenError> {
    let probe = Options {
        timeout: PROBE,
        busy_wait: Duration::ZERO,
        ..options.client.clone()
    };
    open_among(editor, file, options, &|| Client::connect_all(&probe))
}

/// [`open`] with the instances of KiCad that `running` gives.
fn open_among(
    editor: Editor,
    file: &Path,
    options: &OpenOptions,
    running: &dyn Fn() -> Vec<Client>,
) -> Result<Opened, OpenError> {
    let file = real(file)?;
    let clients = running();
    if let Some(document) = find(&clients, editor, &file)? {
        return connected(&document, options, false);
    }
    if lock_of(&file).try_exists().map_err(|e| failed(&e))? {
        return Err(OpenError::Locked);
    }
    let program = program(editor, &options.environment)?;
    let marker = marked(&crate::ipc::sockets()).map_err(|e| failed(&e))?;
    let mut process = start(&program, &file).map_err(|e| failed(&e))?;
    let document = wait(editor, &file, options.wait, &mut process, running);
    drop(marker);
    reap(process);
    connected(&document?, options, true)
}

/// The document with the caller's own way to connect.
fn connected(
    document: &Document,
    options: &OpenOptions,
    launched: bool,
) -> Result<Opened, OpenError> {
    let client = Client::open(document.client().socket(), options.client.clone());
    Ok(Opened {
        document: Document::new(client.map_err(OpenError::Api)?, document.spec().clone()),
        launched,
    })
}

fn wait(
    editor: Editor,
    file: &Path,
    limit: Duration,
    process: &mut Child,
    running: &dyn Fn() -> Vec<Client>,
) -> Result<Document, OpenError> {
    let end = deadline(limit);
    loop {
        match find(&running(), editor, file) {
            Ok(Some(document)) => return Ok(document),
            // It is still loading. Asking for the documents changes nothing, so it may be asked again.
            Ok(None) | Err(OpenError::Api(_)) => {}
            Err(e) => return Err(e),
        }
        if let Some(status) = process.try_wait().map_err(|e| failed(&e))? {
            return Err(OpenError::Failed(format!("the editor ended with {status}")));
        }
        if is_over(end) {
            return Err(OpenError::NoAnswer(limit));
        }
        std::thread::sleep(PAUSE);
    }
}

/// The editor of the newest KiCad that has it, when that is at least version 11.
fn program(editor: Editor, environment: &Environment) -> Result<PathBuf, OpenError> {
    let installs = environment.installs();
    let mut found = installs.iter();
    let found = found.find_map(|i| Some((i, i.program(editor.program())?)));
    let (install, program) = found.ok_or(OpenError::NotInstalled)?;
    // Without it the version cannot be asked for. A KiCad that is too old then has no API to answer.
    if let Some(cli) = install.program(Program::Cli) {
        let version = cli_version(&cli).map_err(|e| failed(&e))?;
        let major = version
            .split('.')
            .next()
            .and_then(|n| n.parse::<u32>().ok());
        if major.is_none_or(|major| major < 11) {
            return Err(OpenError::TooOld(version));
        }
    }
    Ok(program)
}

/// The file KiCad makes beside a design that it has open.
fn lock_of(file: &Path) -> PathBuf {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    file.with_file_name(format!("~{name}.lck"))
}

fn real(file: &Path) -> Result<PathBuf, OpenError> {
    let found = file.canonicalize();
    found.map_err(|e| {
        let name = file.to_string_lossy();
        OpenError::File(format!("{}: {e}", without_prefix(&name)))
    })
}

fn failed(e: &io::Error) -> OpenError {
    OpenError::Failed(e.to_string())
}

/// The name of the socket of the first KiCad.
const FIRST: &str = "api.sock";

/// On Windows, a file that tells a starting KiCad that the first name for its pipe is taken. KiCad looks for
/// a file of that name to decide whether it needs one of its own, and a pipe leaves none (KiCad issue 23994).
/// It is gone with the value. The pipes that are there count, not the clients that answer: a KiCad that is busy has
/// its pipe all the same.
fn marked(sockets: &[PathBuf]) -> io::Result<Option<File>> {
    if !cfg!(windows) || !sockets.iter().any(|s| s.ends_with(FIRST)) {
        return Ok(None);
    }
    marker(&std::env::temp_dir().join("kicad").join(FIRST))
}

/// A new file that Windows deletes when it is closed. `None` when there is one, which is left alone.
fn marker(path: &Path) -> io::Result<Option<File>> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    match options.open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// KT-LIVE-11.4
    #[test]
    fn the_marker_goes_and_leaves_an_existing_file_alone() {
        let name = format!("kicad-tools-marker-{}.sock", std::process::id());
        let file = std::env::temp_dir().join(name);
        let held = marker(&file).unwrap();
        assert!(held.is_some() && file.is_file());
        drop(held);
        assert!(!file.exists());
        std::fs::write(&file, "existing").unwrap();
        assert!(marker(&file).unwrap().is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "existing");
        std::fs::remove_file(&file).unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::super::client::tests::{Answer, Socket, kicad, version};
    use super::super::proto::Message;
    use super::*;
    use crate::install::System;

    /// A folder with a design and with stand-ins for KiCad's programs.
    struct Desk {
        folder: PathBuf,
        file: PathBuf,
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    impl Desk {
        /// `editor` is what the board editor does as a shell script. It first notes what it was given.
        fn new(cli: &str, editor: &str) -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("kicad-tools-editor-{}-{count}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            fs::create_dir_all(folder.join("bin")).unwrap();
            let file = folder.join("a.kicad_pcb");
            fs::write(&file, "").unwrap();
            let desk = Self { folder, file };
            let started = desk.started();
            let note = format!("echo \"$1\" > \"{}\"", started.display());
            for (name, text) in [("kicad-cli", cli), ("pcbnew", &format!("{note}\n{editor}"))] {
                let path = desk.folder.join("bin").join(name);
                fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            desk
        }

        fn started(&self) -> PathBuf {
            self.folder.join("started")
        }

        fn options(&self) -> OpenOptions {
            let path = [("PATH", self.folder.join("bin"))];
            OpenOptions {
                wait: Duration::from_secs(20),
                client: Options::default(),
                environment: Environment::new(System::Linux, &self.folder, path),
            }
        }

        fn open(&self, running: &dyn Fn() -> Vec<Client>) -> Result<Opened, OpenError> {
            // A process that another test starts just then can hold a script open for writing.
            for _ in 0..100 {
                match open_among(Editor::Board, &self.file, &self.options(), running) {
                    Err(OpenError::Failed(why)) if why.contains("Text file busy") => {}
                    done => return done,
                }
            }
            open_among(Editor::Board, &self.file, &self.options(), running)
        }

        /// A KiCad with the board `name` of this folder open.
        fn kicad(&self, name: &'static str) -> (Client, Socket) {
            let folder = self.folder.to_str().unwrap().to_owned();
            let (client, _, socket) = kicad(move |command| {
                if command.kind() == "GetVersion" {
                    return version(11);
                }
                let document = Message::new("common.types.DocumentSpecifier")
                    .with("type", "DOCTYPE_PCB")
                    .with("project.path", folder.as_str())
                    .with("board_filename", name);
                let reply = Message::new("common.commands.GetOpenDocumentsResponse");
                Answer::Reply("AS_OK", reply.with_all("documents", [document]))
            });
            (client.unwrap(), socket)
        }
    }

    const NEW: &str = "echo 11.0.1";

    /// KT-LIVE-11.1
    #[test]
    fn an_open_design_is_used_and_nothing_starts() {
        let desk = Desk::new(NEW, "exit 1");
        let (client, _socket) = desk.kicad("a.kicad_pcb");
        let opened = desk.open(&|| vec![client.clone()]).unwrap();
        assert!(!opened.launched && !desk.started().exists());
        let file = opened.document.path().unwrap();
        assert_eq!(
            file.canonicalize().unwrap(),
            desk.file.canonicalize().unwrap()
        );

        let twice = find(&[client.clone(), client], Editor::Board, &desk.file);
        assert!(matches!(twice, Err(OpenError::OtherDesign(_))));
        let gone = find(&[], Editor::Board, &desk.folder.join("gone.kicad_pcb"));
        assert!(matches!(gone, Err(OpenError::File(_))));
    }

    /// KT-LIVE-11.1
    #[test]
    fn another_design_or_a_lock_is_not_touched() {
        let desk = Desk::new(NEW, "exit 1");
        let (client, _socket) = desk.kicad("b.kicad_pcb");
        let other = desk.open(&|| vec![client.clone()]).unwrap_err();
        let path = desk.folder.join("b.kicad_pcb");
        assert_eq!(other, OpenError::OtherDesign(Some(path)));
        fs::write(desk.folder.join("~a.kicad_pcb.lck"), "").unwrap();
        assert_eq!(desk.open(&Vec::new).unwrap_err(), OpenError::Locked);
        assert!(!desk.started().exists());
    }

    /// KT-LIVE-11.2, KT-LIVE-12.3
    #[test]
    fn an_editor_is_started_and_waited_for() {
        let desk = Desk::new(NEW, "exec sleep 5");
        let (client, _socket) = desk.kicad("a.kicad_pcb");
        let (busy, _, _busy_socket) = kicad(|command| match command.kind() {
            "GetVersion" => version(11),
            _ => Answer::Reply("AS_INTERNAL", Message::new("google.protobuf.Empty")),
        });
        let busy = busy.unwrap();
        // It answers only after it was started, and is not ready at first.
        let asked = std::cell::Cell::new(0);
        let running = || {
            if !desk.started().exists() {
                return Vec::new();
            }
            asked.set(asked.get() + 1);
            vec![if asked.get() == 1 {
                busy.clone()
            } else {
                client.clone()
            }]
        };
        let opened = desk.open(&running).unwrap();
        assert!(opened.launched);
        assert_eq!(asked.get(), 2);
        let given = fs::read_to_string(desk.started()).unwrap();
        assert_eq!(Path::new(given.trim()), desk.file.canonicalize().unwrap());
    }

    /// KT-LIVE-11.3
    #[test]
    fn an_editor_that_ends_or_says_nothing_is_told_apart() {
        let desk = Desk::new(NEW, "exit 3");
        let ended = desk.open(&Vec::new).unwrap_err();
        assert!(
            matches!(&ended, OpenError::Failed(why) if why.contains('3')),
            "{ended:?}"
        );
        let silent = Desk::new(NEW, "exec sleep 5");
        let mut options = silent.options();
        options.wait = Duration::from_millis(1);
        let mut found = open_among(Editor::Board, &silent.file, &options, &Vec::new);
        for _ in 0..100 {
            if !matches!(&found, Err(OpenError::Failed(why)) if why.contains("busy")) {
                break;
            }
            found = open_among(Editor::Board, &silent.file, &options, &Vec::new);
        }
        assert_eq!(found.unwrap_err(), OpenError::NoAnswer(options.wait));
    }

    /// KT-LIVE-11.2
    #[test]
    fn an_old_or_absent_kicad_is_named() {
        let old = Desk::new("echo 10.0.4", "exit 1");
        assert_eq!(
            old.open(&Vec::new).unwrap_err(),
            OpenError::TooOld("10.0.4".into())
        );
        assert!(!old.started().exists());
        fs::remove_dir_all(old.folder.join("bin")).unwrap();
        assert_eq!(old.open(&Vec::new).unwrap_err(), OpenError::NotInstalled);
    }
}
