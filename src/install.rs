//! The KiCad on this computer: its versions, programs, folders and settings, and starting its editors.
//!
//! What is found depends on the environment of this program and on the folders that are there.
//! [`Environment::current`] is the real one; [`Environment::new`] takes other ones, for a test.
//!
//! ```no_run
//! use kicad_tools::install::{Environment, Program};
//!
//! let here = Environment::current();
//! if let Some(newest) = here.installs().first() {
//!     println!("KiCad {:?} in {}", newest.version, newest.bin.display());
//! }
//! here.open(Program::Board, "demo.kicad_pcb".as_ref())?;
//! # Ok::<(), std::io::Error>(())
//! ```

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::files::FileKind;
use crate::json::Json;
use crate::paths::{model_library_version, without_prefix};

/// Most bytes of a settings file that are read. KiCad's is some kilobytes.
const MAX_SETTINGS: u64 = 4 << 20;
/// How long `kicad-cli version` may take. A broken installation can wait for an answer to a dialog.
const VERSION_LIMIT: Duration = Duration::from_secs(10);
/// The folder of the 3D models among KiCad's shared files.
const MODELS: &str = "3dmodels";

/// A program of KiCad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Program {
    /// `kicad`: the project window.
    Manager,
    /// `pcbnew`: the board editor.
    Board,
    /// `eeschema`: the schematic editor.
    Schematic,
    /// `gerbview`: the viewer of fabrication files.
    Gerbers,
    /// `kicad-cli`.
    Cli,
}

impl Program {
    const ALL: [Self; 5] = [
        Self::Manager,
        Self::Board,
        Self::Schematic,
        Self::Gerbers,
        Self::Cli,
    ];

    /// The program that opens a file of this kind on its own.
    pub fn of(kind: FileKind) -> Option<Self> {
        match kind {
            FileKind::Project => Some(Self::Manager),
            FileKind::Board => Some(Self::Board),
            FileKind::Schematic => Some(Self::Schematic),
            _ => None,
        }
    }

    /// The name of its file, without the ending it has on Windows.
    pub fn name(self) -> &'static str {
        match self {
            Self::Manager => "kicad",
            Self::Board => "pcbnew",
            Self::Schematic => "eeschema",
            Self::Gerbers => "gerbview",
            Self::Cli => "kicad-cli",
        }
    }
}

/// How a system places programs and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// Windows.
    Windows,
    /// macOS.
    MacOs,
    /// Linux and other systems with its folders.
    Linux,
}

/// One KiCad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    /// The version as its folder tells it, `[11, 0]` for `KiCad/11.0`. Empty where the folder does not
    /// tell, as on Linux and macOS.
    pub version: Vec<u32>,
    /// The folder of its programs.
    pub bin: PathBuf,
    system: System,
}

impl Install {
    /// The file of a program, when this KiCad has it.
    pub fn program(&self, program: Program) -> Option<PathBuf> {
        let name = program.name();
        let file = match self.system {
            System::Windows => self.bin.join(format!("{name}.exe")),
            System::MacOs | System::Linux => self.bin.join(name),
        };
        if file.is_file() {
            return Some(file);
        }
        if self.system != System::MacOs {
            return None;
        }
        // On macOS the editors are bundles of their own inside the bundle.
        let inside = format!("Applications/{name}.app/Contents/MacOS/{name}");
        let file = self.bin.parent()?.join(inside);
        file.is_file().then_some(file)
    }

    /// The folder of the 3D models, when they are installed.
    pub fn models(&self) -> Option<PathBuf> {
        let base = self.bin.parent()?;
        let shared = match self.system {
            System::MacOs => base.join("SharedSupport"),
            System::Windows | System::Linux => base.join("share").join("kicad"),
        };
        Some(shared.join(MODELS)).filter(|p| p.is_dir())
    }
}

/// The variables of a user's KiCad settings, set under Preferences, Configure Paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The version the settings are of, `[9, 0]`.
    pub version: [u32; 2],
    /// The variables.
    pub variables: BTreeMap<String, String>,
}

/// What finding KiCad depends on.
#[derive(Debug, Clone)]
pub struct Environment {
    system: System,
    variables: Vec<(String, OsString)>,
    /// What stands for the root of the file system in the places that are the same on every computer.
    root: PathBuf,
}

impl Environment {
    /// That of this program.
    pub fn current() -> Self {
        let system = if cfg!(windows) {
            System::Windows
        } else if cfg!(target_os = "macos") {
            System::MacOs
        } else {
            System::Linux
        };
        // A name that is not Unicode is none that is asked for.
        let variables = std::env::vars_os();
        let variables = variables.filter_map(|(k, v)| Some((k.into_string().ok()?, v)));
        Self::new(system, Path::new("/"), variables)
    }

    /// Another one. The places that do not depend on a variable, such as `/usr/share/kicad` and
    /// `/Applications`, are looked for below `root`.
    pub fn new<K: Into<String>, V: Into<OsString>>(
        system: System,
        root: &Path,
        variables: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        let variables = variables.into_iter();
        let variables = variables.map(|(k, v)| (k.into(), v.into()));
        Self {
            system,
            // Others can hold secrets, which a printed value would tell.
            variables: variables.filter(|(name, _)| counts(name)).collect(),
            root: root.to_owned(),
        }
    }

    /// The value of a variable that is set and not empty.
    fn variable(&self, name: &str) -> Option<&OsStr> {
        let same = |key: &str| match self.system {
            System::Windows => key.eq_ignore_ascii_case(name),
            System::MacOs | System::Linux => key == name,
        };
        let mut found = self.variables.iter().filter(|(key, _)| same(key));
        found
            .next()
            .map(|(_, v)| v.as_os_str())
            .filter(|v| !v.is_empty())
    }

    /// A variable that names a full path.
    fn folder(&self, name: &str) -> Option<PathBuf> {
        self.variable(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }

    /// Every KiCad on the search path and in the usual folders, the newest first. Where the folders do not
    /// tell the version, those on the path come first, in its order.
    pub fn installs(&self) -> Vec<Install> {
        let path = self.variable("PATH").unwrap_or_default();
        let mut folders: Vec<PathBuf> = std::env::split_paths(path)
            .filter(|p| p.is_absolute())
            .collect();
        match self.system {
            System::MacOs => {
                folders.push(
                    self.root
                        .join("Applications/KiCad/KiCad.app/Contents/MacOS"),
                );
            }
            System::Linux => {
                folders.extend(["usr/local/bin", "usr/bin"].map(|p| self.root.join(p)));
            }
            System::Windows => {
                // The installer offers "only for me", which goes below the user's own programs.
                let places = [
                    ("ProgramW6432", ""),
                    ("ProgramFiles", ""),
                    ("ProgramFiles(x86)", ""),
                    ("LOCALAPPDATA", "Programs"),
                ];
                for (variable, below) in places {
                    let Some(base) = self.folder(variable) else {
                        continue;
                    };
                    let versions = base.join(below).join("KiCad").read_dir().into_iter();
                    let versions = versions.flatten().flatten();
                    folders.extend(versions.map(|e| e.path().join("bin")));
                }
            }
        }
        let mut out: Vec<Install> = Vec::new();
        for bin in folders {
            let install = Install {
                version: version_of(&bin),
                bin,
                system: self.system,
            };
            let known = out.iter().any(|i| i.bin == install.bin);
            if !known && Program::ALL.iter().any(|p| install.program(*p).is_some()) {
                out.push(install);
            }
        }
        out.sort_by(|a, b| b.version.cmp(&a.version));
        out
    }

    /// A program of the newest KiCad that has it.
    pub fn program(&self, program: Program) -> Option<PathBuf> {
        self.installs().iter().find_map(|i| i.program(program))
    }

    /// The path variables in the user's settings of each KiCad, those of the newest major version first.
    pub fn settings(&self) -> Vec<Settings> {
        let base = self.folder("KICAD_CONFIG_HOME").or_else(|| {
            let base = match self.system {
                System::Windows => self.folder("APPDATA")?,
                System::MacOs => self.folder("HOME")?.join("Library/Preferences"),
                System::Linux => self
                    .folder("XDG_CONFIG_HOME")
                    .or_else(|| Some(self.folder("HOME")?.join(".config")))?,
            };
            Some(base.join("kicad"))
        });
        let entries = base
            .and_then(|p| p.read_dir().ok())
            .into_iter()
            .flatten()
            .flatten();
        let mut out: Vec<Settings> = entries
            .filter_map(|entry| {
                let name = entry.file_name();
                let (major, minor) = name.to_str()?.split_once('.')?;
                Some(Settings {
                    version: [major.parse().ok()?, minor.parse().ok()?],
                    variables: path_variables(&entry.path().join("kicad_common.json"))?,
                })
            })
            .collect();
        // Of one major version the release comes before its development versions, 10.99.
        out.sort_by_key(|s| (Reverse(s.version[0]), s.version[1]));
        out
    }

    /// The folders that a variable in the path of a 3D model may stand for, the best first. Only folders that
    /// are there.
    ///
    /// The user's settings count for every variable, those of version `major` before the others: that is the
    /// version of the design, when it is known. For the variables of KiCad's own library
    /// ([`model_library_version`]) the environment counts too, then the KiCad of the variable's version, and
    /// then the libraries of all others, the newest first: like KiCad, which finds the models of a board made
    /// with version 8 when only version 10 is there.
    ///
    /// Folders on a network that the settings name are left out: looking there would tell the user's account
    /// to another computer. Which files may be read is up to the caller. A variable that the project itself
    /// sets must not be asked for here, since it would then name places outside the project.
    pub fn model_folders(&self, name: &str, major: Option<u32>) -> Vec<PathBuf> {
        let version = model_library_version(name);
        let mut settings = self.settings();
        let wanted = major.or(version);
        settings.sort_by_key(|s| Some(s.version[0]) != wanted);
        let of_settings = |s: &Settings, name: &str| {
            let path = s.variables.get(name)?;
            let network = path.starts_with(r"\\") || path.starts_with("//");
            (!network).then(|| PathBuf::from(path))
        };
        let mut out: Vec<PathBuf> = settings
            .iter()
            .filter_map(|s| of_settings(s, name))
            .collect();
        if let Some(version) = version {
            out.extend(self.folder(name));
            let installs = self.installs();
            let own = installs
                .iter()
                .filter(|i| i.version.first() == Some(&version));
            out.extend(own.filter_map(Install::models));
            // The variables of other versions, wherever they are set.
            for set in &settings {
                let others = newest_models(set.variables.keys().map(String::as_str));
                out.extend(others.into_iter().filter_map(|n| of_settings(set, n)));
            }
            let others = newest_models(self.variables.iter().map(|(k, _)| k.as_str()));
            out.extend(others.into_iter().filter_map(|n| self.folder(n)));
            out.extend(installs.iter().filter_map(Install::models));
            if self.system == System::Linux {
                // The models are a package of their own, which can be there without the programs.
                let shared = ["usr/share/kicad", "usr/local/share/kicad"];
                out.extend(shared.map(|p| self.root.join(p).join(MODELS)));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        out.retain(|p| p.is_absolute() && p.is_dir() && seen.insert(p.clone()));
        out
    }

    /// Opens a file in a program of the newest KiCad that has it, as a process of its own that goes on when
    /// this one ends. Does not wait for the window.
    ///
    /// # Errors
    /// [`io::ErrorKind::NotFound`] when no KiCad has the program, or when it does not start.
    pub fn open(&self, program: Program, file: &Path) -> io::Result<()> {
        let found = self.program(program).ok_or_else(|| {
            let what = format!("{} is not installed", program.name());
            io::Error::new(io::ErrorKind::NotFound, what)
        })?;
        reap(start(&found, file)?);
        Ok(())
    }
}

/// Whether finding KiCad looks at the variable `name`.
fn counts(name: &str) -> bool {
    const PLACES: [&str; 9] = [
        "PATH",
        "HOME",
        "XDG_CONFIG_HOME",
        "KICAD_CONFIG_HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ];
    model_library_version(name).is_some() || PLACES.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// The variables for the library of 3D models among `names`, the newest version first.
fn newest_models<'n>(names: impl Iterator<Item = &'n str>) -> Vec<&'n str> {
    let mut found: Vec<_> = names
        .filter(|n| model_library_version(n).is_some())
        .collect();
    found.sort_by_key(|n| Reverse(model_library_version(n)));
    found
}

/// The version in the name of the folder above `bin`, such as `KiCad/11.0/bin`.
fn version_of(bin: &Path) -> Vec<u32> {
    let folder = bin.parent().and_then(Path::file_name).unwrap_or_default();
    let folder = folder.to_string_lossy();
    let numbers = folder.split(['.', '-']);
    numbers.map_while(|n| n.parse().ok()).collect()
}

/// `environment.vars` of a `kicad_common.json`.
fn path_variables(file: &Path) -> Option<BTreeMap<String, String>> {
    let mut text = String::new();
    let file = std::fs::File::open(file).ok()?;
    file.take(MAX_SETTINGS).read_to_string(&mut text).ok()?;
    let settings = Json::parse(&text)?;
    let variables = settings.path(&["environment", "vars"])?.members().iter();
    let variables = variables.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())));
    Some(variables.collect())
}

/// What `kicad-cli version` says, such as `11.0.0`.
///
/// # Errors
/// When the program does not start, fails, says nothing or takes more than ten seconds.
pub fn cli_version(cli: &Path) -> io::Result<String> {
    version_within(cli, VERSION_LIMIT)
}

fn version_within(cli: &Path, limit: Duration) -> io::Result<String> {
    let mut command = Command::new(cli);
    hide_window(&mut command);
    let mut process = command
        .arg("version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let end = Instant::now() + limit;
    while process.try_wait()?.is_none() {
        if Instant::now() >= end {
            process.kill()?;
            process.wait()?;
            let what = format!("{} version gives no answer", cli.display());
            return Err(io::Error::new(io::ErrorKind::TimedOut, what));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = process.wait_with_output()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || !text.starts_with(|c: char| c.is_ascii_digit()) {
        let what = format!("{} does not tell its version", cli.display());
        return Err(io::Error::other(what));
    }
    Ok(text)
}

/// Starts a program with a window on `file`. It is not ended together with this program: a design that is not
/// saved may be open in it.
pub(crate) fn start(program: &Path, file: &Path) -> io::Result<Child> {
    let file = std::path::absolute(file)?;
    let mut command = Command::new(program);
    match file.to_str() {
        Some(text) => command.arg(&*without_prefix(text)),
        None => command.arg(&file),
    };
    // So that this program's folder can be moved or deleted while the editor runs.
    if let Some(folder) = program.parent().filter(|p| p.is_dir()) {
        command.current_dir(folder);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detached(&mut command)
}

/// Starts a process outside the group that a terminal or a host ends together.
#[cfg(unix)]
fn detached(command: &mut Command) -> io::Result<Child> {
    use std::os::unix::process::CommandExt;
    command.process_group(0).spawn()
}

#[cfg(windows)]
fn detached(command: &mut Command) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
    command.spawn().or_else(|_| {
        // A job may forbid that its processes leave it. The editor is then ended with it.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP).spawn()
    })
}

#[cfg(not(any(unix, windows)))]
fn detached(command: &mut Command) -> io::Result<Child> {
    command.spawn()
}

/// Waits for a process on a thread of its own, so that none stays behind as an entry without a program.
pub(crate) fn reap(mut process: Child) {
    let waiting = std::thread::Builder::new().name("kicad-editor".into());
    let waiting = waiting.spawn(move || {
        // Nobody asks how the editor ended.
        let _ = process.wait();
    });
    // Without a thread the entry stays until this program ends, which harms nothing.
    drop(waiting);
}

/// Keeps a console window from flashing up.
pub(crate) fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A folder that stands for the disk of a computer, removed at the end.
    struct Disk(PathBuf);

    impl Disk {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("kicad-tools-install-{}-{count}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn folder(&self, path: &str) -> PathBuf {
            let path = self.at(path);
            fs::create_dir_all(&path).unwrap();
            path
        }

        /// An environment whose variables name folders of this disk.
        fn with(&self, system: System, variables: &[(&str, &str)]) -> Environment {
            let variables = variables.iter().map(|(name, path)| (*name, self.at(path)));
            Environment::new(system, &self.0, variables)
        }

        /// Settings of a version with these variables.
        fn settings(&self, version: &str, variables: &[(&str, &Path)]) {
            let variables = variables.iter().map(|(name, path)| {
                let path = path.display().to_string().replace('\\', r"\\");
                format!(r#""{name}": "{path}""#)
            });
            let variables: Vec<String> = variables.collect();
            let text = format!(
                r#"{{"environment": {{"vars": {{{}}}}}}}"#,
                variables.join(",")
            );
            self.write(&format!("config/{version}/kicad_common.json"), &text);
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// KT-INSTALL-1.1, KT-LIVE-1.4
    #[test]
    fn the_newest_kicad_on_windows_counts_wherever_it_is() {
        let disk = Disk::new();
        for file in [
            "Programs/KiCad/9.0/bin/pcbnew.exe",
            "Programs/KiCad/10.99/bin/pcbnew.exe",
            "Programs/KiCad/10.99/bin/kicad-cli.exe",
            "Old/KiCad/8.0/bin/kicad.exe",
            "Me/Programs/KiCad/11.0/bin/pcbnew.exe",
        ] {
            disk.write(file, "");
        }
        disk.folder("Programs/KiCad/12.0/bin");
        let here = disk.with(
            System::Windows,
            // Windows does not tell letter case apart in the names of variables.
            &[
                ("PROGRAMFILES", "Programs"),
                ("ProgramW6432", "Programs"),
                ("programfiles(X86)", "Old"),
                ("LocalAppData", "Me"),
            ],
        );
        let versions: Vec<_> = here.installs().into_iter().map(|i| i.version).collect();
        assert_eq!(
            versions,
            [vec![11, 0], vec![10, 99], vec![9, 0], vec![8, 0]]
        );
        let bin = "Programs/KiCad/10.99/bin";
        assert_eq!(
            here.program(Program::Cli),
            Some(disk.at(bin).join("kicad-cli.exe"))
        );
        let board = disk.at("Me/Programs/KiCad/11.0/bin/pcbnew.exe");
        assert_eq!(here.program(Program::Board), Some(board));
        assert_eq!(here.program(Program::Gerbers), None);
    }

    /// KT-INSTALL-1.1, KT-LIVE-1.4
    #[test]
    fn the_search_path_goes_first_where_folders_tell_no_version() {
        let disk = Disk::new();
        for file in [
            "first/pcbnew",
            "second/pcbnew",
            "usr/bin/pcbnew",
            "usr/bin/kicad-cli",
        ] {
            disk.write(file, "");
        }
        let path = std::env::join_paths(["empty", "first", "second"].map(|p| disk.at(p))).unwrap();
        let here = Environment::new(System::Linux, &disk.0, [("PATH", path)]);
        assert_eq!(here.program(Program::Board), Some(disk.at("first/pcbnew")));
        assert_eq!(
            here.program(Program::Cli),
            Some(disk.at("usr/bin/kicad-cli"))
        );
        assert_eq!(here.installs().len(), 3);

        let variables = [("PATH", "relative"), ("SECRET", "hidden")];
        let nothing = Environment::new(System::Linux, &disk.at("empty"), variables);
        assert!(!format!("{nothing:?}").contains("hidden"));
        assert_eq!(nothing.installs(), []);
        let failed = nothing
            .open(Program::Board, "a.kicad_pcb".as_ref())
            .unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::NotFound);
    }

    /// KT-INSTALL-1.1, KT-INSTALL-2.2
    #[test]
    fn the_editors_of_a_mac_are_bundles_in_the_bundle() {
        let disk = Disk::new();
        let app = "Applications/KiCad/KiCad.app/Contents";
        disk.write(&format!("{app}/MacOS/kicad-cli"), "");
        let editor = format!("{app}/Applications/pcbnew.app/Contents/MacOS/pcbnew");
        let editor = disk.write(&editor, "");
        let models = disk.folder(&format!("{app}/SharedSupport/3dmodels"));
        let here = disk.with(System::MacOs, &[]);
        assert_eq!(here.program(Program::Board), Some(editor));
        assert_eq!(here.model_folders("KICAD9_3DMODEL_DIR", None), [models]);
    }

    /// KT-INSTALL-2.1
    #[test]
    fn settings_are_read_from_the_folder_of_each_system() {
        for (system, variable, folder) in [
            (System::Windows, "APPDATA", "kicad"),
            (System::MacOs, "HOME", "Library/Preferences/kicad"),
            (System::Linux, "HOME", ".config/kicad"),
            (System::Linux, "XDG_CONFIG_HOME", "kicad"),
            (System::Linux, "KICAD_CONFIG_HOME", ""),
        ] {
            let disk = Disk::new();
            for version in ["9.0", "10.99", "10.0", "scripting"] {
                let file = format!("base/{folder}/{version}/kicad_common.json");
                let text = r#"{"environment": {"vars": {"PARTS": "/p", "NUMBER": 1}}}"#;
                disk.write(&file, text);
            }
            disk.write(&format!("base/{folder}/8.0/kicad_common.json"), "{ damaged");
            let settings = disk.with(system, &[(variable, "base")]).settings();
            let versions: Vec<_> = settings.iter().map(|s| s.version).collect();
            assert_eq!(
                versions,
                [[10, 0], [10, 99], [9, 0]],
                "{system:?} {variable}"
            );
            assert_eq!(settings[0].variables.len(), 1);
            assert_eq!(settings[0].variables["PARTS"], "/p");
        }
    }

    /// KT-INSTALL-2.2
    #[test]
    fn a_variable_of_an_older_version_finds_the_models_that_are_there() {
        let disk = Disk::new();
        disk.write("Programs/KiCad/10.0/bin/kicad.exe", "");
        disk.write("Programs/KiCad/9.0/bin/kicad.exe", "");
        let ten = disk.folder("Programs/KiCad/10.0/share/kicad/3dmodels");
        let nine = disk.folder("Programs/KiCad/9.0/share/kicad/3dmodels");
        let own = disk.folder("own");
        let variables = [
            ("ProgramFiles", "Programs"),
            ("KICAD_CONFIG_HOME", "config"),
        ];
        let here = disk.with(System::Windows, &variables);
        for name in ["KISYS3DMOD", "KICAD6_3DMODEL_DIR", "KICAD10_3DMODEL_DIR"] {
            assert_eq!(
                here.model_folders(name, None),
                [ten.clone(), nine.clone()],
                "{name}"
            );
        }
        let found = here.model_folders("KICAD9_3DMODEL_DIR", None);
        assert_eq!(found, [nine.clone(), ten.clone()]);

        // What the user set goes first, for the variable itself and then for that of another version.
        let gone = disk.at("gone");
        disk.settings(
            "10.0",
            &[("KICAD10_3DMODEL_DIR", &own), ("KICAD9_3DMODEL_DIR", &gone)],
        );
        let found = here.model_folders("KICAD10_3DMODEL_DIR", None);
        assert_eq!(found, [own.clone(), ten.clone(), nine.clone()]);
        assert_eq!(
            here.model_folders("KICAD9_3DMODEL_DIR", None),
            [nine, own, ten]
        );
    }

    /// KT-INSTALL-2.2
    #[test]
    fn a_users_own_variable_counts_from_the_settings_alone() {
        let disk = Disk::new();
        let (nine, ten, env) = (disk.folder("nine"), disk.folder("ten"), disk.folder("env"));
        disk.settings(
            "9.0",
            &[("PARTS", &nine), ("SHARE", Path::new("//server/share"))],
        );
        disk.settings("10.0", &[("PARTS", &ten), ("RELATIVE", Path::new("env"))]);
        let variables = [
            ("KICAD_CONFIG_HOME", "config"),
            ("PARTS", "env"),
            ("OTHER", "env"),
            ("KICAD8_3DMODEL_DIR", "env"),
        ];
        let here = disk.with(System::Linux, &variables);
        assert_eq!(
            here.model_folders("PARTS", None),
            [ten.clone(), nine.clone()]
        );
        assert_eq!(here.model_folders("PARTS", Some(9)), [nine, ten]);
        for name in ["OTHER", "SHARE", "RELATIVE", "HOME"] {
            assert_eq!(
                here.model_folders(name, None),
                Vec::<PathBuf>::new(),
                "{name}"
            );
        }
        assert_eq!(
            here.model_folders("KICAD8_3DMODEL_DIR", None),
            std::slice::from_ref(&env)
        );
        // Linux has the models as a package of their own.
        let shared = disk.folder("usr/share/kicad/3dmodels");
        assert_eq!(here.model_folders("KISYS3DMOD", None), [env, shared]);
    }

    #[cfg(unix)]
    fn script(disk: &Disk, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = disk.write(name, &format!("#!/bin/sh\n{text}\n"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Runs a script that was just written. Another test that starts a process at that moment can hold the
    /// file open for writing.
    #[cfg(unix)]
    fn retried<T>(mut run: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        for _ in 0..100 {
            match run() {
                Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy => {
                    std::thread::yield_now();
                }
                done => return done,
            }
        }
        run()
    }

    /// KT-INSTALL-1.2
    #[cfg(unix)]
    #[test]
    fn a_version_is_asked_for_within_a_time() {
        let disk = Disk::new();
        let good = script(&disk, "good", r#"[ "$1" = version ] && echo 10.0.1"#);
        assert_eq!(retried(|| cli_version(&good)).unwrap(), "10.0.1");
        let silent = script(&disk, "silent", "exit 3");
        assert!(retried(|| cli_version(&silent)).is_err());
        let stuck = script(&disk, "stuck", "exec sleep 60");
        let failed = retried(|| version_within(&stuck, Duration::from_millis(50))).unwrap_err();
        assert_eq!(failed.kind(), io::ErrorKind::TimedOut);
        assert!(cli_version(&disk.at("gone")).is_err());
    }

    /// KT-INSTALL-3.1
    #[cfg(unix)]
    #[test]
    fn an_editor_starts_apart_from_this_program() {
        let disk = Disk::new();
        let report = disk.at("report");
        let text = format!(
            r#"echo "$1|$(pwd)|$$|$(ps -o pgid= -p $$ | tr -d ' ')" > "{0}.part"; mv "{0}.part" "{0}""#,
            report.display()
        );
        let editor = script(&disk, "bin/pcbnew", &text);
        let mut child = retried(|| start(&editor, &disk.at("a board.kicad_pcb"))).unwrap();
        assert!(child.wait().unwrap().success());
        let said = fs::read_to_string(&report).unwrap();
        let said: Vec<&str> = said.trim().split('|').collect();
        assert_eq!(Path::new(said[0]), disk.at("a board.kicad_pcb"));
        assert_eq!(
            fs::canonicalize(said[1]).unwrap(),
            fs::canonicalize(disk.at("bin")).unwrap()
        );
        // The leader of a process group of its own.
        assert_eq!(said[2], said[3]);
    }
}
