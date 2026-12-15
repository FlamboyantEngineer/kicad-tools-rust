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
pub mod pcb;
pub mod sch;
pub mod sexpr;

use std::fmt;

pub use pcb::{read_board, read_footprint};
pub use sch::{read_schematic, read_schematic_sheet, read_symbol_library};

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
    let head = text
        .trim_start()
        .trim_start_matches('(')
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .next()
        .unwrap_or("");
    match head {
        "kicad_pcb" => read_board(file_name, text),
        "footprint" | "module" => read_footprint(file_name, text),
        "kicad_sch" => {
            let mut design = ecad_model::Design::new(ecad_model::SourceFormat::KiCad, file_name);
            let sheet = read_schematic_sheet(file_name, text, &mut design.diagnostics)?;
            design.schematic = Some(ecad_model::Schematic {
                sheets: vec![sheet.sheet],
            });
            Ok(design)
        }
        "kicad_symbol_lib" => read_symbol_library(file_name, text),
        other => Err(Error::NotKicad {
            expected: "kicad_pcb",
            found: other.to_owned(),
        }),
    }
}
