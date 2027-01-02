//! Which files a project uses, and reading it from files that are held as bytes.

use std::borrow::Cow;
use std::collections::BTreeMap;

use ecad_model::Diagnostic;
use ecad_model::files::{Loaded, SourceFiles, Tracked};

use crate::json::Json;
use crate::sch::{self, RootSheet};
use crate::{Error, ReadBoard, ReadOptions, files};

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
    read_project_from_with(name, files, &ReadOptions::default())
}

/// [`read_project_from`] with options.
///
/// # Errors
///
/// The same as [`read_project_from`].
pub fn read_project_from_with(
    name: &str,
    files: &mut dyn SourceFiles,
    options: &ReadOptions,
) -> Result<Loaded, Error> {
    read_tracked(name, ReadBoard::Always, options, files)
}

/// [`read_project_from`] for the schematic alone: sheets, their names and pages. The board, often the
/// largest file by far, and its rules are not asked for.
///
/// # Errors
///
/// When there is no schematic, or its root cannot be loaded or is not a KiCad schematic.
pub fn read_project_sheets_from(name: &str, files: &mut dyn SourceFiles) -> Result<Loaded, Error> {
    read_tracked(name, ReadBoard::Never, &ReadOptions::default(), files)
}

fn read_tracked(
    name: &str,
    read_board: ReadBoard,
    options: &ReadOptions,
    files: &mut dyn SourceFiles,
) -> Result<Loaded, Error> {
    let mut files = Tracked::new(files);
    let design = crate::read_project_dyn(name, read_board, options, &mut files)?;
    Ok(files.loaded(design))
}

/// Finds the files of a project without reading what is in them: only the project file and the names
/// of the sheets in each sheet.
///
/// `name` is as for [`read_project_with`](crate::read_project_with), and `project` is the content of the
/// `.kicad_pro` when there is one. `exists` is asked for the board, which is not loaded. `sheets_in` gives what
/// [`sheet_files`](crate::sch::sheet_files) gives for the sheet at a path, or `None` when it is not there or
/// cannot be read: a program that reads the same sheets often can keep these names.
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
///     None,
///     |path| files.contains_key(path),
///     |path| files.get(path).map(|text| kicad_tools::sch::sheet_files(text)),
/// );
/// assert_eq!(found.board.as_deref(), Some("demo.kicad_pcb"));
/// assert_eq!(found.sheets, ["demo.kicad_sch", "sheets/power.kicad_sch"]);
/// ```
pub fn project_files<N: AsRef<str>, L: IntoIterator<Item = N>>(
    name: &str,
    project: Option<&[u8]>,
    exists: impl FnOnce(&str) -> bool,
    mut sheets_in: impl FnMut(&str) -> Option<L>,
) -> ProjectFiles {
    let mut children = |path: &str| {
        let names = sheets_in(path)?.into_iter();
        Some(names.map(|n| n.as_ref().to_owned()).collect())
    };
    let mut out = project_sheets(name, project, &mut children);
    let board = format!("{}.kicad_pcb", stem(name));
    out.board = exists(&board).then_some(board);
    out
}

fn project_sheets(
    name: &str,
    project: Option<&[u8]>,
    children: &mut dyn FnMut(&str) -> Option<Vec<String>>,
) -> ProjectFiles {
    let (listed, own) = roots_in(name, project);
    let folder = sch::folder_of(name);
    let mut out = ProjectFiles::default();
    sch::sheet_paths(&folder, &listed, children, &mut out);
    if out.sheets.is_empty() {
        sch::sheet_paths(&folder, &own, children, &mut out);
    }
    out
}

pub(crate) fn roots_in(name: &str, project: Option<&[u8]>) -> (Vec<RootSheet>, [RootSheet; 1]) {
    let project = project.and_then(|bytes| Json::parse(&String::from_utf8_lossy(bytes)));
    roots(project.as_ref(), stem(name))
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
            // A nil UUID leaves the root sheet's own ID in force.
            uuid: text("uuid").filter(|u| u.bytes().any(|b| b != b'0' && b != b'-')),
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
            .in_file(name)
        }));
    }
}
