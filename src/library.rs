//! Changes symbol libraries and library tables in place.
//!
//! Every function takes the text of a file and returns its new text; what is not changed keeps
//! its exact spelling, including entries this crate does not understand.
//!
//! | To | Use |
//! | --- | --- |
//! | Add symbols, or write them anew | [`put_symbol`], [`put_symbols`] |
//! | Change, rename or remove a symbol | [`update_symbol`], [`remove_symbol`] |
//! | Copy or rename a symbol | [`copy_symbol`], [`replace_symbol`], [`rename_symbol`] |
//! | Change or rename a footprint | [`update_footprint`], [`rename_footprint`] |
//! | Take a symbol or a footprint out of a design | [`extract_symbol`] and [`put_extracted_symbol`], [`extract_footprint`] and [`FootprintFolder::put_text`] |
//! | Find and change what designs use | [`links`], [`relink`] |
//! | List symbols, and the libraries of a table | [`symbol_names`], [`table_rows`] |
//! | Read one symbol, or tell whether it is still the same | [`read_symbol`], [`symbol_text`] |
//! | Read the SPICE model of a symbol from its fields, or make the fields | [`simulation`], [`simulation_fields`] |
//! | List a library in a project, or find its nickname | [`list_library`] |
//! | Add, change or remove a library in a table | [`put_table_row`], [`change_table_row`] |
//! | Read or change a `.pretty` folder, with a file for each footprint | [`read_footprint_folder`], [`FootprintFolder`] |
//! | List a footprint without its 3D models | [`footprint_summary`] |
//!
//! [`put_symbol`] with `replace` writes the whole symbol in this crate's words and carries over
//! what it can. [`update_symbol`] and [`update_footprint`] compare what the reader gave with the
//! changed copy and touch only the difference; a change that does not fit the file is an error.
//!
//! ```
//! use kicad_tools::library::{LibraryKind, TableRow, put_symbol, put_table_row, symbol_names};
//!
//! let path = "docs/samples/parts.kicad_sym";
//! let parts = kicad_tools::read_symbol_library(path, &std::fs::read_to_string(path)?)?;
//! // A new library with one symbol, then a second symbol in the same library.
//! let library = put_symbol(None, &parts.symbols[0], false)?.text;
//! let library = put_symbol(Some(&library), &parts.symbols[1], false)?;
//! assert_eq!(library.item.lib_id, parts.symbols[1].lib_id);
//! assert_eq!(symbol_names(&library.text)?.len(), 2);
//!
//! // List it in the project's `sym-lib-table`.
//! let row = TableRow::new("parts", "${KIPRJMOD}/parts.kicad_sym");
//! let table = put_table_row(None, LibraryKind::Symbol, &row)?.expect("a new row");
//! assert!(put_table_row(Some(&table), LibraryKind::Symbol, &row)?.is_none());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Changing one pin and one pad in place:
//!
//! ```
//! use kicad_tools::library::{update_footprint, update_symbol};
//!
//! let text = std::fs::read_to_string("docs/samples/parts.kicad_sym")?;
//! let mut symbol = kicad_tools::read_symbol_library("", &text)?.symbols.remove(0);
//! symbol.pins[0].name = "IN".into();
//! let changed = update_symbol(&text, &symbol.lib_id.clone(), &symbol)?;
//! assert_eq!(changed.item.pins, symbol.pins);
//!
//! let path = "docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
//! let text = std::fs::read_to_string(path)?;
//! let mut board = kicad_tools::read_footprint(path, &text)?.footprints.remove(0);
//! board.pads[0].size.width += 50_000;
//! let changed = update_footprint(&text, &board)?;
//! assert_eq!(changed.text.lines().count(), text.lines().count());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};

use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component};
use ecad_model::schematic::SchSymbol;

mod folder;
mod listing;

pub use crate::extract::{
    BoardParts, ExtractOptions, Extracted, Pick, SheetParts, extract_footprint, extract_symbol,
};
pub use crate::links::{Link, links, relink};
pub use crate::sch::simulation;
pub use crate::write::simulation_fields;
pub use folder::{
    FolderChange, FootprintFolder, FootprintSummary, footprint_summary, read_footprint_folder,
};
pub(crate) use folder::{add_footprint_file, unreadable_footprint};
pub use listing::{LibraryPlace, Listed, library_uri, list_library, relative_path};

use crate::sch::{normalize_definition, symbol_id};
use crate::sexpr::{Node, ParseError, RootLists, line_at, root_keyword, root_lists};
use crate::write::patch::Unmatched;
use crate::write::{self, NewSymbol, SYMBOL_VERSION, Unmodelled, quote};

/// Why a library or table could not be changed. The variants that `altium_tools` has too mean the same
/// there.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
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
    /// The symbol, footprint or library has no name.
    NoName,
    /// The name has a character that a file name cannot have. Another name helps: [`safe_name`].
    BadName(String),
    /// The library or table already has something of this name.
    Exists(String),
    /// The library or table has nothing of this name.
    Missing(String),
    /// The symbol is derived from another one, which has to be in the library first.
    MissingParent {
        /// The derived symbol.
        symbol: String,
        /// The one it is derived from.
        parent: String,
    },
    /// The change cannot be made in this file; holds the reason.
    Unsupported(String),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => e.fmt(f),
            Self::WrongFile { expected, found } => {
                write!(f, "expected a `{expected}` document, found `{found}`")
            }
            Self::NoName => f.write_str("the name is empty"),
            Self::BadName(name) => write!(f, "{name:?} is no name for a library or an item"),
            Self::MissingParent { symbol, parent } => write!(
                f,
                "{symbol} is derived from {parent}, which has to be in the library first"
            ),
            Self::Exists(name) => write!(f, "there is already something named {name}"),
            Self::Missing(name) => write!(f, "there is nothing named {name}"),
            Self::Unsupported(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for LibraryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Syntax(e) => Some(e),
            Self::WrongFile { .. }
            | Self::NoName
            | Self::BadName(_)
            | Self::Exists(_)
            | Self::Missing(_)
            | Self::MissingParent { .. }
            | Self::Unsupported(_) => None,
        }
    }
}

impl From<ParseError> for LibraryError {
    fn from(e: ParseError) -> Self {
        Self::Syntax(e)
    }
}

impl From<Unmatched> for LibraryError {
    fn from(e: Unmatched) -> Self {
        Self::Unsupported(e.to_string())
    }
}

/// A changed library or footprint file.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Changed<T> {
    /// The new text of the whole file.
    pub text: String,
    /// The changed item as the reader gives it from that text.
    pub item: T,
    /// What was given and the file does not hold, or holds in another way. The codes are in
    /// `specs/LIMITS.md`.
    pub diagnostics: Vec<Diagnostic>,
}

/// Adds `symbol` to the `.kicad_sym` library `text`, or to a new library when there is none.
/// [`write::symbol`] tells how it is written, and [`put_symbols`] adds many at once.
///
/// A symbol of the same name is replaced when `replace` is set. What it holds and [`SchSymbol`]
/// has no place for stays: alternate functions and settings of the pins that are still there,
/// further body styles (if the pins are the same), texts of units after the first, private
/// items, pin maps, embedded files and settings this crate does not know. All else is the new
/// symbol's, so a field that only the old symbol has is gone, which a diagnostic tells.
///
/// # Errors
/// When `text` is not a symbol library, the symbol has no name or an angle that is not finite, or
/// the name is taken and `replace` is not set.
pub fn put_symbol(
    text: Option<&str>,
    symbol: &SchSymbol,
    replace: bool,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let done = put_symbols(text, std::slice::from_ref(symbol), replace)?;
    let mut items = done.item;
    Ok(Changed {
        text: done.text,
        item: items.pop().ok_or(LibraryError::NoName)?,
        diagnostics: done.diagnostics,
    })
}

/// [`put_symbol`] for many symbols, which reads and writes the library once.
///
/// A new library is of version [`SYMBOL_VERSION`] and names this crate as its author. For others start from an
/// empty one, `(kicad_symbol_lib (version 20231120) (generator "my-tool"))`: the symbols are then written for
/// that version.
///
/// # Errors
/// As [`put_symbol`], and when two of `symbols` have the same name. Then none is added.
pub fn put_symbols(
    text: Option<&str>,
    symbols: &[SchSymbol],
    replace: bool,
) -> Result<Changed<Vec<SchSymbol>>, LibraryError> {
    let new = format!(
        "(kicad_symbol_lib\n\t(version {SYMBOL_VERSION})\n\t(generator \"kicad-tools\")\n\
         \t(generator_version \"9.0\")\n)\n"
    );
    let text = text.unwrap_or(&new);
    let root = read_root(text, "kicad_symbol_lib")?;
    let version = version(&root);
    let line_end = write::patch::line_end(text);
    // The last definition of a name is the one that counts.
    let there = root.lists.iter().filter(|(_, n)| n.is("symbol"));
    let there: HashMap<&str, _> = there
        .filter_map(|(range, n)| Some((n.arg_str(0)?, range)))
        .collect();
    let mut names = HashSet::new();
    let mut edits = write::patch::Edits::default();
    let mut added = String::new();
    let mut items = Vec::with_capacity(symbols.len());
    let mut diagnostics = Vec::new();
    for symbol in symbols {
        let id = symbol_id(&symbol.lib_id);
        let name = if there.contains_key(&*id) {
            id
        } else {
            symbol_id(write::base_name(symbol))
        };
        let name = &*name;
        if name.is_empty() {
            return Err(LibraryError::NoName);
        }
        if let Some(what) = write::symbol_not_finite(symbol).new_since(&write::Losses::default()) {
            return Err(LibraryError::Unsupported(format!(
                "a library cannot hold {what}"
            )));
        }
        let old = there.get(name).copied();
        if !names.insert(name.to_owned()) || (old.is_some() && !replace) {
            return Err(LibraryError::Exists(name.to_owned()));
        }
        let new = NewSymbol::of(symbol, name);
        let kept = old.map(|_| Unmodelled::of(text, &root, &new.symbol, name));
        let (entry, lost) = new.write(version, kept.transpose()?);
        items.push(read_entry(&entry, version)?);
        let about = |mut d: Diagnostic| {
            if symbols.len() > 1 {
                d.items.insert(0, name.to_owned());
            }
            d
        };
        diagnostics.extend(lost.into_diagnostics().into_iter().map(about));
        match old {
            Some(range) => {
                let entry = write::patch::with_line_ends(entry, line_end);
                edits.put(range, entry.trim().to_owned())?;
            }
            None => added.push_str(&entry),
        }
    }
    let text = if added.is_empty() {
        edits.apply(text)
    } else {
        edits.apply(&insert(text, root.end, &added))
    };
    Ok(Changed {
        text,
        item: items,
        diagnostics,
    })
}

/// Reads one symbol that is not derived from another.
fn read_entry(entry: &str, version: u32) -> Result<SchSymbol, LibraryError> {
    // Without a version the newest rules hold.
    let version = match version {
        write::NEWEST => String::new(),
        version => format!("(version {version})"),
    };
    let library = format!("(kicad_symbol_lib {version}\n{entry})");
    let read = crate::read_symbol_library("", &library).ok();
    let symbol = read.and_then(|mut design| design.symbols.pop());
    symbol.ok_or_else(|| {
        LibraryError::Unsupported("the symbol does not read as it would be written".to_owned())
    })
}

/// Changes the symbol `name` of the `.kicad_sym` library `text` into `after`, a changed copy of
/// what [`crate::read_symbol_library`] reads. Only what differs is written: fields, pins and
/// drawings that stay the same keep their text, and so does everything this crate does not
/// read. A new `lib_id` renames the symbol, also for the symbols derived from it.
///
/// The value, designator and footprint are taken from their own members, not from `properties`.
/// An item that all units share has to change in each of them. A pin with several pads becomes a pin
/// for each, as [`write::symbol`] does it, and a diagnostic tells of a changed number. What
/// that function leaves out cannot be added here.
///
/// # Errors
/// When there is no such symbol, the new name is empty or taken, or the change is to the pins
/// or drawings of a derived symbol or of one with an alternate body. Removing or renumbering pins
/// fails if the symbol keeps its old `Sim.Pins` mapping or a descendant defines one of its own.
/// The writer also rejects a changed file that would not read as `after`.
pub fn update_symbol(
    text: &str,
    name: &str,
    after: &SchSymbol,
) -> Result<Changed<SchSymbol>, LibraryError> {
    write::patch::symbol(text, name, after)
}

/// One item of a library, and what its reader said about it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Read<T> {
    /// The item.
    pub item: T,
    /// What the item lost or has damaged, and nothing about the others. The lines are those of the library.
    pub diagnostics: Vec<Diagnostic>,
}

/// Reads the symbol `name` of the `.kicad_sym` library `text` as [`crate::read_symbol_library`] does, without
/// the others. Only those it is derived from are read too, and the diagnostics are about these.
///
/// # Errors
/// When `text` is not a symbol library or has no such symbol.
///
/// # Examples
///
/// ```
/// let text = r#"(kicad_symbol_lib (symbol "A" (blob)) (symbol "B" (symbol "B_1_1" (blob))))"#;
/// let read = kicad_tools::library::read_symbol(text, "B")?;
/// assert_eq!(read.item.lib_id, "B");
/// assert_eq!(read.diagnostics[0].code, "kicad.sch.skipped");
/// # Ok::<(), kicad_tools::library::LibraryError>(())
/// ```
pub fn read_symbol(text: &str, name: &str) -> Result<Read<SchSymbol>, LibraryError> {
    read_symbol_report(text, &read_root(text, "kicad_symbol_lib")?, name)
}

/// [`read_symbol`] from a library whose lists are known.
pub(crate) fn read_symbol_of(
    text: &str,
    root: &RootLists<'_>,
    name: &str,
) -> Result<SchSymbol, LibraryError> {
    read_symbol_report(text, root, name).map(|read| read.item)
}

fn read_symbol_report(
    text: &str,
    root: &RootLists<'_>,
    name: &str,
) -> Result<Read<SchSymbol>, LibraryError> {
    let missing = || LibraryError::Missing(name.to_owned());
    let name = &*symbol_id(name);
    let mut small = "(kicad_symbol_lib ".to_owned();
    if let Some((range, _)) = root.lists.iter().find(|(_, n)| n.is("version")) {
        small.push_str(&text[range.clone()]);
    }
    // Where each part begins in the small library and in `text`.
    let mut starts = Vec::new();
    for part in symbol_ranges(root, name) {
        small.push('\n');
        starts.push((small.len(), part.start));
        small.push_str(&text[part]);
    }
    small.push(')');
    let read = crate::read_symbol_library("", &small).map_err(|_| missing())?;
    let mut diagnostics = read.diagnostics;
    for line in diagnostics.iter_mut().filter_map(|d| d.line.as_mut()) {
        let places = starts.iter().rev();
        let mut places = places.map(|&(at, from)| (line_at(&small, at), from));
        if let Some((first, from)) = places.find(|(first, _)| first <= line) {
            *line = line_at(text, from) + (*line - first);
        }
    }
    let item = read.symbols.into_iter().find(|s| s.lib_id == name);
    let item = item.ok_or_else(missing)?;
    Ok(Read { item, diagnostics })
}

/// Where the symbol `name` is in the text of a library, and then those it is derived from. Empty when
/// there is no such symbol.
fn symbol_ranges(root: &RootLists<'_>, name: &str) -> Vec<std::ops::Range<usize>> {
    // The last definition of a name is the one that counts.
    let mut last = HashMap::new();
    let symbols = root.lists.iter().filter(|(_, n)| n.is("symbol"));
    last.extend(symbols.filter_map(|(range, n)| Some((n.arg_str(0)?, (range, n)))));
    let mut next = Some(name);
    let mut out = Vec::new();
    // Taking each out ends a circle too.
    while let Some((range, node)) = next.and_then(|n| last.remove(n)) {
        out.push(range.clone());
        next = node.value("extends");
    }
    out
}

/// The symbol `name` as the `.kicad_sym` library `text` spells it, and after it those it is derived
/// from. It differs when anything in the symbol changed, also what this crate does not read, and stays
/// when another symbol did: to tell later whether the symbol is still the same.
///
/// # Errors
/// When `text` is not a symbol library or has no such symbol.
///
/// # Examples
///
/// ```
/// let library = r#"(kicad_symbol_lib (symbol "A" (new_token 1)) (symbol "B" (extends "A")))"#;
/// let text = kicad_tools::library::symbol_text(library, "B")?;
/// assert_eq!(text, "(symbol \"B\" (extends \"A\"))\n(symbol \"A\" (new_token 1))");
/// # Ok::<(), kicad_tools::library::LibraryError>(())
/// ```
pub fn symbol_text(text: &str, name: &str) -> Result<String, LibraryError> {
    let root = read_root(text, "kicad_symbol_lib")?;
    let ranges = symbol_ranges(&root, &symbol_id(name)).into_iter();
    let parts: Vec<&str> = ranges.map(|range| &text[range]).collect();
    if parts.is_empty() {
        return Err(LibraryError::Missing(name.to_owned()));
    }
    Ok(parts.join("\n"))
}

/// The symbols derived from `name`, directly or through others, that read differently in `after` than in `before`. Both are
/// texts of one library, and `after` holds a change of `name`, whose parts the others take over.
///
/// # Errors
/// When one of them is not a symbol library.
pub fn changed_descendants(
    before: &str,
    after: &str,
    name: &str,
) -> Result<Vec<String>, LibraryError> {
    let old = read_root(before, "kicad_symbol_lib")?;
    let new = read_root(after, "kicad_symbol_lib")?;
    let symbols = old.lists.iter().filter(|(_, n)| n.is("symbol"));
    let named = |(_, n): &(_, Node<'_>)| {
        let parent = n.value("extends").map(|p| symbol_id(p).into_owned());
        Some((symbol_id(n.arg_str(0)?).into_owned(), parent))
    };
    // The last definition of a name is the one that counts.
    let parents: BTreeMap<String, Option<String>> = symbols.filter_map(named).collect();
    let mut found = vec![symbol_id(name).into_owned()];
    let mut at = 0;
    while let Some(parent) = found.get(at).cloned() {
        let children = parents.iter().filter(|(_, p)| p.as_ref() == Some(&parent));
        let new = children.filter(|(n, _)| !found.contains(n));
        let new: Vec<String> = new.map(|(n, _)| n.clone()).collect();
        found.extend(new);
        at += 1;
    }
    let read = |text: &str, root: &RootLists<'_>, name: &str| read_symbol_of(text, root, name).ok();
    let children = found.into_iter().skip(1);
    Ok(children
        .filter(|n| read(before, &old, n) != read(after, &new, n))
        .collect())
}

/// Removes the symbol `name` from the `.kicad_sym` library `text`, with every definition of it
/// when there are several.
///
/// # Errors
/// When there is no such symbol, or another one is derived from it.
pub fn remove_symbol(text: &str, name: &str) -> Result<String, LibraryError> {
    let root = read_root(text, "kicad_symbol_lib")?;
    let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
    let name = &*symbol_id(name);
    let named = |n: &Node<'_>| n.arg_str(0) == Some(name);
    if !symbols().any(|(_, n)| named(n)) {
        return Err(LibraryError::Missing(name.to_owned()));
    }
    let derived = |n: &Node<'_>| n.value("extends") == Some(name);
    if let Some((_, n)) = symbols().find(|(_, n)| derived(n) && !named(n)) {
        return Err(LibraryError::Unsupported(format!(
            "{} is derived from {name}",
            n.arg_str(0).unwrap_or_default()
        )));
    }
    // From the end, so that the places before stay as they are.
    let mut out = text.to_owned();
    for (range, _) in symbols().rev().filter(|(_, n)| named(n)) {
        out = write::patch::without(&out, range);
    }
    Ok(out)
}

/// Changes the footprint in the `.kicad_mod` file `text` into the one `after` holds, a changed
/// copy of what [`crate::read_footprint`] reads. Only what differs is written, as in
/// [`update_symbol`]. New embedded 3D models are stored in the file, whose version stays.
///
/// The text of a field follows its entry in `properties`. Added tracks and vias are written as
/// [`write::footprint`] does it. What that function leaves out cannot be added here.
///
/// # Errors
/// When `text` is not one footprint, `after` has no component or a pad KiCad cannot express, or
/// something changed that the reader and the file do not hold alike, such as the lines of a text
/// box. Also when the changed file would not read as `after`.
pub fn update_footprint(text: &str, after: &Board) -> Result<Changed<Board>, LibraryError> {
    let (text, item) = write::patch::footprint(text, after)?;
    Ok(Changed {
        text,
        item,
        diagnostics: Vec::new(),
    })
}

/// The name of a footprint without its library.
fn base_name(component: &Component) -> &str {
    let name = component.footprint.as_str();
    let library = component.library.as_deref();
    let own = library.and_then(|l| name.strip_prefix(l)?.strip_prefix(':'));
    own.unwrap_or(name)
}

/// Whether a file name can hold `c` on every system KiCad runs on, and KiCad takes it in a name.
fn fits_a_name(c: char) -> bool {
    !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') && !c.is_control()
}

/// Checks a name for a footprint, which is also the name of its file, or for a library.
///
/// # Errors
/// [`LibraryError::NoName`] for a blank one, [`LibraryError::BadName`] for one with a character that a
/// file name cannot have, such as `/`, `:` or `?`.
///
/// # Examples
///
/// ```
/// use kicad_tools::library::check_name;
///
/// assert!(check_name("R_0603 1.6x0.8").is_ok());
/// assert!(check_name("QFN/16").is_err());
/// ```
pub fn check_name(name: &str) -> Result<(), LibraryError> {
    if name.trim().is_empty() {
        return Err(LibraryError::NoName);
    }
    if !name.chars().all(fits_a_name) {
        return Err(LibraryError::BadName(name.to_owned()));
    }
    Ok(())
}

/// `name` with `_` for each character that [`check_name`] refuses, and for a blank name.
///
/// ```
/// assert_eq!(kicad_tools::library::safe_name("QFN/16: 3x3"), "QFN_16_ 3x3");
/// ```
pub fn safe_name(name: &str) -> String {
    let safe = name
        .trim()
        .chars()
        .map(|c| if fits_a_name(c) { c } else { '_' });
    let safe: String = safe.collect();
    if safe.is_empty() {
        "_".to_owned()
    } else {
        safe
    }
}

/// A symbol to copy, for [`copy_symbol`].
#[derive(Debug, Clone, Copy)]
pub struct SymbolCopy<'a> {
    /// The `.kicad_sym` library that has it.
    pub from: &'a str,
    /// Its name there.
    pub name: &'a str,
    /// The library to add it to, which may be the same. `None` for a new one.
    pub into: Option<&'a str>,
    /// Its name in that library.
    pub new_name: &'a str,
}

/// Copies a symbol as it is written, with all this crate does not understand. Returns the text of
/// the library it is added to. A Value field that is the old name becomes the new one.
///
/// # Errors
/// When there is no such symbol, the new name is empty or taken, the symbol is derived from one
/// that the other library does not have, or that library is of an older format than this symbol.
pub fn copy_symbol(copy: &SymbolCopy<'_>) -> Result<String, LibraryError> {
    crate::links::copy_symbol(copy, false)
}

/// [`copy_symbol`], which puts the copy in the place of a symbol of the new name when there is one. Unlike
/// [`put_symbol`] with `replace`, it keeps nothing of the old symbol.
///
/// # Errors
/// As [`copy_symbol`], except for the taken name.
pub fn replace_symbol(copy: &SymbolCopy<'_>) -> Result<String, LibraryError> {
    crate::links::copy_symbol(copy, true)
}

/// Puts the symbol that [`extract_symbol`] gave into the `.kicad_sym` library `text`, or into a new one. One
/// of the same name is replaced when `replace` is set.
///
/// A library of an older format than the sheet keeps its format: the symbol is then written as
/// [`put_symbol`] writes one, and what does not fit is in [`Changed::diagnostics`].
///
/// # Errors
/// When `text` is not a symbol library, or the name is taken and `replace` is not set.
pub fn put_extracted_symbol(
    text: Option<&str>,
    symbol: &Extracted,
    replace: bool,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let into = text.map(|t| read_root(t, "kicad_symbol_lib")).transpose()?;
    let into = into.as_ref().map(version);
    let source = read_root(&symbol.text, "kicad_symbol_lib")?;
    let (mut from, mut diagnostics) = (symbol.text.clone(), Vec::new());
    if let Some(into) = into.filter(|into| version(&source) > *into) {
        let empty = format!("(kicad_symbol_lib\n\t(version {into})\n)\n");
        let read = read_symbol(&symbol.text, &symbol.name)?.item;
        let written = put_symbol(Some(&empty), &read, false)?;
        (from, diagnostics) = (written.text, written.diagnostics);
        let more = crate::extract::not_in_the_model(&symbol.text)?;
        diagnostics.extend(more.into_diagnostics());
    }
    let copy = SymbolCopy {
        from: &from,
        name: &symbol.name,
        into: text,
        new_name: &symbol.name,
    };
    let text = crate::links::copy_symbol(&copy, replace)?;
    Ok(Changed {
        item: read_symbol(&text, &symbol.name)?.item,
        text,
        diagnostics,
    })
}

/// Renames the symbol `name`, with its units and the symbols derived from it. A Value field that is
/// the old name follows.
///
/// # Errors
/// When there is no such symbol, or the new name is empty or taken.
pub fn rename_symbol(text: &str, name: &str, new_name: &str) -> Result<String, LibraryError> {
    crate::links::rename_symbol(text, name, new_name)
}

/// Renames the footprint in the `.kicad_mod` file `text`. A Value field that is the old name
/// follows. The file has to be renamed as well.
///
/// # Errors
/// When `text` is not a footprint or the name is empty.
pub fn rename_footprint(text: &str, name: &str) -> Result<String, LibraryError> {
    crate::links::rename_footprint(text, name)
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

    /// The ending of the name of such a library, without the dot: `kicad_sym` or `pretty`.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Symbol => "kicad_sym",
            Self::Footprint => "pretty",
        }
    }

    /// The ending of the file that holds an item.
    fn item_extension(self) -> &'static str {
        match self {
            Self::Symbol => "kicad_sym",
            Self::Footprint => "kicad_mod",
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
#[non_exhaustive]
pub struct TableRow {
    /// The nickname symbols and footprints refer to.
    pub name: String,
    /// Where the library is, with variables such as `${KIPRJMOD}` unexpanded.
    pub uri: String,
    /// The kind of files: `KiCad`, `Table` for another table, or a format that KiCad converts, such as `Legacy`.
    pub kind: String,
    /// Options for that format, usually empty.
    pub options: String,
    /// One line on the library.
    pub description: String,
    /// KiCad does not load the library, so nothing in it can be placed.
    pub disabled: bool,
    /// KiCad loads the library and does not show it in its lists.
    pub hidden: bool,
}

impl TableRow {
    /// An enabled row for a library of KiCad's own format.
    pub fn new(name: impl Into<String>, uri: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            uri: uri.into(),
            kind: "KiCad".to_owned(),
            options: String::new(),
            description: String::new(),
            disabled: false,
            hidden: false,
        }
    }

    fn read(row: &Node<'_>) -> Self {
        let text = |key: &str| row.value(key).unwrap_or_default().to_owned();
        Self {
            name: text("name"),
            uri: text("uri"),
            kind: text("type"),
            options: text("options"),
            description: text("descr"),
            disabled: row.flag("disabled"),
            hidden: row.flag("hidden"),
        }
    }

    /// The texts of a row with their keywords, in KiCad's order.
    fn texts(&self) -> [(&'static str, &str); 5] {
        [
            ("name", &self.name),
            ("type", &self.kind),
            ("uri", &self.uri),
            ("options", &self.options),
            ("descr", &self.description),
        ]
    }

    fn flags(&self) -> [(&'static str, bool); 2] {
        [("disabled", self.disabled), ("hidden", self.hidden)]
    }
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
    rows.map(|(_, n)| TableRow::read(n))
}

/// Adds a library to the table `text`, or to a new table when there is none. Returns
/// `None` when the table already lists the nickname.
///
/// # Errors
/// When `text` is not a table of this kind.
pub fn put_table_row(
    text: Option<&str>,
    kind: LibraryKind,
    row: &TableRow,
) -> Result<Option<String>, LibraryError> {
    let texts = row
        .texts()
        .map(|(key, value)| format!("({key} {})", quote(value)));
    let flags = row.flags().into_iter().filter(|(_, set)| *set);
    let flags: Vec<String> = flags.map(|(key, _)| format!(" ({key})")).collect();
    let entry = format!("  (lib {}{})\n", texts.concat(), flags.concat());
    let Some(text) = text else {
        return Ok(Some(format!("({}\n  (version 7)\n{entry})\n", kind.root())));
    };
    let table = read_root(text, kind.root())?;
    if rows(&table).any(|r| r.name == row.name) {
        return Ok(None);
    }
    Ok(Some(insert(text, table.end, &entry)))
}

/// Changes the row `name` of the table `text` into `after`, a changed copy of what [`table_rows`] gives, or
/// removes it. What stays the same keeps its spelling. To have KiCad load a library again, clear
/// [`TableRow::disabled`].
///
/// # Errors
/// When `text` is not a table of this kind, has no such row, or has another row of the new name.
pub fn change_table_row(
    text: &str,
    kind: LibraryKind,
    name: &str,
    after: Option<&TableRow>,
) -> Result<String, LibraryError> {
    let table = read_root(text, kind.root())?;
    let find = |name: &str| {
        let mut rows = table.lists.iter().filter(|(_, n)| n.is("lib"));
        rows.find(|(_, n)| n.value("name") == Some(name))
    };
    let (range, before) = find(name).ok_or_else(|| LibraryError::Missing(name.to_owned()))?;
    let Some(after) = after else {
        return Ok(write::patch::without(text, range));
    };
    if after.name.is_empty() {
        return Err(LibraryError::NoName);
    }
    if after.name != name && find(&after.name).is_some() {
        return Err(LibraryError::Exists(after.name.clone()));
    }
    let before = TableRow::read(before);
    let mut row = text[range.clone()].to_owned();
    let changed = |((key, new), (_, old)): ((&'static str, &str), (&str, &str))| {
        (new != old).then(|| (key, Some(format!("({key} {})", quote(new)))))
    };
    let texts = after.texts().into_iter().zip(before.texts());
    let texts = texts.filter_map(changed);
    let flags = after.flags().into_iter().zip(before.flags());
    let flags = flags.filter(|((_, new), (_, old))| new != old);
    let flags = flags.map(|((key, set), _)| (key, set.then(|| format!("({key})"))));
    for (key, entry) in texts.chain(flags) {
        let lists = root_lists(&row)?;
        let place = lists.lists.iter().find(|(_, n)| n.is(key));
        match (place, entry) {
            (Some((place, _)), Some(entry)) => row.replace_range(place.clone(), &entry),
            (Some((place, _)), None) => {
                let start = row[..place.start].trim_end().len();
                row.replace_range(start..place.end, "");
            }
            (None, Some(entry)) => row.insert_str(lists.end, &entry),
            (None, None) => {}
        }
    }
    Ok(format!(
        "{}{row}{}",
        &text[..range.start],
        &text[range.end..]
    ))
}

/// `entry` put on lines of its own before the closing parenthesis at `end`.
pub(crate) fn insert(text: &str, end: usize, entry: &str) -> String {
    let head = text[..end].trim_end_matches([' ', '\t']);
    let gap = if head.ends_with('\n') { "" } else { "\n" };
    let new = format!("{gap}{entry}");
    let new = write::patch::with_line_ends(new, write::patch::line_end(text));
    format!("{head}{new}{}", &text[end..])
}

/// Says that `text` should have been a file whose root is `expected`.
pub(crate) fn wrong_file(text: &str, expected: &'static str) -> LibraryError {
    LibraryError::WrongFile {
        expected,
        found: root_keyword(text).to_owned(),
    }
}

/// The version of a library. One without a version, or with one that is no number, has the newest rules,
/// as for the reader.
pub(crate) fn version(root: &RootLists<'_>) -> u32 {
    let stated = root.lists.iter().find(|(_, n)| n.is("version"));
    stated
        .and_then(|(_, n)| n.arg_str(0)?.parse().ok())
        .unwrap_or(write::NEWEST)
}

/// The lists of a file whose root is `expected`. The names of symbols are as the reader gives them.
pub(crate) fn read_root<'t>(
    text: &'t str,
    expected: &'static str,
) -> Result<RootLists<'t>, LibraryError> {
    if root_keyword(text) != expected {
        return Err(wrong_file(text, expected));
    }
    let mut root = root_lists(text)?;
    if text.contains("{slash}") {
        for (_, node) in &mut root.lists {
            normalize_definition(node);
        }
    }
    Ok(root)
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
        let one = put_symbol(None, &named("A", "1"), false).unwrap().text;
        // An entry with spelling and tokens this crate would not write.
        let odd = "(symbol \"ODD ) (\"   (future_token \"\\\"\" 1)\n\n  )";
        let end = one.rfind(')').unwrap();
        let two = format!("{}{odd}\n)\n", &one[..end]);
        let three = put_symbol(Some(&two), &named("B", "2"), false)
            .unwrap()
            .text;
        assert!(three.contains(odd));
        assert_eq!(symbol_names(&three).unwrap(), ["A", "ODD ) (", "B"]);
        assert_eq!(
            put_symbol(Some(&three), &named("A", "3"), false),
            Err(LibraryError::Exists("A".into()))
        );
        let four = put_symbol(Some(&three), &named("Lib:A", "3"), true)
            .unwrap()
            .text;
        assert!(four.contains(odd));
        assert_eq!(symbol_names(&four).unwrap(), ["A", "ODD ) (", "B"]);
        let read = crate::read_symbol_library("l.kicad_sym", &four).unwrap();
        assert_eq!(read.symbols[0].value, "3");
    }

    /// KT-TABLE-2.9
    #[test]
    fn the_text_of_a_symbol_changes_with_it_alone() {
        let library = |a: &str, b: &str, c: &str| {
            format!("(kicad_symbol_lib (version 20241209) {a}\n{b} {c})")
        };
        let a = r#"(symbol "A" (future_token "x )" 1))"#;
        let (b, c) = (r#"(symbol "B" (extends "A"))"#, r#"(symbol "C")"#);
        let text = library(a, b, c);
        assert_eq!(symbol_text(&text, "A").unwrap(), a);
        assert_eq!(symbol_text(&text, "B").unwrap(), format!("{b}\n{a}"));
        let other = library(a, b, r#"(symbol "C" (new 1))"#);
        assert_eq!(symbol_text(&other, "B"), symbol_text(&text, "B"));
        // A symbol draws what the one it is derived from has.
        let base = library(&a.replace("1)", "2)"), b, c);
        assert_ne!(symbol_text(&base, "B"), symbol_text(&text, "B"));
        // Two that are derived from each other end.
        let circle = library(r#"(symbol "A" (extends "B"))"#, b, "");
        assert_eq!(symbol_text(&circle, "B").unwrap().lines().count(), 2);
        assert_eq!(
            symbol_text(&text, "a"),
            Err(LibraryError::Missing("a".into()))
        );
        assert!(symbol_text("(footprint)", "A").is_err());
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
        let text = put_symbol(None, &s, false).unwrap().text;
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
        assert_eq!(
            put_symbol(None, &named("Lib:", ""), false),
            Err(LibraryError::NoName)
        );
        assert!(matches!(
            put_symbol(Some("(kicad_symbol_lib (symbol"), &named("A", ""), false),
            Err(LibraryError::Syntax(_))
        ));
    }

    #[test]
    fn lists_a_library_once() {
        let row = TableRow::new("Parts", "${KIPRJMOD}/lib/Parts.pretty");
        let kind = LibraryKind::Footprint;
        let new = put_table_row(None, kind, &row).unwrap().unwrap();
        assert_eq!(table_rows(&new, kind).unwrap(), std::slice::from_ref(&row));
        assert_eq!(put_table_row(Some(&new), kind, &row), Ok(None));
        let other = TableRow {
            name: "More".into(),
            kind: "Legacy".into(),
            options: "o \"1\"".into(),
            description: "old".into(),
            disabled: true,
            hidden: true,
            ..row
        };
        let both = put_table_row(Some(&new), kind, &other).unwrap().unwrap();
        assert_eq!(table_rows(&both, kind).unwrap()[1], other);
        assert_eq!(
            table_rows(&both, LibraryKind::Symbol),
            Err(LibraryError::WrongFile {
                expected: "sym_lib_table",
                found: "fp_lib_table".into()
            })
        );
    }

    #[test]
    fn changes_and_removes_table_rows() {
        let table = "(fp_lib_table\n  (version 7)\n  (lib (name \"a\")(type \"KiCad\")(uri \"x\")(options \"o\")(descr \"d\"))\n  (lib (name b)(type KiCad)(uri y))\n)\n";
        let kind = LibraryKind::Footprint;
        let row = |name: &str, uri: &str| TableRow::new(name, uri);
        let after = TableRow {
            options: "o".into(),
            description: "d".into(),
            ..row("c", "z")
        };
        let changed = change_table_row(table, kind, "a", Some(&after)).unwrap();
        assert!(
            changed.contains(
                "(lib (name \"c\")(type \"KiCad\")(uri \"z\")(options \"o\")(descr \"d\"))"
            )
        );
        assert_eq!(table_rows(&changed, kind).unwrap(), [after, row("b", "y")]);
        // KT-TABLE-1.7: switched off and on again, and given a description, with the rest as it is.
        let off = TableRow {
            disabled: true,
            description: "new".into(),
            ..row("b", "y")
        };
        let changed = change_table_row(table, kind, "b", Some(&off)).unwrap();
        assert!(
            changed.contains("(lib (name b)(type KiCad)(uri y)(descr \"new\")(disabled))"),
            "{changed}"
        );
        assert_eq!(table_rows(&changed, kind).unwrap()[1], off);
        let on = TableRow {
            disabled: false,
            ..off
        };
        let changed = change_table_row(&changed, kind, "b", Some(&on)).unwrap();
        assert!(changed.contains("(uri y)(descr \"new\"))"), "{changed}");
        let removed = change_table_row(table, kind, "a", None).unwrap();
        assert_eq!(
            removed,
            "(fp_lib_table\n  (version 7)\n  (lib (name b)(type KiCad)(uri y))\n)\n"
        );
        assert_eq!(
            change_table_row(table, kind, "a", Some(&row("b", "x"))),
            Err(LibraryError::Exists("b".into()))
        );
        assert_eq!(
            change_table_row(table, kind, "n", None),
            Err(LibraryError::Missing("n".into()))
        );
    }
}
