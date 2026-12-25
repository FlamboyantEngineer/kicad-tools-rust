//! The KiCad on this computer: its versions, programs and folders, and starting its editors.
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

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::files::FileKind;
use crate::paths::without_prefix;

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

/// Where this computer can have 3D models and the paths a user has set for them. The fields are those of
/// `pcb_scene3d::kicad::Places`, whose `ModelLibrary` has the rule which folder a variable such as
/// `${KICAD8_3DMODEL_DIR}` stands for.
///
/// ```
/// use kicad_tools::install::Environment;
/// use pcb_scene3d::kicad::{ModelLibrary, Places};
///
/// let here = Environment::current().model_places();
/// let library = ModelLibrary::find(&Places {
///     installs: here.installs,
///     models: here.models,
///     settings: here.settings,
///     variables: here.variables,
/// });
/// # let _ = library;
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelPlaces {
    /// Folders with one folder for each installed version, such as `C:/Program Files/KiCad`.
    pub installs: Vec<PathBuf>,
    /// Folders of models: those of each KiCad that [`Environment::installs`] finds, and those of the package
    /// that Linux has for them, which can be there without the programs.
    pub models: Vec<PathBuf>,
    /// Folders with one folder for each version that holds the user's `kicad_common.json`.
    pub settings: Vec<PathBuf>,
    /// The variables of the environment that name KiCad's library of 3D models.
    pub variables: Vec<(String, String)>,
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
                let versions = self.version_folders().into_iter();
                let versions = versions.filter_map(|p| p.read_dir().ok()).flatten();
                folders.extend(versions.flatten().map(|e| e.path().join("bin")));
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

    /// The folders in which the installer for Windows makes one for each version. None on other systems.
    fn version_folders(&self) -> Vec<PathBuf> {
        if self.system != System::Windows {
            return Vec::new();
        }
        // The installer offers "only for me", which goes below the user's own programs.
        let places = [
            ("ProgramW6432", ""),
            ("ProgramFiles", ""),
            ("ProgramFiles(x86)", ""),
            ("LOCALAPPDATA", "Programs"),
        ];
        let mut out = Vec::new();
        for (variable, below) in places {
            let folder = self.folder(variable).map(|p| p.join(below).join("KiCad"));
            out.extend(folder.filter(|p| !out.contains(p)));
        }
        out
    }

    /// The folder with the user's settings of each version.
    fn settings_folder(&self) -> Option<PathBuf> {
        if let Some(own) = self.folder("KICAD_CONFIG_HOME") {
            return Some(own);
        }
        let base = match self.system {
            System::Windows => self.folder("APPDATA"),
            System::MacOs => self.folder("HOME").map(|p| p.join("Library/Preferences")),
            System::Linux => self
                .folder("XDG_CONFIG_HOME")
                .or_else(|| self.folder("HOME").map(|p| p.join(".config"))),
        };
        base.map(|p| p.join("kicad"))
    }

    /// Whether the user has KiCad draw curved ratsnest lines: the choice in the newest version whose
    /// settings of the board editor (`pcbnew.json`) hold one. `None` when there is none.
    pub fn curved_ratsnest(&self) -> Option<bool> {
        let folders = self.settings_folder()?.read_dir().ok()?.flatten();
        let mut files: Vec<PathBuf> = folders.map(|e| e.path().join("pcbnew.json")).collect();
        files.sort_unstable_by_key(|file| std::cmp::Reverse(version_of(file)));
        files
            .into_iter()
            .find_map(|file| crate::pcb::curved_ratsnest(&std::fs::read_to_string(file).ok()?))
    }

    /// Where the 3D models of KiCad's library can be, for a reader of model files.
    pub fn model_places(&self) -> ModelPlaces {
        let installs = self.installs();
        let mut models: Vec<PathBuf> = installs.iter().filter_map(Install::models).collect();
        if self.system == System::Linux {
            let shared = ["usr/share/kicad", "usr/local/share/kicad"];
            for folder in shared.map(|p| self.root.join(p).join(MODELS)) {
                if folder.is_dir() && !models.contains(&folder) {
                    models.push(folder);
                }
            }
        }
        let variables = self.variables.iter();
        let variables = variables.filter(|(name, _)| is_model_variable(name));
        ModelPlaces {
            installs: self.version_folders(),
            models,
            settings: self.settings_folder().into_iter().collect(),
            variables: variables
                .filter_map(|(name, value)| Some((name.clone(), value.to_str()?.to_owned())))
                .collect(),
        }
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
    is_model_variable(name) || PLACES.iter().any(|p| p.eq_ignore_ascii_case(name))
}

/// Whether a variable names KiCad's library of 3D models: `KICAD<n>_3DMODEL_DIR`, or `KISYS3DMOD` of KiCad 5.
fn is_model_variable(name: &str) -> bool {
    name == "KISYS3DMOD" || (name.starts_with("KICAD") && name.ends_with("_3DMODEL_DIR"))
}

/// The version in the name of the folder that holds `bin`, such as `KiCad/11.0/bin`.
fn version_of(bin: &Path) -> Vec<u32> {
    let folder = bin.parent().and_then(Path::file_name).unwrap_or_default();
    let folder = folder.to_string_lossy();
    let numbers = folder.split(['.', '-']);
    numbers.map_while(|n| n.parse().ok()).collect()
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

    use pcb_scene3d::kicad::{ModelLibrary, Places};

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

        /// The settings of one version, in its folder, with these variables.
        fn settings(&self, folder: &str, variables: &[(&str, &Path)]) {
            let variables = variables.iter().map(|(name, path)| {
                let path = path.display().to_string().replace('\\', r"\\");
                format!(r#""{name}": "{path}""#)
            });
            let variables: Vec<String> = variables.collect();
            let text = format!(
                r#"{{"environment": {{"vars": {{{}}}}}}}"#,
                variables.join(",")
            );
            self.write(&format!("{folder}/kicad_common.json"), &text);
        }
    }

    /// The folders that the reader of model files takes for a variable, of a board of version `major`.
    fn model_folders(here: &Environment, name: &str, major: Option<u32>) -> Vec<PathBuf> {
        let places = here.model_places();
        let mut library = ModelLibrary::find(&Places {
            installs: places.installs,
            models: places.models,
            settings: places.settings,
            variables: places.variables,
        });
        library.version = major;
        library.folders(name)
    }

    /// KT-PROJECT-7.3: the newest version that has a choice counts.
    #[test]
    fn the_newest_settings_say_whether_the_ratsnest_is_curved() {
        let disk = Disk::new();
        let here = disk.with(System::Linux, &[("HOME", "home")]);
        assert_eq!(here.curved_ratsnest(), None);
        let write = |version: &str, text: &str| {
            disk.write(&format!("home/.config/kicad/{version}/pcbnew.json"), text);
        };
        write("9.0", r#"{"pcb_display": {"ratsnest_curved": false}}"#);
        assert_eq!(here.curved_ratsnest(), Some(false));
        write("10.0", r#"{"pcb_display": {"ratsnest_curved": true}}"#);
        assert_eq!(here.curved_ratsnest(), Some(true));
        write("11.0", "{}");
        assert_eq!(here.curved_ratsnest(), Some(true));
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
        assert_eq!(model_folders(&here, "KICAD9_3DMODEL_DIR", None), [models]);
    }

    /// KT-INSTALL-2.1, KT-INSTALL-2.2
    #[test]
    fn a_path_set_in_kicad_is_found_in_the_folder_of_each_system() {
        for (system, variable, folder) in [
            (System::Windows, "APPDATA", "kicad"),
            (System::MacOs, "HOME", "Library/Preferences/kicad"),
            (System::Linux, "HOME", ".config/kicad"),
            (System::Linux, "XDG_CONFIG_HOME", "kicad"),
            (System::Linux, "KICAD_CONFIG_HOME", ""),
        ] {
            let disk = Disk::new();
            for version in ["9.0", "10.99", "10.0", "scripting"] {
                let folder = format!("base/{folder}/{version}");
                disk.settings(&folder, &[("PARTS", &disk.at(version))]);
            }
            disk.write(
                &format!("base/{folder}/11.0/kicad_common.json"),
                "{ damaged",
            );
            let here = disk.with(system, &[(variable, "base")]);
            for (major, version) in [(None, "10.0"), (Some(9), "9.0")] {
                assert_eq!(
                    model_folders(&here, "PARTS", major),
                    [disk.at(version)],
                    "{system:?} {variable}"
                );
            }
        }
    }

    /// KT-INSTALL-2.2
    #[test]
    fn a_variable_of_an_older_version_finds_the_models_that_are_there() {
        let disk = Disk::new();
        disk.write("Old/KiCad/9.0/bin/kicad.exe", "");
        let ten = disk.folder("Programs/KiCad/10.0/share/kicad/3dmodels");
        let nine = disk.folder("Old/KiCad/9.0/share/kicad/3dmodels");
        let own = disk.folder("own");
        let variables = [
            ("ProgramFiles", "Programs"),
            ("ProgramFiles(x86)", "Old"),
            ("KICAD_CONFIG_HOME", "config"),
        ];
        let here = disk.with(System::Windows, &variables);
        for name in ["KISYS3DMOD", "KICAD6_3DMODEL_DIR", "KICAD10_3DMODEL_DIR"] {
            assert_eq!(
                model_folders(&here, name, None),
                [ten.clone(), nine.clone()],
                "{name}"
            );
        }
        let found = model_folders(&here, "KICAD9_3DMODEL_DIR", None);
        assert_eq!(found, [nine.clone(), ten.clone()]);

        disk.settings("config/10.0", &[("KICAD10_3DMODEL_DIR", &own)]);
        let found = model_folders(&here, "KICAD10_3DMODEL_DIR", None);
        assert_eq!(found, [own, ten, nine]);
    }

    /// KT-INSTALL-2.2
    #[test]
    fn models_are_found_beside_the_programs_on_the_path_and_as_a_package() {
        let disk = Disk::new();
        disk.write("opt/kicad/bin/kicad", "");
        let beside = disk.folder("opt/kicad/share/kicad/3dmodels");
        let package = disk.folder("usr/share/kicad/3dmodels");
        let env = disk.folder("env");
        let variables = [
            ("PATH", "opt/kicad/bin"),
            ("KICAD8_3DMODEL_DIR", "env"),
            ("OTHER", "env"),
        ];
        let here = disk.with(System::Linux, &variables);
        assert_eq!(
            model_folders(&here, "KISYS3DMOD", None),
            [env, beside, package]
        );
        assert_eq!(
            model_folders(&here, "OTHER", None),
            [""; 0].map(PathBuf::from)
        );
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
