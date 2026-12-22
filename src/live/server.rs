//! A KiCad without a window, for files no editor has open.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{ApiError, Client, Options};

/// How long KiCad may take to start.
const START: Duration = Duration::from_mins(1);

/// A `kicad-cli api-server` of this program. It stops when this value goes.
#[derive(Debug)]
pub struct Server {
    process: Child,
    client: Client,
    socket: PathBuf,
}

impl Server {
    /// Starts KiCad with `file`, a project, board or schematic, or with nothing open. `cli` is a
    /// `kicad-cli` of version 11 or later; see [`find_cli`].
    ///
    /// # Errors
    /// [`ApiError::TooOld`] when `cli` is older than KiCad 11. [`ApiError::NotRunning`] when it does not
    /// start or does not answer within a minute.
    pub fn start(cli: &Path, file: Option<&Path>) -> Result<Self, ApiError> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let failed = |why: String| ApiError::NotRunning(why);
        // A folder of its own: `prepare` and other programs look for editors in KiCad's.
        let folder = std::env::temp_dir().join("kicad").join("kicad-tools");
        std::fs::create_dir_all(&folder).map_err(|e| failed(e.to_string()))?;
        let name = format!(
            "api-{}-{}.sock",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let socket = folder.join(name);
        // The system limits a socket's path to some hundred bytes. No waiting helps then.
        #[cfg(unix)]
        std::os::unix::net::SocketAddr::from_pathname(&socket)
            .map_err(|e| failed(format!("{}: {e}", socket.display())))?;
        let mut command = Command::new(cli);
        command.arg("api-server").arg("--socket").arg(&socket);
        if let Some(file) = file {
            command.arg(file);
        }
        hide_window(&mut command);
        let mut process = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| failed(format!("{} does not start: {e}", cli.display())))?;
        let end = Instant::now() + START;
        loop {
            let options = Options {
                token: String::new(),
                ..Options::default()
            };
            match Client::open(&socket, options) {
                Ok(client) => {
                    return Ok(Self {
                        process,
                        client,
                        socket,
                    });
                }
                Err(e) => {
                    let too_old = matches!(e, ApiError::TooOld(_));
                    let ended = process.try_wait().ok().flatten();
                    if too_old || ended.is_some() || Instant::now() >= end {
                        let _ = process.kill();
                        let _ = process.wait();
                        let _ = std::fs::remove_file(&socket);
                        if too_old {
                            return Err(e);
                        }
                        return Err(failed(match ended {
                            Some(status) => format!("kicad-cli api-server ended with {status}"),
                            None => format!("kicad-cli api-server: {e}"),
                        }));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    /// The connection to it.
    pub fn client(&self) -> &Client {
        &self.client
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Keeps a console window from flashing up.
pub(super) fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Finds `kicad-cli`: on the search path, else the newest in KiCad's usual folders.
pub fn find_cli() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "kicad-cli.exe"
    } else {
        "kicad-cli"
    };
    let on_path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
    });
    if on_path.is_some() {
        return on_path;
    }
    let mac = PathBuf::from("/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli");
    if cfg!(target_os = "macos") {
        return mac.is_file().then_some(mac);
    }
    let programs = ["ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|dir| {
            let dir = PathBuf::from(dir);
            [dir.join("KiCad"), dir.join("Programs").join("KiCad")]
        });
    let mut found: Vec<(Vec<u32>, PathBuf)> = programs
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .map(|e| {
            let version = e.file_name().to_string_lossy().into_owned();
            let version = version.split('.').map(|n| n.parse().unwrap_or(0));
            (version.collect(), e.path().join("bin").join(name))
        })
        .filter(|(_, cli): &(Vec<u32>, PathBuf)| cli.is_file())
        .collect();
    found.sort();
    found.pop().map(|(_, cli)| cli)
}
