//! Changes symbol libraries and library tables in place.
//!
//! Every function takes the text of a file and returns its new text; what is not changed keeps
//! its exact spelling, including entries this crate does not understand. A footprint library is
//! a `.pretty` directory with one file per footprint, so [`crate::write::footprint`] is enough
//! for it.

use std::fmt::Write as _;

use ecad_model::schematic::SchSymbol;

use crate::sexpr::{ParseError, RootLists, root_keyword, root_lists};
use crate::write::{self, SYMBOL_VERSION, quote};

/// Why a library or table could not be changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryError {
    /// The text is not well-formed.
    Syntax(ParseError),
    /// The text is another kind of file.
    WrongFile {
        /// The expected root keyword.
        expected: &'static str,
        /// The root keyword found.
        found: String,
    },
    /// The library already has a symbol of this name.
    Exists(String),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => e.fmt(f),
            Self::WrongFile { expected, found } => {
                write!(f, "expected a `{expected}` document, found `{found}`")
            }
            Self::Exists(name) => write!(f, "the library already has a symbol named {name}"),
        }
    }
}

impl std::error::Error for LibraryError {}

impl From<ParseError> for LibraryError {
    fn from(e: ParseError) -> Self {
        Self::Syntax(e)
    }
}

/// Adds `symbol` to the `.kicad_sym` library `text`, or to a new library when there is none.
///
/// A symbol of the same name is replaced when `replace` is set.
///
/// # Errors
/// When `text` is not a symbol library, or the name is taken and `replace` is not set.
pub fn put_symbol(
    text: Option<&str>,
    symbol: &SchSymbol,
    replace: bool,
) -> Result<String, LibraryError> {
    let Some(text) = text else {
        let mut o = format!("(kicad_symbol_lib\n\t(version {SYMBOL_VERSION})\n");
        o.push_str("\t(generator \"kicad-tools\")\n\t(generator_version \"9.0\")\n");
        o.push_str(&write::symbol(symbol, SYMBOL_VERSION));
        o.push_str(")\n");
        return Ok(o);
    };
    let root = read_root(text, "kicad_symbol_lib")?;
    let name = symbol
        .lib_id
        .rsplit_once(':')
        .map_or(symbol.lib_id.as_str(), |(_, n)| n);
    let version = root
        .lists
        .iter()
        .find(|(_, n)| n.is("version"))
        .and_then(|(_, n)| n.arg_str(0))
        .and_then(|v| v.parse().ok())
        .unwrap_or(SYMBOL_VERSION);
    let entry = write::symbol(symbol, version);
    let old = root
        .lists
        .iter()
        .find(|(_, n)| n.is("symbol") && n.arg_str(0) == Some(name));
    match old {
        Some(_) if !replace => Err(LibraryError::Exists(name.to_owned())),
        Some((range, _)) => Ok(format!(
            "{}{}{}",
            &text[..range.start],
            entry.trim(),
            &text[range.end..]
        )),
        None => Ok(insert(text, root.end, &entry)),
    }
}

/// The names of the symbols in the `.kicad_sym` library `text`, in file order.
///
/// # Errors
/// When `text` is not a symbol library.
pub fn symbol_names(text: &str) -> Result<Vec<String>, LibraryError> {
    Ok(read_root(text, "kicad_symbol_lib")?
        .lists
        .iter()
        .filter(|(_, n)| n.is("symbol"))
        .filter_map(|(_, n)| n.arg_str(0).map(str::to_owned))
        .collect())
}

/// What a library or library table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    /// Symbols: `.kicad_sym` files, listed in `sym-lib-table`.
    Symbol,
    /// Footprints: `.pretty` directories, listed in `fp-lib-table`.
    Footprint,
}

impl LibraryKind {
    /// The file name of a project's table of such libraries.
    pub fn table_name(self) -> &'static str {
        match self {
            Self::Symbol => "sym-lib-table",
            Self::Footprint => "fp-lib-table",
        }
    }

    fn root(self) -> &'static str {
        match self {
            Self::Symbol => "sym_lib_table",
            Self::Footprint => "fp_lib_table",
        }
    }
}

/// One library of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRow {
    /// The nickname symbols and footprints refer to.
    pub name: String,
    /// Where the library is, with variables such as `${KIPRJMOD}` unexpanded.
    pub uri: String,
}

/// The libraries listed in the table `text`.
///
/// # Errors
/// When `text` is not a table of this kind.
pub fn table_rows(text: &str, kind: LibraryKind) -> Result<Vec<TableRow>, LibraryError> {
    Ok(rows(&read_root(text, kind.root())?).collect())
}

fn rows(table: &RootLists) -> impl Iterator<Item = TableRow> {
    let rows = table.lists.iter().filter(|(_, n)| n.is("lib"));
    rows.map(|(_, n)| TableRow {
        name: n.value("name").unwrap_or_default().to_owned(),
        uri: n.value("uri").unwrap_or_default().to_owned(),
    })
}

/// Adds a KiCad library to the table `text`, or to a new table when there is none. Returns
/// `None` when the table already lists the nickname.
///
/// # Errors
/// When `text` is not a table of this kind.
pub fn put_table_row(
    text: Option<&str>,
    kind: LibraryKind,
    row: &TableRow,
) -> Result<Option<String>, LibraryError> {
    let mut entry = String::new();
    let _ = writeln!(
        entry,
        "  (lib (name {})(type \"KiCad\")(uri {})(options \"\")(descr \"\"))",
        quote(&row.name),
        quote(&row.uri)
    );
    let Some(text) = text else {
        return Ok(Some(format!("({}\n  (version 7)\n{entry})\n", kind.root())));
    };
    let table = read_root(text, kind.root())?;
    if rows(&table).any(|r| r.name == row.name) {
        return Ok(None);
    }
    Ok(Some(insert(text, table.end, &entry)))
}

/// `entry` put on lines of its own before the closing parenthesis at `end`.
fn insert(text: &str, end: usize, entry: &str) -> String {
    let head = text[..end].trim_end_matches([' ', '\t']);
    let gap = if head.ends_with('\n') { "" } else { "\n" };
    format!("{head}{gap}{entry}{}", &text[end..])
}

/// The lists of a file whose root is `expected`.
fn read_root<'t>(text: &'t str, expected: &'static str) -> Result<RootLists<'t>, LibraryError> {
    let found = root_keyword(text);
    if found == expected {
        return Ok(root_lists(text)?);
    }
    Err(LibraryError::WrongFile {
        expected,
        found: found.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use ecad_model::schematic::{SimModel, SimNode};

    use super::*;

    fn named(name: &str, value: &str) -> SchSymbol {
        SchSymbol {
            lib_id: name.into(),
            value: value.into(),
            unit: 1,
            ..SchSymbol::default()
        }
    }

    #[test]
    fn adds_and_replaces_symbols_and_keeps_the_rest() {
        let one = put_symbol(None, &named("A", "1"), false).unwrap();
        // An entry with spelling and tokens this crate would not write.
        let odd = "(symbol \"ODD ) (\"   (future_token \"\\\"\" 1)\n\n  )";
        let end = one.rfind(')').unwrap();
        let two = format!("{}{odd}\n)\n", &one[..end]);
        let three = put_symbol(Some(&two), &named("B", "2"), false).unwrap();
        assert!(three.contains(odd));
        assert_eq!(symbol_names(&three).unwrap(), ["A", "ODD ) (", "B"]);
        assert_eq!(
            put_symbol(Some(&three), &named("A", "3"), false),
            Err(LibraryError::Exists("A".into()))
        );
        let four = put_symbol(Some(&three), &named("Lib:A", "3"), true).unwrap();
        assert!(four.contains(odd));
        assert_eq!(symbol_names(&four).unwrap(), ["A", "ODD ) (", "B"]);
        let read = crate::read_symbol_library("l.kicad_sym", &four).unwrap();
        assert_eq!(read.symbols[0].value, "3");
    }

    #[test]
    fn writes_the_simulation_model_as_fields() {
        let node = |name: &str, pin: Option<&str>| SimNode {
            name: name.into(),
            pin: pin.map(Into::into),
        };
        let mut s = named("A", "1");
        s.properties.insert("Sim.Type".into(), "old".into());
        s.simulation = Some(SimModel {
            name: "AMP".into(),
            kind: "SUBCKT".into(),
            nodes: vec![
                node("in", Some("3")),
                node("temp", None),
                node("out", Some("1")),
            ],
            params: vec![("G".into(), "10k".into()), ("F".into(), "{2 * 3}".into())],
            file: "lib/AMP.ckt".into(),
            text: ".subckt AMP in temp out G=1 F=1\n.ends\n".into(),
            ..SimModel::default()
        });
        let text = put_symbol(None, &s, false).unwrap();
        let read = crate::read_symbol_library("l.kicad_sym", &text).unwrap();
        let sim: Vec<(&str, &str)> = read.symbols[0]
            .properties
            .iter()
            .filter(|(k, _)| k.starts_with("Sim."))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            sim,
            [
                ("Sim.Device", "SUBCKT"),
                ("Sim.Library", "lib/AMP.ckt"),
                ("Sim.Name", "AMP"),
                ("Sim.Params", "G=10k F=\"{2 * 3}\""),
                ("Sim.Pins", "3=in 1=out"),
            ]
        );
    }

    #[test]
    fn refuses_other_files() {
        assert_eq!(
            put_symbol(Some("(kicad_pcb)"), &named("A", ""), false),
            Err(LibraryError::WrongFile {
                expected: "kicad_symbol_lib",
                found: "kicad_pcb".into()
            })
        );
        assert!(matches!(
            put_symbol(Some("(kicad_symbol_lib (symbol"), &named("A", ""), false),
            Err(LibraryError::Syntax(_))
        ));
    }

    #[test]
    fn lists_a_library_once() {
        let row = TableRow {
            name: "Parts".into(),
            uri: "${KIPRJMOD}/lib/Parts.pretty".into(),
        };
        let kind = LibraryKind::Footprint;
        let new = put_table_row(None, kind, &row).unwrap().unwrap();
        assert_eq!(table_rows(&new, kind).unwrap(), std::slice::from_ref(&row));
        assert_eq!(put_table_row(Some(&new), kind, &row), Ok(None));
        let other = TableRow {
            name: "More".into(),
            ..row
        };
        let both = put_table_row(Some(&new), kind, &other).unwrap().unwrap();
        assert_eq!(table_rows(&both, kind).unwrap().len(), 2);
        assert_eq!(
            table_rows(&both, LibraryKind::Symbol),
            Err(LibraryError::WrongFile {
                expected: "sym_lib_table",
                found: "fp_lib_table".into()
            })
        );
    }
}
