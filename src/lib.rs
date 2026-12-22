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
//! - [`library`]: puts symbols into libraries, and libraries into a project's tables;
//! - `ipc` (feature `ipc`, native only): tells a running KiCad about changed libraries.
//!
//! These functions return text and never write files.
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

pub mod common;
mod embedded;
#[cfg(all(feature = "ipc", not(target_family = "wasm")))]
pub mod ipc;
mod json;
pub mod library;
mod links;
#[cfg(all(feature = "live", not(target_family = "wasm")))]
pub mod live;
pub mod pcb;
mod rules;
pub mod sch;
pub mod sexpr;
pub mod write;

use std::fmt;

pub use pcb::{read_board, read_footprint, read_footprints};
pub use sch::{read_schematic, read_schematic_sheet, read_schematic_with, read_symbol_library};

/// Compiles and runs the examples of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

/// Why a file could not be read.
#[derive(Debug)]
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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Syntax(e) => e.fmt(f),
            Error::NotKicad { expected, found } => {
                write!(f, "expected a `{expected}` document, found `{found}`")
            }
            Error::Io(path, e) => write!(f, "cannot read {path}: {e}"),
        }
    }
}

impl std::error::Error for Error {}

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
    match sexpr::root_keyword(text) {
        "kicad_pcb" => read_board(file_name, text),
        "footprint" | "module" => read_footprint(file_name, text),
        // A footprint library file may hold several footprints.
        "kicad_footprint_lib" => read_footprints(file_name, text),
        "kicad_sch" => {
            let root = sch::RootSheet {
                file: file_name.to_owned(),
                ..sch::RootSheet::default()
            };
            let project = sch::ProjectText::default();
            sch::read_hierarchy(file_name, &[root], &project, false, &mut |_| {
                Some(text.to_owned())
            })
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

/// Reads a KiCad project: the schematic hierarchy and the board that share the project's name.
///
/// `path` may name the `.kicad_pro`, the root `.kicad_sch` or the `.kicad_pcb`. Either half may
/// be missing; a missing half is reported as a diagnostic. The schematic's roots are the
/// project file's top-level sheets (KiCad 10), else `<project>.kicad_sch`; the project's text
/// variables are expanded in sheet texts, title blocks and symbol fields while reading.
///
/// # Errors
///
/// Fails when there is neither a schematic nor a board, or when the root sheet or the board is
/// present but is not a well-formed KiCad file.
///
/// # Examples
///
/// ```
/// let design = kicad_tools::read_project("docs/samples/sensor-module.kicad_pro".as_ref())?;
/// assert!(design.board.is_some() && design.schematic.is_some());
/// # Ok::<(), kicad_tools::Error>(())
/// ```
pub fn read_project(path: &std::path::Path) -> Result<ecad_model::Design, Error> {
    let dir = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    read_project_with(&name, |rel| std::fs::read_to_string(dir.join(rel)).ok()).map_err(|e| match e
    {
        Error::Io(_, io) => Error::Io(path.display().to_string(), io),
        other => other,
    })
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
    read_project_dyn(name, &mut load)
}

/// Largest `text_offset_ratio` of a project, in text heights: more only moves labels off the sheet.
const MAX_TEXT_OFFSET_RATIO: f64 = 10.0;

fn read_project_dyn(
    name: &str,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    use ecad_model::{Design, Diagnostic, SourceFormat, Variant};
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let pcb_name = format!("{stem}.kicad_pcb");
    let mut design = Design::new(SourceFormat::KiCad, name);
    let project = load(&format!("{stem}.kicad_pro")).and_then(|text| {
        let parsed = json::Json::parse(&text);
        if parsed.is_none() {
            design.diagnostics.push(Diagnostic::warning(
                "kicad.project.invalid-project-file",
                format!("{stem}.kicad_pro is not valid JSON; its settings are ignored"),
            ));
        }
        parsed
    });
    // KiCad 10 projects may list several top-level sheets; older ones have one root named
    // after the project.
    let dir = stem.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
    let mut roots: Vec<sch::RootSheet> = project
        .as_ref()
        .and_then(|p| p.path(&["schematic", "top_level_sheets"]))
        .map(json::Json::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            let file = entry.get("filename")?.as_str()?.trim();
            if file.is_empty() {
                return None;
            }
            Some(sch::RootSheet {
                file: sch::resolve_path(dir, file),
                uuid: entry
                    .get("uuid")
                    .and_then(json::Json::as_str)
                    .map(str::to_owned),
                name: entry
                    .get("name")
                    .and_then(json::Json::as_str)
                    .map(str::to_owned),
            })
        })
        .collect();
    if roots.is_empty() {
        roots.push(sch::RootSheet {
            file: format!("{stem}.kicad_sch"),
            ..sch::RootSheet::default()
        });
    }
    // Text variables are expanded while reading: the model has no place for them.
    let mut variant_names = std::collections::HashSet::new();
    let project_text = sch::ProjectText {
        name: Some(stem.rsplit(['/', '\\']).next().unwrap_or(stem).to_owned()),
        variables: project
            .as_ref()
            .and_then(|p| p.get("text_variables"))
            .map(json::Json::members)
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect(),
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
    match sch::read_hierarchy(name, &roots, &project_text, true, load) {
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
                    design.diagnostics.push(Diagnostic::warning(
                        "kicad.project.unsupported",
                        format!(
                            "text_offset_ratio {ratio:e} is outside 0 to \
                             {MAX_TEXT_OFFSET_RATIO}; {used} is used"
                        ),
                    ));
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
        Err(Error::Io(_, e)) if e.kind() == std::io::ErrorKind::NotFound => {
            design.variants.clone_from(&project_text.variants);
            design.diagnostics.push(Diagnostic::info(
                "kicad.project.no-schematic",
                "the project has no schematic",
            ));
        }
        Err(e) => return Err(e),
    }
    if let Some(text) = load(&pcb_name) {
        let dru = load(&format!("{stem}.kicad_dru"));
        let pcb = pcb::read_board_with(
            &pcb_name,
            &text,
            &project_text,
            project.as_ref(),
            dru.as_deref(),
        )?;
        design.board = pcb.board;
        design.diagnostics.extend(pcb.diagnostics);
        if design.source.version.is_none() {
            design.source.version = pcb.source.version;
            design.source.generator = pcb.source.generator;
        }
        found = true;
    } else {
        design.diagnostics.push(Diagnostic::info(
            "kicad.project.no-board",
            "the project has no board",
        ));
    }
    if found {
        Ok(design)
    } else {
        Err(Error::Io(
            name.to_owned(),
            std::io::Error::from(std::io::ErrorKind::NotFound),
        ))
    }
}
