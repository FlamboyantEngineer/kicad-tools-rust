//! Which files a project uses, and reading it from files that are held as bytes.

use std::borrow::Cow;
use std::collections::BTreeMap;

use ecad_model::Diagnostic;
use ecad_model::files::{Loaded, SourceFiles, Tracked};

use crate::json::Json;
use crate::sch::{self, RootSheet};
use crate::{Error, SheetLoader, files};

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

/// Reads a project from files held as bytes. The board is read where it is held, without a copy. It asks for
/// the same files as [`read_project_with`](crate::read_project_with).
///
/// [`SourceInfo::board_file`](ecad_model::SourceInfo::board_file) names the board, and the sheets have their
/// files in [`Sheet::file_name`](ecad_model::schematic::Sheet::file_name). [`Loaded::missing`] also has the
/// project and rules files that are not there, which a project does without.
///
/// A file that is there and cannot be read is reported as such and not as missing. Bytes that are no
/// UTF-8 are replaced, with the diagnostic `kicad.project.invalid-text`.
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
/// let mut files: HashMap<String, Arc<[u8]>> =
///     HashMap::from([("demo.kicad_pcb".to_owned(), board[..].into())]);
/// let read = kicad_tools::read_project_from("demo.kicad_pro", &mut files)?;
/// assert_eq!(read.design.source.board_file.as_deref(), Some("demo.kicad_pcb"));
/// assert_eq!(read.read, ["demo.kicad_pcb"]);
/// assert_eq!(read.missing, ["demo.kicad_dru", "demo.kicad_pro", "demo.kicad_sch"]);
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_project_from(name: &str, files: &mut dyn SourceFiles) -> Result<Loaded, Error> {
    read_tracked(name, true, files)
}

/// [`read_project_from`] for the schematic alone: sheets, their names and pages. The board, often the
/// largest file by far, and its rules are not asked for.
///
/// # Errors
///
/// When there is no schematic, or its root cannot be loaded or is not a KiCad schematic.
pub fn read_project_sheets_from(name: &str, files: &mut dyn SourceFiles) -> Result<Loaded, Error> {
    read_tracked(name, false, files)
}

fn read_tracked(
    name: &str,
    with_board: bool,
    files: &mut dyn SourceFiles,
) -> Result<Loaded, Error> {
    let mut files = Tracked::new(Lent(files));
    let design = crate::read_project_dyn(name, with_board, &mut files)?;
    Ok(files.loaded(design))
}

/// A source of the caller, for [`Tracked`], which wants one of its own.
struct Lent<'s>(&'s mut dyn SourceFiles);

impl SourceFiles for Lent<'_> {
    fn read(&mut self, path: &str) -> std::io::Result<Option<Cow<'_, [u8]>>> {
        self.0.read(path)
    }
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
    let mut text = |path: &str| {
        let bytes = load(path)?;
        Some(String::from_utf8_lossy(bytes.as_ref()).into_owned())
    };
    let mut out = project_sheets(name, &mut text);
    let board = format!("{}.kicad_pcb", stem(name));
    out.board = exists(&board).then_some(board);
    out
}

fn project_sheets(name: &str, load: &mut dyn FnMut(&str) -> Option<String>) -> ProjectFiles {
    let stem = stem(name);
    let project = load(&format!("{stem}.kicad_pro")).and_then(|text| Json::parse(&text));
    let (listed, own) = roots(project.as_ref(), stem);
    let mut load = |path: &str| Ok(load(path));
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

/// The text variables of a project.
pub(crate) fn text_variables(project: Option<&Json>) -> BTreeMap<String, String> {
    let variables = project.and_then(|p| p.get("text_variables"));
    let variables = variables.map_or(&[][..], Json::members).iter();
    variables
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect()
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

    /// The text of bytes that need not stay, without a copy when they are the caller's own.
    pub(crate) fn owned(&mut self, name: &str, bytes: Cow<'_, [u8]>) -> String {
        match bytes {
            Cow::Borrowed(bytes) => self.text(name, bytes).into_owned(),
            Cow::Owned(bytes) => String::from_utf8(bytes)
                .unwrap_or_else(|e| self.text(name, e.as_bytes()).into_owned()),
        }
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
