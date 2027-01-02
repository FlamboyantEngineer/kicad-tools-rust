//! Reads KiCad files into the format-neutral [`ecad_model`], and writes footprints and symbols
//! from it.
//!
//! Every reader returns an [`ecad_model::Design`]. Which parts of it are filled depends on the file:
//!
//! | Function | File | Fills |
//! | --- | --- | --- |
//! | [`read_project`], [`read_project_with`] | `.kicad_pro` and the files beside it | `schematic`, `board`, `variants` |
//! | [`read_board`] | `.kicad_pcb` | `board` |
//! | [`read_schematic`], [`read_schematic_with`] | `.kicad_sch` and its child sheets | `schematic` |
//! | [`read_schematic_sheet`] | One `.kicad_sch` | A [`sch::SheetRead`] instead of a `Design` |
//! | [`read_footprint`], [`read_footprints`] | `.kicad_mod` with one, or with several footprints | `footprints`, one board each |
//! | [`read_symbol_library`] | `.kicad_sym` | `symbols` |
//! | [`read_any`] | Any single file above | As its reader |
//! | [`open_design`] | What [`find_designs`] finds in a folder or an upload | As its reader |
//!
//! ```
//! let design = kicad_tools::read_project("docs/samples/sensor-module.kicad_pro".as_ref())?;
//! assert!(design.diagnostics.is_empty());
//! let board = design.board.expect("a board");
//! assert!(board.net_by_name("+3V3").is_some());
//! let sheets = design.schematic.expect("a schematic").sheets;
//! assert!(sheets[0].symbols.iter().any(|symbol| symbol.designator == "U1"));
//! # Ok::<(), kicad_tools::Error>(())
//! ```
//!
//! Only a file that is not KiCad's, or not well-formed, is an [`Error`]. What a reader does not know
//! or the model cannot hold is left out and listed in `Design::diagnostics`.
//!
//! # Writing
//!
//! - [`write`](mod@write): a footprint file, or one symbol, as text;
//! - [`pcb::change_stackup`]: the stack-up of a board file, changed in place;
//! - `edit` (feature `edit`): tracks, vias and places of parts of a board, and fields of the parts of a sheet;
//! - [`library`]: puts symbols into libraries, and libraries into a project's tables;
//! - `ipc` (feature `ipc`, native only): tells a running KiCad about changed libraries;
//! - `simulation` (feature `simulation`): the settings, analyses and plotted signals of the circuit simulator;
//! - `live` (feature `live`, native only): the board and schematic open in KiCad.
//!
//! These functions return text and never write files. Only `edit::BoardFile`, `edit::change_fields_in_file` and
//! [`library_project`] do, which renames, moves and deletes libraries with all that use them.
//!
//! # Lower level
//!
//! [`sexpr`] parses the files, [`common`] converts what boards and schematics share, and [`pcb`] and
//! [`sch`] hold the readers. They are public for tools that need a detail the model has no place for.
//!
//! # Versions
//!
//! KiCad 6 and later files are supported, including KiCad 9 and 10 net and layer spellings;
//! KiCad 5 boards (`module`, numbered nets) are read on a best-effort basis. The folder `specs` of
//! the repository specifies every reader and writer.

#![cfg_attr(
    not(test),
    warn(
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::unwrap_in_result,
        clippy::unwrap_used
    )
)]

pub mod common;
mod designs;
#[cfg(feature = "edit")]
pub mod edit;
mod embedded;
mod extract;
mod faults;
pub mod files;
#[cfg(not(target_family = "wasm"))]
pub mod install;
#[cfg(all(feature = "ipc", not(target_family = "wasm")))]
pub mod ipc;
mod json;
pub mod library;
pub mod library_project;
mod links;
#[cfg(all(feature = "ipc", not(target_family = "wasm")))]
pub mod live;
pub mod models;
mod notes;
pub mod paths;
pub mod pcb;
mod project;
mod rules;
pub mod sch;
pub mod sexpr;
#[cfg(feature = "simulation")]
pub mod simulation;
pub mod write;

use std::fmt;
use std::path::Path;

use ecad_model::files::Folder;

pub use designs::{DesignOptions, find_designs, find_designs_with, open_design};
pub use pcb::{
    ReadOptions, read_board, read_board_with, read_footprint, read_footprints, read_footprints_with,
};
pub use project::{
    ProjectFiles, project_files, read_project_from, read_project_from_with,
    read_project_sheets_from,
};
pub use rules::{design_rules, wildcard};
pub use sch::{read_schematic, read_schematic_sheet, read_schematic_with, read_symbol_library};

/// Compiles and runs the examples of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

/// Why a file could not be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The text is not a well-formed S-expression.
    Syntax(sexpr::ParseError),
    /// The file is an S-expression but not the expected KiCad document.
    NotKicad {
        /// The expected root keyword; from [`read_any`] the list of them.
        expected: &'static str,
        /// The root keyword found.
        found: String,
    },
    /// A file could not be loaded.
    Io(String, std::io::Error),
    /// The project has neither a schematic nor a board. Holds the path that it was opened by.
    NoDocuments(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(e) => e.fmt(f),
            Error::NotKicad { expected, found } => {
                write!(f, "expected a `{expected}` document, found `{found}`")
            }
            Error::Io(path, e) => write!(f, "cannot read {path}: {e}"),
            Error::NoDocuments(path) => {
                let stem = path
                    .rsplit_once('.')
                    .map_or(path.as_str(), |(stem, _)| stem);
                write!(
                    f,
                    "the project has no schematic or board: neither {stem}.kicad_sch nor {stem}.kicad_pcb exists"
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Syntax(e) => Some(e),
            Error::NotKicad { .. } | Error::NoDocuments(_) => None,
            Error::Io(_, e) => Some(e),
        }
    }
}

impl Error {
    /// Adds the line of `text` that this error is about to `note`, when it is known.
    pub(crate) fn place(&self, text: &str, note: ecad_model::Diagnostic) -> ecad_model::Diagnostic {
        match self {
            Error::Syntax(e) => note.on_line(sexpr::line_at(text, e.offset)),
            Error::NotKicad { .. } | Error::Io(..) | Error::NoDocuments(_) => note,
        }
    }
}

impl From<sexpr::ParseError> for Error {
    fn from(e: sexpr::ParseError) -> Self {
        Error::Syntax(e)
    }
}

/// Reads any supported KiCad file, choosing the reader from the root keyword.
///
/// Schematic sheets referenced by a `.kicad_sch` are not followed; use [`read_schematic`] for
/// that.
///
/// # Errors
///
/// Fails when the text is not a KiCad board, footprint, schematic or symbol library.
///
/// # Examples
///
/// ```
/// let path = "docs/samples/parts.kicad_sym";
/// let design = kicad_tools::read_any(path, &std::fs::read_to_string(path)?)?;
/// assert!(design.symbols.iter().any(|symbol| symbol.lib_id == "SENSOR-QFN16"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn read_any(file_name: &str, text: &str) -> Result<ecad_model::Design, Error> {
    read_any_with(file_name, text, &ReadOptions::default())
}

fn read_any_with(
    file_name: &str,
    text: &str,
    options: &ReadOptions,
) -> Result<ecad_model::Design, Error> {
    match sexpr::root_keyword(text) {
        "kicad_pcb" => read_board_with(file_name, text, options),
        "footprint" | "module" | "kicad_footprint_lib" => {
            read_footprints_with(file_name, text, options)
        }
        "kicad_sch" => {
            let root = sch::RootSheet {
                file: file_name.to_owned(),
                ..sch::RootSheet::default()
            };
            let project = sch::ProjectText::default();
            sch::read_hierarchy(file_name, &[root], &project, false, &mut |_| {
                Some(text.to_owned())
            })
            .map_err(|(e, _)| e)
        }
        "kicad_symbol_lib" => read_symbol_library(file_name, text),
        other => {
            let mut found = other.to_owned();
            if found.is_empty() {
                // An empty or unbalanced text is a syntax error, as for the other readers.
                sexpr::parse(text)?;
                found = sexpr::first_word(text);
            }
            Err(Error::NotKicad {
                expected: "kicad_pcb, footprint, kicad_sch or kicad_symbol_lib",
                found,
            })
        }
    }
}

/// [`read_any`] for the bytes of a file. Those that are no UTF-8, as in files of old programs, are replaced,
/// with the warning `kicad.project.invalid-text`.
///
/// # Errors
///
/// The same as [`read_any`].
///
/// # Examples
///
/// ```
/// let bytes = b"(footprint \"C\" (descr \"10 \xb5F\"))";
/// let design = kicad_tools::read_any_bytes("C.kicad_mod", bytes)?;
/// assert_eq!(design.footprints.len(), 1);
/// assert_eq!(design.diagnostics[0].code, "kicad.project.invalid-text");
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_any_bytes(file_name: &str, bytes: &[u8]) -> Result<ecad_model::Design, Error> {
    read_bytes(file_name, bytes, |text| read_any(file_name, text))
}

fn read_bytes(
    path: &str,
    bytes: &[u8],
    read: impl FnOnce(&str) -> Result<ecad_model::Design, Error>,
) -> Result<ecad_model::Design, Error> {
    let mut decoder = project::Decoder::default();
    let mut design = read(&decoder.text(path, bytes))?;
    // A document listed inside a folder keeps its file name, but each note names the full path.
    if design.source.file_name != path {
        for note in &mut design.diagnostics {
            note.file = Some(path.to_owned());
        }
    }
    decoder.report(&mut design.diagnostics);
    Ok(design)
}

/// Reads a KiCad project: the schematic hierarchy and the board that share the project's name.
///
/// `path` may name the `.kicad_pro`, the root `.kicad_sch` or the `.kicad_pcb`. Either half may
/// be missing; a missing half is reported as a diagnostic. The schematic's roots are the
/// project file's top-level sheets (KiCad 10), else, or when none of them exists,
/// `<project>.kicad_sch`; the project's text variables are expanded in sheet texts, title blocks and symbol fields
/// while reading.
///
/// # Errors
///
/// Fails when there is neither a schematic nor a board, or when the first root sheet or the board
/// is present but cannot be read or is not a well-formed KiCad file.
///
/// # Examples
///
/// ```
/// let design = kicad_tools::read_project("docs/samples/sensor-module.kicad_pro".as_ref())?;
/// assert!(design.board.is_some() && design.schematic.is_some());
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_project(path: &Path) -> Result<ecad_model::Design, Error> {
    let (mut folder, name) = folder_and_name(path);
    read_project_dyn(
        &name,
        ReadBoard::Always,
        &ReadOptions::default(),
        &mut folder,
    )
    .map_err(|e| with_full_path(path, e))
}

/// The folder of a file as a source, and the file's name in it.
pub(crate) fn folder_and_name(path: &Path) -> (Folder, String) {
    let folder = Folder::new(path.parent().unwrap_or(Path::new("")));
    let name = path.file_name().unwrap_or_default();
    (folder, name.to_string_lossy().into_owned())
}

/// `error` of reading the design at `path`, with the full path of the file in it.
pub(crate) fn with_full_path(path: &Path, error: Error) -> Error {
    match error {
        Error::Io(_, io) if io.kind() == std::io::ErrorKind::NotFound => {
            Error::Io(path.display().to_string(), io)
        }
        Error::NoDocuments(_) => Error::NoDocuments(path.display().to_string()),
        Error::Io(file, io) => {
            let folder = path.parent().unwrap_or(Path::new(""));
            Error::Io(folder.join(file).display().to_string(), io)
        }
        other => other,
    }
}

/// Most folders in the path of a sheet file. Real projects nest a few; a loader that answers by
/// file name alone would else give a sheet that contains itself a new, longer path for ever.
const MAX_SHEET_FOLDERS: usize = 64;
/// Most sheet files of one hierarchy, the number of instances it may have.
const MAX_SHEET_FILES: usize = 1 << 16;
/// Most text of the sheet files of one hierarchy together; each may be loaded under many paths.
const MAX_SHEET_BYTES: usize = 256 << 20;

/// Diagnostic code for a sheet file that is there and cannot be read.
pub(crate) const UNREADABLE_SHEET: &str = "kicad.sch.unreadable-sheet";
/// Diagnostic code for a board of a project that could not be parsed.
pub(crate) const UNREADABLE_BOARD: &str = "kicad.pcb.unreadable-board";
/// Diagnostic code for a top-level sheet that is not there.
pub(crate) const MISSING_ROOT: &str = "kicad.project.missing-sheet";

/// Loads the sheet files of one hierarchy within limits, and remembers the files that exist but
/// could not be loaded: [`sch::read_hierarchy`] can only tell that a file is missing.
struct SheetLoader<'l> {
    load: &'l mut dyn FnMut(&str) -> std::io::Result<Option<String>>,
    files: usize,
    bytes: usize,
    /// The first root's error: nothing was loaded before it.
    root_error: Option<(String, std::io::Error)>,
    failed: std::collections::BTreeMap<String, std::io::Error>,
    refused: std::collections::HashSet<String>,
}

impl<'l> SheetLoader<'l> {
    fn new(load: &'l mut dyn FnMut(&str) -> std::io::Result<Option<String>>) -> Self {
        Self {
            load,
            files: 0,
            bytes: 0,
            root_error: None,
            failed: std::collections::BTreeMap::new(),
            refused: std::collections::HashSet::new(),
        }
    }

    fn load(&mut self, path: &str) -> Option<String> {
        // The first file is the root the caller asked for; it is always read.
        let limited = self.files > 0;
        if limited
            && (self.files >= MAX_SHEET_FILES
                || self.bytes >= MAX_SHEET_BYTES
                || path.split('/').count() > MAX_SHEET_FOLDERS)
        {
            self.refused.insert(path.to_owned());
            return None;
        }
        match (self.load)(path) {
            Ok(text) => {
                let text = text?;
                self.files += 1;
                self.bytes = self.bytes.saturating_add(text.len());
                if limited && self.bytes > MAX_SHEET_BYTES {
                    self.refused.insert(path.to_owned());
                    return None;
                }
                Some(text)
            }
            Err(e) => {
                if limited || self.root_error.is_some() {
                    self.failed.insert(path.to_owned(), e);
                } else {
                    self.root_error = Some((path.to_owned(), e));
                }
                None
            }
        }
    }

    /// Corrects the diagnostics that call a file missing which is there.
    fn correct(mut self, diagnostics: &mut Vec<ecad_model::Diagnostic>) {
        use ecad_model::Diagnostic;
        if self.failed.is_empty() && self.refused.is_empty() {
            return;
        }
        let unreadable = |path: &str, e: &std::io::Error| {
            Diagnostic::error(UNREADABLE_SHEET, format!("{path}: {e}")).in_file(path)
        };
        diagnostics.retain_mut(|d| {
            let missing = [sch::MISSING_SHEET, MISSING_ROOT].contains(&d.code.as_str());
            let Some(path) = d.file.as_deref().filter(|_| missing) else {
                return true;
            };
            if self.refused.contains(path) {
                return false;
            }
            if let Some((path, e)) = self.failed.remove_entry(path) {
                *d = unreadable(&path, &e);
            }
            true
        });
        // Files that no diagnostic called missing.
        diagnostics.extend(self.failed.iter().map(|(path, e)| unreadable(path, e)));
        if !self.refused.is_empty() {
            diagnostics.push(Diagnostic::error(
                "kicad.sch.instance-limit",
                format!(
                    "{} sheet file(s) not read: the hierarchy has more than {MAX_SHEET_FOLDERS} \
                     nested folders, {MAX_SHEET_FILES} files or {} MiB of text",
                    self.refused.len(),
                    MAX_SHEET_BYTES >> 20
                ),
            )
            .times(u32::try_from(self.refused.len()).unwrap_or(u32::MAX)));
        }
    }
}

/// Reads a KiCad project from any file source, such as files held in memory on the web.
///
/// `name` is the file name of the `.kicad_pro`, root `.kicad_sch` or `.kicad_pcb`. `load`
/// receives paths relative to the project's folder (the project files and child sheets) and
/// returns their text, or `None` when a file does not exist. If `name` includes a folder
/// prefix, the requested paths include that folder too.
///
/// # Errors
///
/// Fails when there is neither a schematic nor a board, or when the first root sheet or the board is
/// present but is not a well-formed KiCad file.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
///
/// let files = HashMap::from([(
///     "demo.kicad_pcb",
///     r#"(kicad_pcb (version 20241229) (generator "pcbnew"))"#,
/// )]);
/// let design = kicad_tools::read_project_with("demo.kicad_pro", |path| {
///     files.get(path).map(|text| (*text).to_owned())
/// })?;
/// assert!(design.board.is_some());
/// assert_eq!(design.diagnostics[0].code, "kicad.project.no-schematic");
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_project_with(
    name: &str,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    // A thin generic shell: the body is compiled once, not once per caller's loader.
    let load = &mut |path: &str| Ok(load(path).map(String::into_bytes));
    read_project_dyn(name, ReadBoard::Always, &ReadOptions::default(), load)
}

/// Largest `text_offset_ratio` of a project, in text heights: more only moves labels off the sheet.
const MAX_TEXT_OFFSET_RATIO: f64 = 10.0;

#[derive(Clone, Copy)]
enum ReadBoard {
    Always,
    WithoutSchematic,
    Never,
}

fn read_project_dyn(
    name: &str,
    read_board: ReadBoard,
    options: &ReadOptions,
    source: &mut dyn ecad_model::files::SourceFiles,
) -> Result<ecad_model::Design, Error> {
    use ecad_model::{Design, Diagnostic, SourceFormat, Variant};
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let pcb_name = format!("{stem}.kicad_pcb");
    let mut design = Design::new(SourceFormat::KiCad, name);
    let mut decoder = project::Decoder::default();
    let mut invalid_project = |why: &str| {
        design.diagnostics.push(
            Diagnostic::warning(
                "kicad.project.invalid-project-file",
                format!("{stem}.kicad_pro {why}; its settings are ignored"),
            )
            .in_file(format!("{stem}.kicad_pro")),
        );
    };
    let project_name = format!("{stem}.kicad_pro");
    let project = match source.read(&project_name) {
        Ok(text) => text.and_then(|text| {
            let parsed = json::Json::parse(&decoder.text(&project_name, &text));
            if parsed.is_none() {
                invalid_project("is not valid JSON");
            }
            parsed
        }),
        Err(e) => {
            invalid_project(&format!("cannot be read ({e})"));
            None
        }
    };
    let (listed, own_root) = project::roots(project.as_ref(), stem);
    // Text variables are expanded while reading: the model has no place for them.
    let mut variant_names = std::collections::HashSet::new();
    let project_text = sch::ProjectText {
        name: Some(stem.rsplit(['/', '\\']).next().unwrap_or(stem).to_owned()),
        variables: project::text_variables(project.as_ref()),
        // KiCad 10 project variants: `schematic.variants` = [{"name", "description"}].
        variants: project
            .as_ref()
            .and_then(|p| p.path(&["schematic", "variants"]))
            .map(json::Json::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| {
                let name = v.get("name")?.as_str()?;
                if name.is_empty() || !variant_names.insert(name) {
                    return None;
                }
                let mut variant = Variant::new(name);
                variant.description = v
                    .get("description")
                    .and_then(json::Json::as_str)
                    .filter(|d| !d.is_empty())
                    .map(str::to_owned);
                Some(variant)
            })
            .collect(),
    };
    // KiCad 10 keeps bus aliases in the project, `schematic.bus_aliases` = {name: [members]};
    // when that object is present, KiCad ignores the aliases stored in the sheets.
    let bus_aliases = project
        .as_ref()
        .and_then(|p| p.path(&["schematic", "bus_aliases"]))
        .filter(|aliases| matches!(aliases, json::Json::Object(_)))
        .map(|aliases| {
            let mut map = std::collections::BTreeMap::new();
            for (name, members) in aliases.members() {
                // Labels are compared without their escapes, so the aliases lose them too.
                let name = common::unescape_text(name.trim());
                if name.is_empty() || !matches!(members, json::Json::Array(_)) {
                    continue;
                }
                let members: Vec<String> = members
                    .as_array()
                    .iter()
                    .filter_map(json::Json::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(common::unescape_text)
                    .collect();
                map.insert(name, members);
            }
            map
        });
    let mut found = false;
    // The first document that is there and could not be read. It fails the project only when no other one was read.
    let mut failed = None;
    let mut load_sheet = |path: &str| {
        let text = source.read(path)?;
        Ok(text.map(|text| decoder.owned(path, text)))
    };
    let mut sheets = SheetLoader::new(&mut load_sheet);
    let mut read = |roots: &[sch::RootSheet]| {
        let read = sch::read_hierarchy(name, roots, &project_text, true, &mut |p| sheets.load(p));
        match sheets.root_error.take() {
            Some((file, e)) => Err((Error::Io(file, e), Vec::new())),
            None => read,
        }
    };
    let is_missing =
        |e: &Error| matches!(e, Error::Io(_, e) if e.kind() == std::io::ErrorKind::NotFound);
    let schematic = if listed.is_empty() {
        read(&own_root)
    } else {
        read(&listed).or_else(|(e, notes)| {
            if !is_missing(&e) {
                return Err((e, notes));
            }
            // None of the listed sheets exists, as after renaming the files of a project: the
            // sheet with the project's name is its root.
            let own = read(&own_root);
            let mut seen = std::collections::HashSet::new();
            for root in &listed {
                if seen.insert(root.file.to_ascii_lowercase()) {
                    let text = format!("top-level sheet {} not found", root.file);
                    // Nothing is missing when the own root took its place.
                    let note = match &own {
                        Ok(_) => Diagnostic::info(MISSING_ROOT, text),
                        Err(_) => Diagnostic::warning(MISSING_ROOT, text),
                    };
                    design.diagnostics.push(note.in_file(root.file.as_str()));
                }
            }
            own
        })
    };
    match schematic {
        Ok(sch) => {
            design.schematic = sch.schematic;
            design.variants = sch.variants;
            if let (Some(schematic), Some(aliases)) = (design.schematic.as_mut(), &bus_aliases) {
                for sheet in &mut schematic.sheets {
                    sheet.bus_aliases.clone_from(aliases);
                }
            }
            if let (Some(schematic), Some(ratio)) = (
                design.schematic.as_mut(),
                project
                    .as_ref()
                    .and_then(|p| p.path(&["schematic", "drawing", "text_offset_ratio"]))
                    .and_then(json::Json::as_f64),
            ) {
                let used = if (0.0..=MAX_TEXT_OFFSET_RATIO).contains(&ratio) {
                    ratio
                } else {
                    // The JSON reader gives finite numbers only.
                    let used = ratio.clamp(0.0, MAX_TEXT_OFFSET_RATIO);
                    design.diagnostics.push(
                        Diagnostic::warning(
                            "kicad.project.unsupported",
                            format!(
                                "text_offset_ratio {ratio:e} is outside 0 to \
                             {MAX_TEXT_OFFSET_RATIO}; {used} is used"
                            ),
                        )
                        .in_file(project_name.as_str()),
                    );
                    used
                };
                for sheet in &mut schematic.sheets {
                    sheet.label_offset_ratio = Some(used);
                }
            }
            design.diagnostics.extend(sch.diagnostics);
            design.source.version = sch.source.version;
            design.source.generator = sch.source.generator;
            found = true;
        }
        Err((e, _)) if is_missing(&e) => {
            design.variants.clone_from(&project_text.variants);
            design.diagnostics.push(Diagnostic::info(
                "kicad.project.no-schematic",
                "the project has no schematic",
            ));
        }
        Err((e @ (Error::Syntax(_) | Error::NotKicad { .. }), notes)) => {
            // The board is good without it.
            design.variants.clone_from(&project_text.variants);
            design.diagnostics.extend(notes);
            failed = Some(e);
        }
        Err((e, _)) => return Err(e),
    }
    sheets.correct(&mut design.diagnostics);
    // A listed root can have any extension and the files may have changed since discovery.
    let with_board = match read_board {
        ReadBoard::Always => true,
        ReadBoard::WithoutSchematic => design.schematic.is_none(),
        ReadBoard::Never => false,
    };
    // Before the board, which is lent and has to be done with before another file is read.
    let rules_name = format!("{stem}.kicad_dru");
    let rules = if with_board {
        let text = source.read(&rules_name);
        text.map(|text| text.map(std::borrow::Cow::into_owned))
    } else {
        Ok(None)
    };
    let board = if with_board {
        source
            .read(&pcb_name)
            .map_err(|e| Error::Io(pcb_name.clone(), e))?
    } else {
        None
    };
    if let Some(text) = board {
        let rules = rules.unwrap_or_else(|e| {
            design.diagnostics.push(
                Diagnostic::warning(
                    "kicad.project.invalid-rules-file",
                    format!("{rules_name} cannot be read ({e}); its rules are ignored"),
                )
                .in_file(rules_name.as_str()),
            );
            None
        });
        let rules = rules.map(|text| decoder.owned(&rules_name, text.into()));
        let text = decoder.text(&pcb_name, &text);
        let of_project = pcb::Project {
            text: Some(&project_text),
            settings: project.as_ref(),
            rules: rules.as_deref(),
        };
        match pcb::read_board_of(&pcb_name, &text, &of_project, options) {
            Ok((pcb, _)) => {
                design.board = pcb.board;
                design.source.board_file = pcb.source.board_file;
                design.source.board_version = pcb.source.board_version;
                design.diagnostics.extend(pcb.diagnostics);
                if design.source.version.is_none() {
                    design.source.version = pcb.source.version;
                    design.source.generator = pcb.source.generator;
                }
                found = true;
            }
            Err(e) => {
                let note = Diagnostic::error(UNREADABLE_BOARD, format!("{pcb_name}: {e}"));
                design
                    .diagnostics
                    .push(e.place(&text, note.in_file(pcb_name.as_str())));
                failed.get_or_insert(e);
            }
        }
    } else if with_board {
        design.diagnostics.push(Diagnostic::info(
            "kicad.project.no-board",
            "the project has no board",
        ));
    }
    decoder.report(&mut design.diagnostics);
    if found {
        Ok(design)
    } else {
        Err(failed.unwrap_or_else(|| Error::NoDocuments(name.to_owned())))
    }
}
