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

/// Finds the newest `kicad-cli` on the search path and in KiCad's usual folders. The first one on the
/// path counts where the folders do not tell the version, as on Linux.
pub fn find_cli() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "kicad-cli.exe"
    } else {
        "kicad-cli"
    };
    let mut found: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        found.push("/Applications/KiCad/KiCad.app/Contents/MacOS".into());
    } else {
        let programs = ["ProgramFiles", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .flat_map(|dir| {
                let dir = PathBuf::from(dir);
                [dir.join("KiCad"), dir.join("Programs").join("KiCad")]
            })
            .filter_map(|dir| std::fs::read_dir(dir).ok());
        found.extend(programs.flatten().flatten().map(|e| e.path().join("bin")));
    }
    found.retain(|dir| dir.join(name).is_file());
    newest(found).map(|dir| dir.join(name))
}

/// The folder of the newest version, such as `KiCad/11.0/bin`, and the first of equal ones. A folder
/// that does not tell its version counts as the oldest.
fn newest(folders: Vec<PathBuf>) -> Option<PathBuf> {
    let version = |bin: &PathBuf| {
        let folder = bin.parent().and_then(Path::file_name).unwrap_or_default();
        folder
            .to_string_lossy()
            .split(['.', '-'])
            .map_while(|n| n.parse::<u32>().ok())
            .collect::<Vec<_>>()
    };
    folders.into_iter().rev().max_by_key(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-LIVE-1.4
    #[test]
    fn the_newest_kicad_counts_wherever_it_is_installed() {
        let pick = |dirs: &[&str]| newest(dirs.iter().map(PathBuf::from).collect());
        let nightly = "/programs/KiCad/10.99/bin";
        let release = "/user/Programs/KiCad/11.0/bin";
        for dirs in [[nightly, release], [release, nightly]] {
            assert_eq!(pick(&dirs), Some(release.into()));
        }
        let unknown = ["/usr/local/bin", "/usr/bin"];
        assert_eq!(pick(&unknown), Some("/usr/local/bin".into()));
        assert_eq!(pick(&[]), None);
    }
}
