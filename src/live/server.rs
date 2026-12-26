//! A KiCad without a window, for files no editor has open.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{ApiError, Client, Options};
use crate::install::{Environment, Program, hide_window};
use crate::paths::without_prefix;

/// How long KiCad may take to start.
const START: Duration = Duration::from_mins(1);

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
        check_length(&socket).map_err(failed)?;
        let mut command = Command::new(cli);
        command.arg("api-server").arg("--socket").arg(&socket);
        if let Some(file) = file {
            match file.to_str() {
                Some(text) => command.arg(&*without_prefix(text)),
                None => command.arg(file),
            };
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
}
