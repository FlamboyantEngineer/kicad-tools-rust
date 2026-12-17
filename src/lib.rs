//! Reads KiCad files into the format-neutral [`ecad_model`].
//!
//! - [`read_board`]: `.kicad_pcb` boards;
//! - [`read_footprint`]: `.kicad_mod` footprints;
//! - [`read_schematic`]: `.kicad_sch` schematics, following hierarchical sheets;
//! - [`read_symbol_library`]: `.kicad_sym` symbol libraries.
//!
//! KiCad 6 and later files are supported, including KiCad 9 and 10 net and layer spellings;
//! KiCad 5 boards (`module`, numbered nets) are read on a best-effort basis.

pub mod common;
mod embedded;
pub mod pcb;
pub mod sch;
pub mod sexpr;

use std::fmt;

pub use pcb::{read_board, read_footprint};
pub use sch::{read_schematic, read_schematic_sheet, read_schematic_with, read_symbol_library};

/// Why a file could not be read.
#[derive(Debug)]
pub enum Error {
    /// The text is not a well-formed S-expression.
    Syntax(sexpr::ParseError),
    /// The file is an S-expression but not the expected KiCad document.
    NotKicad {
        /// The expected root keyword.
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
pub fn read_any(file_name: &str, text: &str) -> Result<ecad_model::Design, Error> {
    // Leading `#` comment lines are not part of the document.
    let mut body = text.trim_start();
    while body.starts_with('#') {
        body = body
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .trim_start();
    }
    let head = body
        .trim_start_matches('(')
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .next()
        .unwrap_or("");
    match head {
        "kicad_pcb" => read_board(file_name, text),
        "footprint" | "module" | "kicad_footprint_lib" => read_footprint(file_name, text),
        "kicad_sch" => {
            let mut design = ecad_model::Design::new(ecad_model::SourceFormat::KiCad, file_name);
            let sheet = read_schematic_sheet(file_name, text, &mut design.diagnostics)?;
            let mut schematic = ecad_model::Schematic {
                sheets: vec![sheet.sheet],
                instances: Vec::new(),
            };
            schematic.build_instances();
            design.schematic = Some(schematic);
            Ok(design)
        }
        "kicad_symbol_lib" => read_symbol_library(file_name, text),
        other => Err(Error::NotKicad {
            expected: "kicad_pcb",
            found: other.to_owned(),
        }),
    }
}

/// Reads a KiCad project: the schematic hierarchy and the board that share the project's name.
///
/// `path` may name the `.kicad_pro`, the root `.kicad_sch` or the `.kicad_pcb`. Either half may
/// be missing; a missing half is reported as a diagnostic.
///
/// # Errors
///
/// Fails when neither a schematic nor a board can be read.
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
/// returns their text, or `None` when a file does not exist.
///
/// # Errors
///
/// Fails when neither a schematic nor a board can be read, or one is not a KiCad file.
pub fn read_project_with(
    name: &str,
    mut load: impl FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    // A thin generic shell: the body is compiled once, not once per caller's loader.
    read_project_dyn(name, &mut load)
}

fn read_project_dyn(
    name: &str,
    load: &mut dyn FnMut(&str) -> Option<String>,
) -> Result<ecad_model::Design, Error> {
    use ecad_model::{Design, Diagnostic, SourceFormat};
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let sch_name = format!("{stem}.kicad_sch");
    let pcb_name = format!("{stem}.kicad_pcb");
    let mut design = Design::new(SourceFormat::KiCad, name);
    let mut found = false;
    if let Some(text) = load(&sch_name) {
        let sch = sch::read_schematic_dyn(&sch_name, &text, load)?;
        design.schematic = sch.schematic;
        if let (Some(schematic), Some(pro)) = (
            design.schematic.as_mut(),
            load(&format!("{stem}.kicad_pro")),
        ) && let Some(ratio) = project_number(&pro, "text_offset_ratio")
        {
            for sheet in &mut schematic.sheets {
                sheet.label_offset_ratio = Some(ratio);
            }
        }
        design.diagnostics.extend(sch.diagnostics);
        design.source.version = sch.source.version;
        found = true;
    } else {
        design.diagnostics.push(Diagnostic::info(
            "kicad.project.no-schematic",
            "the project has no schematic",
        ));
    }
    if let Some(text) = load(&pcb_name) {
        let pcb = pcb::read_board(&pcb_name, &text)?;
        design.board = pcb.board;
        design.diagnostics.extend(pcb.diagnostics);
        if design.source.version.is_none() {
            design.source.version = pcb.source.version;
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

/// The first number stored under `key` in a `.kicad_pro` (JSON) file.
fn project_number(pro: &str, key: &str) -> Option<f64> {
    let quoted = format!("\"{key}\"");
    let rest = &pro[pro.find(&quoted)? + quoted.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}
