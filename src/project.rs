//! Which files a project uses, and reading it from files that are held as bytes.

use std::borrow::Cow;
use std::io;

use ecad_model::{Design, Diagnostic};

use crate::json::Json;
use crate::sch::{self, RootSheet};
use crate::{Error, SheetLoader, files};

/// The content of a file, lent by whoever holds it.
pub(crate) type Bytes<'t> = Box<dyn AsRef<[u8]> + 't>;
/// Gives the content of a file, or `None` when there is none.
pub(crate) type Load<'l, 't> = dyn FnMut(&str) -> io::Result<Option<Bytes<'t>>> + 'l;

pub(crate) fn boxed<'t>(content: impl AsRef<[u8]> + 't) -> Bytes<'t> {
    Box::new(content)
}

/// The board and the sheets of a project. The paths are as the loader gets them: from the project's
/// folder, or with the folders that the project's name has.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectFiles {
    /// The board: `<project>.kicad_pcb` when it is there. Other boards in the folder are not part of the
    /// project.
    pub board: Option<String>,
    /// The sheets that are there: the root, further top-level sheets, and all sheets below them, each once.
    pub sheets: Vec<String>,
    /// The sheets that the project or another sheet names and that are not there. The root counts as one
    /// when the project has no schematic at all.
    pub missing: Vec<String>,
}

impl ProjectFiles {
    /// Leaves out other spellings of a sheet that was read under one name.
    pub(crate) fn settle(&mut self, schematic: Option<&ecad_model::Schematic>) {
        let read = schematic.map(|s| s.sheets.as_slice()).unwrap_or_default();
        self.sheets.retain(|name| {
            let mut same = read
                .iter()
                .map(|s| s.file_name.as_str())
                .filter(|s| s.eq_ignore_ascii_case(name))
                .peekable();
            same.peek().is_none() || same.any(|s| s == name)
        });
        let sheets = &self.sheets;
        self.missing
            .retain(|name| !sheets.iter().any(|s| s.eq_ignore_ascii_case(name)));
    }
}

/// A project and where it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRead {
    /// What the files hold.
    pub design: Design,
    /// The files. A sheet that is there but could not be read is in the diagnostics.
    pub files: ProjectFiles,
}

/// Reads a project from files held as bytes, such as `Arc<[u8]>` or `Vec<u8>`, without a copy of the
/// board. It asks for the same files as [`read_project_with`](crate::read_project_with).
///
/// `load` gives the content of a file, `Ok(None)` when there is none, and an error when there is one
/// that cannot be read, which is then reported as such and not as missing. Bytes that are no UTF-8 are
/// replaced, with the diagnostic `kicad.project.invalid-text`.
///
/// # Errors
///
/// As [`read_project_with`](crate::read_project_with), and when the root sheet or the board cannot be
/// loaded.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
/// use std::sync::Arc;
///
/// let board = br#"(kicad_pcb (version 20241229) (generator "pcbnew"))"#;
/// let files: HashMap<&str, Arc<[u8]>> = HashMap::from([("demo.kicad_pcb", board[..].into())]);
/// let read = kicad_tools::read_project_from("demo.kicad_pro", |path| Ok(files.get(path).cloned()))?;
/// assert_eq!(read.files.board.as_deref(), Some("demo.kicad_pcb"));
/// assert!(read.design.board.is_some());
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_project_from<T: AsRef<[u8]>>(
    name: &str,
    mut load: impl FnMut(&str) -> io::Result<Option<T>>,
) -> Result<ProjectRead, Error> {
    crate::read_project_dyn(name, true, &mut |path| Ok(load(path)?.map(boxed)))
}

/// [`read_project_from`] for the schematic alone: sheets, their names and pages. The board, often the
/// largest file by far, is not asked for, and [`ProjectFiles::board`] is `None`.
///
/// # Errors
///
/// When there is no schematic, or its root cannot be loaded or is not a KiCad schematic.
pub fn read_project_sheets_from<T: AsRef<[u8]>>(
    name: &str,
    mut load: impl FnMut(&str) -> io::Result<Option<T>>,
) -> Result<ProjectRead, Error> {
    crate::read_project_dyn(name, false, &mut |path| Ok(load(path)?.map(boxed)))
}

/// Finds the files of a project without reading what is in them: only the project file and the names
/// of the sheets in each sheet.
///
/// `name` is as for [`read_project_with`](crate::read_project_with). `exists` is asked for the board,
/// which is not loaded. `load` gives the text of the project file and of sheets; one that cannot be read
/// counts as missing. A sheet that is no KiCad schematic is listed all the same.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
///
/// let files = HashMap::from([
///     ("demo.kicad_pcb", ""),
///     ("other.kicad_pcb", ""),
///     ("demo.kicad_sch", r#"(kicad_sch (sheet (property "Sheetfile" "sheets/power.kicad_sch")))"#),
///     ("sheets/power.kicad_sch", "(kicad_sch)"),
/// ]);
/// let found = kicad_tools::project_files(
///     "demo.kicad_pro",
///     |path| files.contains_key(path),
///     |path| files.get(path),
/// );
/// assert_eq!(found.board.as_deref(), Some("demo.kicad_pcb"));
/// assert_eq!(found.sheets, ["demo.kicad_sch", "sheets/power.kicad_sch"]);
/// ```
pub fn project_files<T: AsRef<[u8]>>(
    name: &str,
    exists: impl FnOnce(&str) -> bool,
    mut load: impl FnMut(&str) -> Option<T>,
) -> ProjectFiles {
    let mut out = project_sheets(name, &mut |path| Ok(load(path).map(boxed)));
    let board = format!("{}.kicad_pcb", stem(name));
    out.board = exists(&board).then_some(board);
    out
}

fn project_sheets(name: &str, load: &mut Load<'_, '_>) -> ProjectFiles {
    let stem = stem(name);
    let mut decoder = Decoder::default();
    let settings = format!("{stem}.kicad_pro");
    // An error means a project file that cannot be read, for which the reader takes the usual root too.
    let project = load(&settings).ok().flatten();
    let project = project.and_then(|text| Json::parse(&decoder.text(&settings, (*text).as_ref())));
    let (listed, own) = roots(project.as_ref(), stem);
    let mut load = |path: &str| {
        let text = load(path)?;
        Ok(text.map(|t| decoder.text(path, (*t).as_ref()).into_owned()))
    };
    let mut files = SheetLoader::new(&mut load);
    let mut load = |path: &str| files.load(path);
    let folder = sch::folder_of(name);
    let mut out = ProjectFiles::default();
    sch::sheet_paths(&folder, &listed, &mut load, &mut out);
    if out.sheets.is_empty() {
        sch::sheet_paths(&folder, &own, &mut load, &mut out);
    }
    out
}

/// A project's name with its folders, without the ending.
fn stem(name: &str) -> &str {
    let ending = files::file_name(name).rsplit_once('.');
    ending.map_or(name, |(_, ending)| &name[..name.len() - ending.len() - 1])
}

/// The top-level sheets that a KiCad 10 project lists, and the root an older one has, which is named after
/// the project.
pub(crate) fn roots(project: Option<&Json>, stem: &str) -> (Vec<RootSheet>, [RootSheet; 1]) {
    let dir = stem.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
    let listed = project
        .and_then(|p| p.path(&["schematic", "top_level_sheets"]))
        .map(Json::as_array)
        .unwrap_or_default();
    let listed = listed.iter().filter_map(|entry| {
        let file = entry.get("filename")?.as_str()?.trim();
        if file.is_empty() {
            return None;
        }
        let text = |key: &str| entry.get(key).and_then(Json::as_str).map(str::to_owned);
        Some(RootSheet {
            file: sch::resolve_path(dir, dir, file),
            uuid: text("uuid"),
            name: text("name"),
        })
    });
    let own = RootSheet {
        file: format!("{stem}.kicad_sch"),
        ..RootSheet::default()
    };
    (listed.collect(), [own])
}

/// Reads bytes as text, and remembers the files that are not UTF-8.
#[derive(Default)]
pub(crate) struct Decoder(Vec<String>);

impl Decoder {
    pub(crate) fn text<'b>(&mut self, name: &str, bytes: &'b [u8]) -> Cow<'b, str> {
        let text = String::from_utf8_lossy(bytes);
        if matches!(text, Cow::Owned(_)) {
            self.0.push(name.to_owned());
        }
        text
    }

    pub(crate) fn report(self, diagnostics: &mut Vec<Diagnostic>) {
        diagnostics.extend(self.0.into_iter().map(|name| {
            Diagnostic::warning(
                "kicad.project.invalid-text",
                format!("{name} is not all UTF-8; what is not was replaced"),
            )
        }));
    }
}
