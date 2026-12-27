//! A KiCad without a window, for files no editor has open.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, BufRead as _, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use super::client::{deadline, is_over};
use super::{ApiError, Client, Options};
use crate::install::{Environment, Program, hide_window};
use crate::paths::without_prefix;

/// How many of the last lines that KiCad wrote go into an error.
const LAST_LINES: usize = 10;
/// The most bytes of one of these lines.
const LONGEST_LINE: u64 = 1000;
/// How long to wait for these lines after KiCad ended. A program it started can hold the pipe open.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// How [`Server::start_with`] works.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// How the server's client is connected.
    pub client: Options,
    /// How long KiCad may take to start and to load the file. Default one minute.
    pub wait: Duration,
    /// Variables for this KiCad alone, beside those of this program, such as `KICAD_CONFIG_HOME` or the folders of
    /// libraries.
    pub environment: Vec<(OsString, OsString)>,
    /// The folder for the socket, made when it is not there. Its path has to be short: a socket's has 107 characters
    /// on Linux at most. By default each server gets a new one in the system's temporary folder that only this
    /// user can read, and that is gone with the server.
    pub folder: Option<PathBuf>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            client: Options::default(),
            wait: Duration::from_mins(1),
            environment: Vec::new(),
            folder: None,
        }
    }
}

/// The bytes that the name of a pipe can have. KiCad 10.99 makes none for a longer one and says nothing.
#[cfg(any(windows, test))]
const LONGEST_PIPE: usize = 127;

/// Whether KiCad can listen at `socket`. No waiting helps when its path is too long.
fn check_length(socket: &Path) -> Result<(), String> {
    #[cfg(unix)]
    std::os::unix::net::SocketAddr::from_pathname(socket)
        .map_err(|e| format!("{}: {e}", socket.display()))?;
    #[cfg(windows)]
    if socket.to_string_lossy().len() > LONGEST_PIPE {
        return Err(format!(
            "{}: KiCad takes no path longer than {LONGEST_PIPE} characters here. Set TEMP to a shorter folder",
            socket.display()
        ));
    }
    Ok(())
}

/// Where a server listens. What was made for it is gone with this value.
#[derive(Debug)]
struct Place {
    socket: PathBuf,
    /// The folder that was made for this server alone.
    own: Option<PathBuf>,
}

impl Place {
    fn new(folder: Option<&Path>) -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let number = || {
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            format!("{}-{count}", std::process::id())
        };
        if let Some(folder) = folder {
            std::fs::create_dir_all(folder).map_err(|e| ApiError::io(folder, &e))?;
            return Ok(Self {
                socket: folder.join(format!("api-{}.sock", number())),
                own: None,
            });
        }
        // Not in the folder of the editors' sockets, where `prepare` and other programs look for them. One that all
        // users share would be closed to all but the first.
        loop {
            let folder = std::env::temp_dir().join(format!("kicad-tools-api-{}", number()));
            match private_folder(&folder) {
                Ok(()) => {
                    return Ok(Self {
                        socket: folder.join("api.sock"),
                        own: Some(folder),
                    });
                }
                // An earlier program with the same number left it.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(ApiError::io(&folder, &e)),
            }
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
        if let Some(folder) = &self.own {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// Makes a folder that other users cannot read.
fn private_folder(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(folder)
    }
    // The temporary folder of Windows is the user's own.
    #[cfg(not(unix))]
    std::fs::create_dir(folder)
}

/// The last lines a program writes, read on a thread of its own so that the program never waits for a reader.
struct LastLines {
    lines: Arc<Mutex<VecDeque<String>>>,
    /// Closed when there will be no more.
    end: mpsc::Receiver<()>,
}

impl LastLines {
    fn of(pipe: impl Read + Send + 'static) -> io::Result<Self> {
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        let (open, end) = mpsc::channel::<()>();
        let kept = lines.clone();
        let thread = std::thread::Builder::new().name("kicad-errors".into());
        thread.spawn(move || {
            let mut pipe = BufReader::new(pipe);
            let mut line = Vec::new();
            while matches!((&mut pipe).take(LONGEST_LINE).read_until(b'\n', &mut line), Ok(n) if n > 0) {
                let text = String::from_utf8_lossy(&line).trim().to_owned();
                line.clear();
                if text.is_empty() {
                    continue;
                }
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                if kept.len() == LAST_LINES {
                    kept.pop_front();
                }
                kept.push_back(text);
            }
            drop(open);
        })?;
        Ok(Self { lines, end })
    }

    /// `why`, and what the program, which has ended, wrote at last.
    fn after(&self, why: String) -> String {
        // It never gets a message: the end of the thread or of the time is what counts.
        let _ = self.end.recv_timeout(LAST_WORDS);
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.is_empty() {
            return why;
        }
        format!("{why}: {}", Vec::from(lines.clone()).join("\n"))
    }
}

/// A process that ends with this value.
#[derive(Debug)]
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A `kicad-cli api-server` of this program. It stops when this value goes.
#[derive(Debug)]
pub struct Server {
    client: Client,
    // KiCad ends before its socket goes.
    _process: Process,
    _place: Place,
}

impl Server {
    /// [`Server::start_with`] with the default options: KiCad has a minute to start.
    ///
    /// # Errors
    /// As [`Server::start_with`].
    pub fn start(cli: &Path, file: Option<&Path>) -> Result<Self, ApiError> {
        Self::start_with(cli, file, &ServerOptions::default())
    }

    /// Starts KiCad with `file`, a project, board or schematic, or with nothing open. `cli` is a
    /// `kicad-cli` of version 11 or later; see [`find_cli`].
    ///
    /// # Errors
    /// [`ApiError::TooOld`] when `cli` is older than KiCad 11. [`ApiError::NotRunning`] when it does not
    /// start or does not answer in time, with the last lines it wrote. [`ApiError::Io`] when there is no place for its
    /// socket.
    pub fn start_with(
        cli: &Path,
        file: Option<&Path>,
        options: &ServerOptions,
    ) -> Result<Self, ApiError> {
        let failed = |why: String| ApiError::NotRunning(why);
        let place = Place::new(options.folder.as_deref())?;
        check_length(&place.socket).map_err(failed)?;
        let mut command = Command::new(cli);
        command.arg("api-server").arg("--socket").arg(&place.socket);
        if let Some(file) = file {
            match file.to_str() {
                Some(text) => command.arg(&*without_prefix(text)),
                None => command.arg(file),
            };
        }
        let environment = options
            .environment
            .iter()
            .map(|(name, value)| (name, value));
        command.envs(environment);
        hide_window(&mut command);
        let mut process = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map(Process)
            .map_err(|e| failed(format!("{} does not start: {e}", cli.display())))?;
        let errors = process.0.stderr.take().map(LastLines::of);
        let errors = errors.transpose().map_err(|e| failed(e.to_string()))?;
        let end = deadline(options.wait);
        loop {
            let why = match Client::open(&place.socket, options.client.clone()) {
                Ok(client) => {
                    return Ok(Self {
                        client,
                        _process: process,
                        _place: place,
                    });
                }
                Err(e @ ApiError::TooOld { .. }) => return Err(e),
                Err(e) => e,
            };
            let ended = process.0.try_wait().ok().flatten();
            if ended.is_none() && !is_over(end) {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            drop(process);
            let why = match ended {
                Some(status) => format!("kicad-cli api-server ended with {status}"),
                None => format!("kicad-cli api-server: {why}"),
            };
            return Err(failed(match errors {
                Some(errors) => errors.after(why),
                None => why,
            }));
        }
    }

    /// The connection to it.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

/// Finds the newest `kicad-cli` on the search path and in KiCad's usual folders. The first one on the
/// path counts where the folders do not tell the version, as on Linux. [`crate::install`] finds the other
/// programs too.
pub fn find_cli() -> Option<PathBuf> {
    Environment::current().program(Program::Cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-LIVE-1.4
    #[test]
    fn a_path_too_long_for_kicad_is_an_error_at_once() {
        let path = |length: usize| PathBuf::from("a".repeat(length));
        assert_eq!(check_length(&path(90)), Ok(()));
        let why = check_length(&path(LONGEST_PIPE + 1)).unwrap_err();
        assert!(why.starts_with("aaa"), "{why}");
        #[cfg(windows)]
        assert_eq!(check_length(&path(LONGEST_PIPE)), Ok(()));
    }

    #[test]
    fn only_the_last_lines_are_kept() {
        let text: Vec<_> = (0..30).map(|n| format!("line {n}\n\n")).collect();
        let lines = LastLines::of(io::Cursor::new(text.concat())).unwrap();
        let said = lines.after("ended".into());
        assert!(said.starts_with("ended: line 20\nline 21\n"), "{said}");
        assert!(said.ends_with("line 29"), "{said}");
        let silent = LastLines::of(io::empty()).unwrap();
        assert_eq!(silent.after("ended".into()), "ended");
    }

    #[cfg(unix)]
    mod with_scripts {
        use std::fs;
        use std::os::unix::fs::PermissionsExt as _;

        use super::super::*;

        /// A program in place of `kicad-cli`, in a folder of its own.
        struct Cli(PathBuf);

        impl Cli {
            fn new(name: &str, text: &str) -> Self {
                let name = format!("kt-server-{}-{name}", std::process::id());
                let folder = std::env::temp_dir().join(name);
                fs::create_dir_all(&folder).unwrap();
                let cli = folder.join("cli");
                fs::write(&cli, format!("#!/bin/sh\n{text}\n")).unwrap();
                fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
                Self(folder)
            }

            fn fails(&self, options: &ServerOptions) -> String {
                // A process that another test starts just then can hold a script open for writing.
                for _ in 0..100 {
                    match Server::start_with(&self.0.join("cli"), None, options) {
                        Err(e) if e.to_string().contains("Text file busy") => {}
                        done => return done.map(drop).unwrap_err().to_string(),
                    }
                }
                panic!("the script stays busy")
            }
        }

        impl Drop for Cli {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        /// KT-LIVE-1.7
        #[test]
        fn a_server_that_ends_says_what_it_wrote() {
            let cli = Cli::new("dies", "echo starting >&2; echo no display >&2; exit 1");
            let why = cli.fails(&ServerOptions::default());
            assert!(
                why.contains("exit status: 1: starting\nno display"),
                "{why}"
            );
        }

        /// KT-LIVE-1.7
        #[test]
        fn a_server_gets_its_own_variables_folder_and_time() {
            let cli = Cli::new("waits", "echo \"$KICAD_CONFIG_HOME|$3\" >&2; exec sleep 20");
            let folder = cli.0.join("sockets");
            let options = ServerOptions {
                wait: Duration::from_millis(1500),
                environment: vec![("KICAD_CONFIG_HOME".into(), "/config".into())],
                folder: Some(folder.clone()),
                ..ServerOptions::default()
            };
            let why = cli.fails(&options);
            let said = format!("/config|{}", folder.display());
            assert!(why.contains(&said), "{why}");
        }

        /// KT-LIVE-1.4
        #[test]
        fn each_server_has_a_folder_that_only_its_user_reads() {
            let (a, b) = (Place::new(None).unwrap(), Place::new(None).unwrap());
            let folders = [&a, &b].map(|p| p.socket.parent().unwrap().to_owned());
            assert_ne!(folders[0], folders[1]);
            let mode = fs::metadata(&folders[0]).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            drop((a, b));
            assert!(folders.iter().all(|f| !f.exists()));
        }
    }
}
