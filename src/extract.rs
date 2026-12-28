//! Takes a symbol out of a schematic sheet, or a footprint out of a board, as a library keeps it.
//!
//! A design holds a copy of every library item it uses. A sheet keeps the symbols as they are in
//! the library, so only their names change. A board keeps footprints as they are placed: with
//! nets, turned pads, and mirrored when they are on the bottom. The item is changed as a tree of
//! lists, so what this crate does not model comes along too.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::Diagnostic;

use crate::embedded::{EMBEDDED, PLACEMENT};
use crate::library::{LibraryError, check_name, read_symbol, safe_name, update_symbol, wrong_file};
use crate::sch::{field_value, property_parts, symbol_id};
use crate::sexpr::{Node, parse, root_keyword};
use crate::write::{Kind, Losses, NEWEST, decimal, quote};

/// Which item of a design to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    /// The placed part with this reference, such as `U3`.
    Reference(&'a str),
    /// The placed part with this UUID, as `uuid` has it in the file.
    Id(&'a str),
    /// The library item of this name, with its library (`Device:R`) or without.
    Name(&'a str),
}

/// How to take an item, for [`extract_symbol`] and [`extract_footprint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtractOptions<'a> {
    /// The name in the library. `None` keeps the one the design has.
    pub name: Option<&'a str>,
    /// Keeps the fields of the placed part, such as its value and part number. Without it a symbol
    /// has those of its library, and a footprint has empty ones.
    pub keep_fields: bool,
    /// The name of the schematic's project. Sheets can keep references for other projects that use them;
    /// with this, those do not count.
    pub project: Option<&'a str>,
    /// The text of the root sheet, when the symbol is on another. It holds the embedded files of all.
    pub root_sheet: Option<&'a str>,
    /// The name of the program that the new file states as its author. `None` for this crate.
    pub generator: Option<&'a str>,
}

impl ExtractOptions<'_> {
    fn author(&self) -> String {
        quote(self.generator.unwrap_or("kicad-tools"))
    }
}

/// An item taken out of a design.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Extracted {
    /// Its name in the library.
    pub name: String,
    /// The reference of the part it was taken from. Empty when no part was asked for or found.
    pub reference: String,
    /// A `.kicad_sym` library with the one symbol, or a `.kicad_mod` file.
    pub text: String,
    /// What was left out or changed, or is still elsewhere. The codes are in `specs/LIMITS.md`.
    pub diagnostics: Vec<Diagnostic>,
}

impl Extracted {
    /// An item that a program kept as text: `text` is a `.kicad_sym` library with the one symbol `name`, or a
    /// `.kicad_mod` file. [`put_extracted_symbol`](crate::library::put_extracted_symbol) takes it.
    #[must_use]
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            reference: String::new(),
            text: text.into(),
            diagnostics: Vec::new(),
        }
    }
}

/// Versions of the symbol library format. A library that states a later one than KiCad knows does not
/// open, and those of sheets are others.
const LIBRARY_VERSIONS: [u32; 34] = [
    20_200_126, 20_200_820, 20_200_827, 20_200_908, 20_201_005, 20_210_619, 20_211_014, 20_220_101,
    20_220_102, 20_220_126, 20_220_328, 20_220_331, 20_220_914, 20_230_620, 20_231_120, 20_240_529,
    20_240_819, 20_241_209, 20_250_318, 20_250_324, 20_250_829, 20_250_901, 20_250_925, 20_251_024,
    20_260_508, 20_260_622, 20_260_629, 20_260_710, 20_260_826, 20_260_830, 20_261_015, 20_261_106,
    20_261_123, 20_261_130,
];

/// The first version whose footprint zones are in the frame of the footprint.
const LOCAL_ZONES_FROM: u32 = 20_260_616;
/// Up to this version a footprint file states none.
const UNVERSIONED: u32 = 20_171_130;

/// A list or an atom as it is written, which can be changed.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    Atom(String),
    List(Vec<Item>),
}

impl Item {
    fn of(node: &Node<'_>) -> Self {
        match node {
            Node::Atom(word) => Self::Atom((*word).to_owned()),
            Node::Str(text) => Self::Atom(quote(text)),
            Node::List(items) => Self::List(items.iter().map(Self::of).collect()),
        }
    }

    fn list(head: &str, arguments: impl IntoIterator<Item = String>) -> Self {
        let head = std::iter::once(head.to_owned());
        Self::List(head.chain(arguments).map(Self::Atom).collect())
    }

    fn items(&self) -> &[Self] {
        match self {
            Self::List(items) => items,
            Self::Atom(_) => &[],
        }
    }

    fn head(&self) -> &str {
        match self.items().first() {
            Some(Self::Atom(word)) => word,
            _ => "",
        }
    }

    fn is(&self, head: &str) -> bool {
        self.head() == head
    }

    /// The argument `i` as it is written, with its quotes.
    fn raw(&self, i: usize) -> Option<&str> {
        match self.items().get(i + 1)? {
            Self::Atom(word) => Some(word),
            Self::List(_) => None,
        }
    }

    /// The text of the argument `i`.
    fn text(&self, i: usize) -> Option<String> {
        let raw = self.raw(i)?;
        match parse(raw) {
            Ok(Node::Str(text)) => Some(text.into_owned()),
            _ => Some(raw.to_owned()),
        }
    }

    fn number(&self, i: usize) -> Option<f64> {
        self.text(i)?.parse().ok().filter(|v: &f64| v.is_finite())
    }

    fn set(&mut self, i: usize, new: String) {
        let Self::List(items) = self else { return };
        match items.get_mut(i + 1) {
            Some(old) => *old = Self::Atom(new),
            None => items.push(Self::Atom(new)),
        }
    }

    fn child(&self, head: &str) -> Option<&Self> {
        self.items().iter().find(|i| i.is(head))
    }

    fn child_mut(&mut self, head: &str) -> Option<&mut Self> {
        self.lists_mut().find(|i| i.is(head))
    }

    fn lists_mut(&mut self) -> impl Iterator<Item = &mut Self> {
        let items = match self {
            Self::List(items) => items.as_mut_slice(),
            Self::Atom(_) => &mut [],
        };
        items.iter_mut().filter(|i| matches!(i, Self::List(_)))
    }

    fn retain(&mut self, keep: impl FnMut(&Self) -> bool) {
        if let Self::List(items) = self {
            items.retain(keep);
        }
    }

    /// Changes the sign of the number at argument `i` and keeps its digits.
    fn negate(&mut self, i: usize) {
        if let Some(raw) = self.raw(i).filter(|_| self.number(i) != Some(0.0)) {
            let new = match raw.strip_prefix('-') {
                Some(positive) => positive.to_owned(),
                None => format!("-{raw}"),
            };
            self.set(i, new);
        }
    }

    /// Writes it as KiCad lays out its files.
    fn write(&self, depth: usize, out: &mut String) {
        let items = match self {
            Self::Atom(word) => return out.push_str(word),
            Self::List(items) => items,
        };
        out.push('(');
        let points = self.is("pts");
        let mut nested = false;
        for (i, item) in items.iter().enumerate() {
            // The data of embedded files is one word for each line.
            let data = self.is("data") && i > 1;
            if (matches!(item, Self::List(_)) && !points) || data {
                nested = true;
                new_line(depth + 1, out);
            } else if i > 0 {
                out.push(' ');
            }
            item.write(depth + 1, out);
        }
        if nested {
            new_line(depth, out);
        }
        out.push(')');
    }
}

fn new_line(depth: usize, out: &mut String) {
    out.push('\n');
    out.extend(std::iter::repeat_n('\t', depth));
}

/// The name of a library item without its library.
fn item_part(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, name)| name)
}

fn is_named(id: &str, name: &str) -> bool {
    id == name || (!name.contains(':') && item_part(id) == name)
}

/// The version a file states, or the newest.
fn version(root: &Node<'_>) -> u32 {
    let stated = root.value("version").and_then(|v| v.parse().ok());
    stated.unwrap_or(NEWEST)
}

fn field<'n>(node: &'n Node<'_>, name: &str) -> Option<&'n str> {
    let mut fields = node.children("property");
    let property = |p: &&Node<'_>| p.arg_str(0) == Some(name);
    // KiCad 5 to 7 keep the reference of a footprint in a text.
    let kind = name.to_lowercase();
    let texts = |t: &&Node<'_>| t.arg_str(0) == Some(kind.as_str());
    let field = fields.find(property);
    field
        .or_else(|| node.children("fp_text").find(texts))?
        .arg_str(1)
}

/// A shared sheet can retain references of projects that no longer use this symbol.
/// The property alone identifies a placement only when there are no named projects to select.
fn is_on_a_sheet(symbol: &Node<'_>, reference: &str, project: Option<&str>) -> bool {
    let projects = || {
        symbol
            .children("instances")
            .flat_map(|i| i.children("project"))
    };
    let named = project.filter(|_| projects().any(|p| p.arg_str(0).is_some_and(|n| !n.is_empty())));
    if named.is_none() && field(symbol, "Reference") == Some(reference) {
        return true;
    }
    projects()
        .filter(|p| named.is_none() || p.arg_str(0) == named)
        .flat_map(|p| p.children("path"))
        .any(|p| p.value("reference") == Some(reference))
}

fn has_id(item: &Node<'_>, id: &str) -> bool {
    [item.value("uuid"), item.value("tstamp")].contains(&Some(id))
}

fn missing(pick: Pick<'_>) -> LibraryError {
    let (Pick::Reference(name) | Pick::Id(name) | Pick::Name(name)) = pick;
    LibraryError::Missing(name.to_owned())
}

fn ambiguous(pick: Pick<'_>) -> LibraryError {
    let (Pick::Reference(name) | Pick::Id(name) | Pick::Name(name)) = pick;
    LibraryError::Unsupported(format!(
        "different library items match {name}: specify a unique reference or a full library id"
    ))
}

/// Repeated placements are common, but picking between different library items by
/// file order could export the wrong pinout.
fn one_kind<'n, 'a: 'n, K: PartialEq>(
    mut found: impl Iterator<Item = &'n Node<'a>>,
    pick: Pick<'_>,
    kind: impl Fn(&'n Node<'a>) -> K,
) -> Result<&'n Node<'a>, LibraryError> {
    let first = found.next().ok_or_else(|| missing(pick))?;
    let own = kind(first);
    if found.any(|other| kind(other) != own) {
        return Err(ambiguous(pick));
    }
    Ok(first)
}

/// Parses a design whose root is `expected`.
fn design<'t>(text: &'t str, expected: &'static str) -> Result<Node<'t>, LibraryError> {
    if root_keyword(text) == expected {
        return Ok(parse(text)?);
    }
    Err(wrong_file(text, expected))
}

/// Takes a symbol out of the `.kicad_sch` sheet `text`. [`SheetParts`] takes many and reads the sheet once. The result is a library with the one symbol, which
/// [`put_extracted_symbol`](crate::library::put_extracted_symbol) puts into another. It is the symbol as the sheet has it,
/// also when the library it came from has changed or is gone.
///
/// A reference counts on any sheet that the file is used for. Files that the
/// symbol names and the schematic holds are taken along.
///
/// # Errors
/// When `text` is no sheet, the selection is missing or ambiguous, or the name is empty or has a `/` or `:`.
///
/// # Examples
///
/// ```
/// use kicad_tools::library::{ExtractOptions, Pick, extract_symbol, read_symbol};
///
/// let sheet = std::fs::read_to_string("docs/samples/sensor-module.kicad_sch")?;
/// let taken = extract_symbol(&sheet, Pick::Reference("U1"), &ExtractOptions::default())?;
/// let symbol = read_symbol(&taken.text, &taken.name)?.item;
/// assert!(!symbol.pins.is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn extract_symbol(
    text: &str,
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted, LibraryError> {
    SheetParts::new(text)?.extract(pick, options)
}

/// A `.kicad_sch` sheet to take many symbols out of.
///
/// ```
/// use kicad_tools::library::{ExtractOptions, Pick, SheetParts};
///
/// let sheet = std::fs::read_to_string("docs/samples/sensor-module.kicad_sch")?;
/// let parts = SheetParts::new(&sheet)?;
/// for reference in ["U1", "R1"] {
///     let taken = parts.extract(Pick::Reference(reference), &ExtractOptions::default())?;
///     assert_eq!(taken.reference, reference);
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct SheetParts<'t>(Node<'t>);

impl<'t> SheetParts<'t> {
    /// Reads the sheet.
    ///
    /// # Errors
    /// When `text` is no sheet.
    pub fn new(text: &'t str) -> Result<Self, LibraryError> {
        design(text, "kicad_sch").map(Self)
    }

    /// Takes one symbol out, as [`extract_symbol`] does.
    ///
    /// # Errors
    /// The same as [`extract_symbol`].
    pub fn extract(
        &self,
        pick: Pick<'_>,
        options: &ExtractOptions<'_>,
    ) -> Result<Extracted, LibraryError> {
        symbol_of(&self.0, pick, options)
    }
}

/// A `.kicad_pcb` board to take many footprints out of.
///
/// ```
/// use kicad_tools::library::{BoardParts, ExtractOptions, Pick};
///
/// let text = std::fs::read_to_string("docs/samples/sensor-module.kicad_pcb")?;
/// let board = kicad_tools::read_board("", &text)?.board.ok_or("no board")?;
/// let parts = BoardParts::new(&text)?;
/// for part in &board.components {
///     let taken = parts.extract(Pick::Reference(&part.designator), &ExtractOptions::default())?;
///     assert!(taken.text.starts_with("(footprint"));
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct BoardParts<'t>(Node<'t>);

impl<'t> BoardParts<'t> {
    /// Reads the board.
    ///
    /// # Errors
    /// When `text` is no board.
    pub fn new(text: &'t str) -> Result<Self, LibraryError> {
        design(text, "kicad_pcb").map(Self)
    }

    /// Takes one footprint out, as [`extract_footprint`] does.
    ///
    /// # Errors
    /// The same as [`extract_footprint`].
    pub fn extract(
        &self,
        pick: Pick<'_>,
        options: &ExtractOptions<'_>,
    ) -> Result<Extracted, LibraryError> {
        footprint_of(&self.0, pick, options)
    }
}

fn symbol_of(
    root: &Node<'_>,
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted, LibraryError> {
    // Compare the same IDs as the reader, but retain the source spelling for the export name.
    let requested = match pick {
        Pick::Name(name) => Some(symbol_id(name)),
        _ => None,
    };
    let named = |id: &str| {
        requested
            .as_deref()
            .is_some_and(|name| is_named(&symbol_id(id), name))
    };
    let placed = root.children("symbol").filter(|s| match pick {
        Pick::Reference(reference) => is_on_a_sheet(s, reference, options.project),
        Pick::Id(uuid) => has_id(s, uuid),
        Pick::Name(_) => s.value("lib_id").is_some_and(named),
    });
    let part = match one_kind(placed, pick, |s| {
        let id = s.value("lib_id").map(symbol_id);
        let copy = s.value("lib_name").map(symbol_id);
        (id, copy)
    }) {
        Ok(part) => Some(part),
        // A sheet can keep a symbol that is not placed any more.
        Err(LibraryError::Missing(_)) if matches!(pick, Pick::Name(_)) => None,
        Err(e) => return Err(e),
    };
    // One that was changed on the sheet is kept under a name of its own.
    let own_id = part.and_then(|s| s.value("lib_id"));
    let copy = part.and_then(|s| s.value("lib_name")).or(own_id);
    let copy = copy.map(symbol_id);
    let is_copy = |s: &&Node<'_>| {
        let Some(id) = s.arg_str(0) else { return false };
        match copy.as_deref() {
            Some(key) => symbol_id(id) == key,
            None => named(id),
        }
    };
    let copies = || {
        root.children("lib_symbols")
            .flat_map(|l| l.children("symbol"))
    };
    // A short name can also denote a different item kept without a placement.
    if let (Pick::Name(name), Some(own)) = (pick, own_id)
        && !name.contains(':')
        && copies()
            .filter_map(|s| s.arg_str(0))
            .any(|id| named(id) && symbol_id(id) != symbol_id(own) && Some(symbol_id(id)) != copy)
    {
        return Err(ambiguous(pick));
    }
    let found = one_kind(copies().filter(is_copy), pick, |s| s.arg_str(0))?;
    if found.child("extends").is_some() {
        return Err(LibraryError::Unsupported(
            "the sheet does not hold the symbol this one is derived from".to_owned(),
        ));
    }
    let own_id = own_id.or_else(|| found.arg_str(0)).unwrap_or_default();
    let name = options.name.unwrap_or_else(|| item_part(own_id));
    if name.trim().is_empty() {
        return Err(LibraryError::NoName);
    }
    if name.contains([':', '/']) {
        return Err(LibraryError::Unsupported(format!(
            "{name:?} is no name for a symbol"
        )));
    }
    let mut diagnostics = Vec::new();
    let mut symbol = Item::of(found);
    rename_symbol(&mut symbol, item_part(own_id), name);
    let first = options.root_sheet.map(parse).transpose()?;
    let holders: Vec<_> = first.iter().chain([root]).collect();
    embed(&holders, &mut symbol, "schematic", &mut diagnostics);
    let stated = version(root);
    let known = LIBRARY_VERSIONS.iter().rfind(|v| **v <= stated);
    let mut out = "(kicad_symbol_lib".to_owned();
    if let Some(version) = known.filter(|_| stated != NEWEST) {
        out.extend(["\n\t(version ", &version.to_string(), ")"]);
    }
    out.extend(["\n\t(generator ", &options.author(), ")\n\t"]);
    symbol.write(1, &mut out);
    out.push_str("\n)\n");
    if let Some(part) = part.filter(|_| options.keep_fields) {
        out = with_fields(&out, name, part, stated, &mut diagnostics)?;
    }
    let reference = match pick {
        Pick::Reference(reference) => reference,
        Pick::Id(_) | Pick::Name(_) => part.and_then(|p| field(p, "Reference")).unwrap_or_default(),
    };
    Ok(Extracted {
        name: name.to_owned(),
        reference: reference.to_owned(),
        text: out,
        diagnostics,
    })
}

/// Names the symbol and its units `name`, and its value when that was `old`, the name it had.
fn rename_symbol(symbol: &mut Item, old: &str, name: &str) {
    symbol.set(0, quote(name));
    for child in symbol.lists_mut() {
        if child.is("symbol") {
            // The number of the unit and that of the body style come last.
            let unit = child.text(0).unwrap_or_default();
            let mut parts = unit.rsplitn(3, '_');
            if let (Some(style), Some(number), Some(_)) = (parts.next(), parts.next(), parts.next())
            {
                child.set(0, quote(&format!("{name}_{number}_{style}")));
            }
        } else if child.is("property")
            && child.text(0).as_deref() == Some("Value")
            && child.text(1).as_deref() == Some(old)
        {
            child.set(1, quote(name));
        }
    }
}

/// The library `text` whose symbol has the fields of `part`, a symbol on a sheet.
fn with_fields(
    text: &str,
    name: &str,
    part: &Node<'_>,
    version: u32,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<String, LibraryError> {
    let mut after = read_symbol(text, name)?.item;
    for property in part.children("property") {
        let Some((_, key, raw)) = property_parts(property) else {
            continue;
        };
        // KiCad takes such a name for the standard field when it reads a library.
        let standard = [
            "Reference",
            "Value",
            "Footprint",
            "Datasheet",
            "Description",
        ];
        if standard
            .iter()
            .any(|s| s.eq_ignore_ascii_case(key) && *s != key)
        {
            let message =
                format!("The field {key} was left out, because a library cannot hold it.");
            diagnostics.push(Diagnostic::warning("kicad.lib.not-written", message).about(key));
            continue;
        }
        let value = field_value(key, raw, version);
        match key {
            "Reference" => continue,
            "Value" => after.value.clone_from(&value),
            "Footprint" => after.footprint = Some(value.clone()),
            _ => {}
        }
        after.properties.insert(key.to_owned(), value);
    }
    let done = update_symbol(text, name, &after)?;
    diagnostics.extend(done.diagnostics);
    Ok(done.text)
}

/// Every text in `item` that names an embedded file.
fn embedded_names(item: &Item, found: &mut BTreeSet<String>) {
    for (i, child) in item.items().iter().enumerate() {
        if let Item::List(_) = child {
            embedded_names(child, found);
        } else if let Some(name) = i.checked_sub(1).and_then(|i| item.text(i))
            && let Some(name) = name.strip_prefix(EMBEDDED)
        {
            found.insert(name.to_owned());
        }
    }
}

/// What a library of one symbol has that the reader does not give.
pub(crate) fn not_in_the_model(library: &str) -> Result<Losses, LibraryError> {
    let root = parse(library)?;
    let mut out = Losses::default();
    for symbol in root.children("symbol") {
        if symbol.child("embedded_files").is_some() {
            out.add(Kind::Other, "embedded files");
        }
        let mut styles = symbol.children("symbol").filter_map(|s| s.arg_str(0));
        if styles.any(|unit| {
            unit.rsplit('_')
                .next()
                .is_some_and(|n| n != "0" && n != "1")
        }) {
            out.add(Kind::Other, "body styles after the first");
        }
        let mut pins = symbol.children("symbol").flat_map(|s| s.children("pin"));
        if pins.any(|p| p.child("alternate").is_some()) {
            out.add(Kind::Other, "alternate functions of pins");
        }
    }
    Ok(out)
}

/// Puts the files `item` names into it. A design keeps their data once for all parts.
fn embed(designs: &[&Node<'_>], item: &mut Item, holder: &str, diagnostics: &mut Vec<Diagnostic>) {
    let mut names = BTreeSet::new();
    embedded_names(item, &mut names);
    let mut files: BTreeMap<String, Item> = BTreeMap::new();
    let own = item.items().iter().filter(|i| i.is("embedded_files"));
    for file in own.flat_map(Item::items).filter(|f| f.is("file")) {
        let Some(name) = file.child("name").and_then(|n| n.text(0)) else {
            continue;
        };
        names.insert(name.clone());
        if file.child("data").is_some() {
            files.insert(name, file.clone());
        }
    }
    let shared = designs.iter().flat_map(|d| d.children("embedded_files"));
    for file in shared.flat_map(|table| table.children("file")) {
        let name = file.value("name").unwrap_or_default();
        if names.contains(name) && file.child("data").is_some() {
            files.insert(name.to_owned(), Item::of(file));
        }
    }
    for name in names.iter().filter(|n| !files.contains_key(*n)) {
        let message = format!("The {holder} does not hold the embedded file {name}.");
        diagnostics
            .push(Diagnostic::warning("kicad.lib.embedded-file-missing", message).about(name));
    }
    item.retain(|i| !i.is("embedded_files"));
    if files.is_empty() {
        return;
    }
    let mut table = vec![Item::Atom("embedded_files".to_owned())];
    table.extend(files.into_values());
    if let Item::List(items) = item {
        let place = items.iter().position(|i| i.is("model"));
        items.insert(place.unwrap_or(items.len()), Item::List(table));
    }
}

/// Takes a footprint out of the `.kicad_pcb` board `text` ([`BoardParts`] takes many and reads the board once), as KiCad's *Export Footprints* does: at the
/// origin, not turned, on the front, and without nets, sheets and the lock. Its reference becomes `REF**` and its
/// value its name. The other fields came with the symbol: the standard ones become empty, the rest is
/// left out and noted, unless `keep_fields` is set. A dimension along an axis of the board becomes one between
/// its points when the part is turned by a skew angle, so that it keeps its value. 3D models and other files that the board holds are
/// taken along.
///
/// # Errors
/// When `text` is no board, the selection is missing or ambiguous, the name cannot be that of a file, or the
/// footprint is on the bottom and has something this crate cannot turn over: a pad with a shape of its own on
/// other layers, or a table.
///
/// # Examples
///
/// ```
/// use kicad_tools::library::{ExtractOptions, Pick, extract_footprint};
///
/// let board = std::fs::read_to_string("docs/samples/sensor-module.kicad_pcb")?;
/// let options = ExtractOptions { name: Some("My-QFN"), ..ExtractOptions::default() };
/// let taken = extract_footprint(&board, Pick::Reference("U1"), &options)?;
/// let read = kicad_tools::read_footprint("My-QFN.kicad_mod", &taken.text)?;
/// assert_eq!(read.footprints[0].components[0].footprint, "My-QFN");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn extract_footprint(
    text: &str,
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted, LibraryError> {
    BoardParts::new(text)?.extract(pick, options)
}

fn footprint_of(
    root: &Node<'_>,
    pick: Pick<'_>,
    options: &ExtractOptions<'_>,
) -> Result<Extracted, LibraryError> {
    let footprints = root.lists().filter(|n| n.is("footprint") || n.is("module"));
    let fits = |f: &&Node<'_>| match pick {
        Pick::Reference(reference) => field(f, "Reference") == Some(reference),
        Pick::Id(uuid) => has_id(f, uuid),
        Pick::Name(name) => f.arg_str(0).is_some_and(|id| is_named(id, name)),
    };
    let part = one_kind(footprints.filter(fits), pick, |f| f.arg_str(0))?;
    let old = item_part(part.arg_str(0).unwrap_or_default());
    let name = match options.name {
        Some(name) => name.to_owned(),
        None if old.is_empty() => return Err(LibraryError::NoName),
        None => safe_name(old),
    };
    check_name(&name)?;
    let mut diagnostics = Vec::new();
    let mut footprint = Item::of(part);
    let layers = Layers::of(root);
    let frame = Frame::of(part, version(root), layers);
    frame.bring_home(&mut footprint, &options.author(), &mut diagnostics)?;
    clear(&mut footprint, &name, options.keep_fields, &mut diagnostics);
    embed(&[root], &mut footprint, "board", &mut diagnostics);
    let linked: BTreeSet<String> = footprint
        .items()
        .iter()
        .filter(|i| i.is("model"))
        .filter_map(|m| m.text(0))
        .filter(|path| path.contains("KIPRJMOD"))
        .collect();
    for path in linked {
        let message = format!(
            "The 3D model {path} stays a file of the project, so other projects do not find it."
        );
        diagnostics.push(Diagnostic::info("kicad.lib.project-model", message).about(path));
    }
    let mut out = String::new();
    footprint.write(0, &mut out);
    out.push('\n');
    let reference = field(part, "Reference").unwrap_or_default().to_owned();
    Ok(Extracted {
        name,
        reference,
        text: out,
        diagnostics,
    })
}

/// What a footprint has only on a board.
const PLACED: [&str; 12] = [
    "at",
    "transform",
    "uuid",
    "tstamp",
    "path",
    "sheetname",
    "sheetfile",
    "locked",
    "placed",
    "component_classes",
    "units",
    "variant",
];

/// Takes out what belongs to the part and its place in the design.
fn clear(footprint: &mut Item, name: &str, keep_fields: bool, diagnostics: &mut Vec<Diagnostic>) {
    footprint.set(0, quote(name));
    footprint.retain(|i| match i {
        Item::Atom(word) => !matches!(word.as_str(), "locked" | "placed"),
        Item::List(_) => !PLACED.contains(&i.head()),
    });
    let mut left_out = Vec::new();
    footprint.retain(|i| {
        let Some(key) = i.text(0).filter(|_| i.is("property")) else {
            return true;
        };
        match key.as_str() {
            "Reference" | "Value" | "Datasheet" | "Description" | PLACEMENT => true,
            "Sheetname" | "Sheetfile" | "Footprint" | "ki_fp_filters" | "ki_description"
            | "ki_keywords" => false,
            _ => {
                if !keep_fields {
                    left_out.push(key);
                }
                keep_fields
            }
        }
    });
    if !left_out.is_empty() {
        let message = format!(
            "Fields of the part that were left out: {}.",
            left_out.join(", ")
        );
        let note = Diagnostic::info("kicad.lib.fields-not-extracted", message);
        diagnostics.push(left_out.into_iter().fold(note, Diagnostic::about));
    }
    for child in footprint.lists_mut() {
        let key = child.text(0).unwrap_or_default();
        match (child.head(), key.as_str()) {
            ("property", "Reference") | ("fp_text", "reference") => {
                child.set(1, quote("REF**"));
            }
            ("property", "Value") | ("fp_text", "value") if !keep_fields => {
                child.set(1, quote(name));
            }
            ("property", "Datasheet" | "Description") if !keep_fields => {
                child.set(1, quote(""));
            }
            ("attr", _) => child.retain(|word| *word != Item::Atom("dnp".to_owned())),
            _ => {}
        }
    }
    footprint.retain(|i| !i.is("attr") || i.items().len() > 1);
    for child in footprint.lists_mut() {
        without_nets(child);
    }
}

/// Takes out the nets of pads, shapes and zones, and what KiCad stored of the board's own drawing.
fn without_nets(item: &mut Item) {
    if item.is("model") || item.is("embedded_files") {
        return;
    }
    item.retain(|i| {
        !matches!(
            i.head(),
            "net"
                | "net_name"
                | "pinfunction"
                | "pintype"
                | "render_cache"
                | "filled_polygon"
                | "fill_segments"
        )
    });
    for child in item.lists_mut() {
        without_nets(child);
    }
}

/// The copper layers of a board.
struct Layers {
    count: usize,
    /// The names the user gave to them, which files up to KiCad 5 use for them.
    renamed: BTreeMap<String, String>,
}

impl Layers {
    fn of(root: &Node<'_>) -> Self {
        let mut out = Self {
            count: 0,
            renamed: BTreeMap::new(),
        };
        for layer in root.children("layers").flat_map(Node::lists) {
            let number: Option<u32> = layer.items().first().and_then(|n| n.as_str()?.parse().ok());
            let is_copper = matches!(
                layer.arg_str(1),
                Some("signal" | "power" | "mixed" | "jumper")
            );
            let (Some(number), Some(name), true) = (number, layer.arg_str(0), is_copper) else {
                continue;
            };
            out.count += 1;
            if !name.ends_with(".Cu") {
                let own = match number {
                    0 => "F.Cu".to_owned(),
                    31 => "B.Cu".to_owned(),
                    n => format!("In{n}.Cu"),
                };
                out.renamed.insert(name.to_owned(), own);
            }
        }
        out
    }

    /// The layer on the other side.
    fn opposite(&self, name: &str) -> String {
        if let Some(rest) = name.strip_prefix("F.") {
            return format!("B.{rest}");
        }
        if let Some(rest) = name.strip_prefix("B.") {
            return format!("F.{rest}");
        }
        let inner = name.strip_prefix("In").and_then(|n| n.strip_suffix(".Cu"));
        let inner = inner.and_then(|n| n.parse::<usize>().ok());
        match inner.and_then(|n| (self.count.checked_sub(1)?).checked_sub(n)) {
            Some(n) if n > 0 => format!("In{n}.Cu"),
            _ => name.to_owned(),
        }
    }
}

/// How a footprint is placed on its board.
struct Frame {
    /// The place, in mm, Y down.
    origin: [f64; 2],
    /// Counterclockwise as seen from the front, in degrees.
    angle: f64,
    scale: [f64; 2],
    on_bottom: bool,
    version: u32,
    layers: Layers,
}

/// An angle between -180 and 180 degrees, as KiCad writes them.
fn normal(angle: f64) -> f64 {
    let angle = angle.rem_euclid(360.0);
    if angle > 180.0 { angle - 360.0 } else { angle }
}

fn length(v: f64) -> String {
    decimal(v, 6)
}

/// Texts on these layers are read from one side.
fn is_of_a_side(item: &Item) -> bool {
    let layer = item.child("layer").and_then(|l| l.text(0));
    layer.is_some_and(|l| l.starts_with("F.") || l.starts_with("B."))
}

impl Frame {
    fn of(footprint: &Node<'_>, version: u32, layers: Layers) -> Self {
        let numbers = |list: Option<&Node<'_>>, other: f64| {
            [0, 1].map(|i| list.and_then(|l| l.arg_f64(i)).unwrap_or(other))
        };
        let (at, transform) = (footprint.child("at"), footprint.child("transform"));
        let inside = |head: &str| transform.and_then(|t| t.child(head));
        let (origin, angle, scale) = if at.is_some() || transform.is_none() {
            let angle = at.and_then(|a| a.arg_f64(2));
            (numbers(at, 0.0), angle, [1.0; 2])
        } else {
            let scale = numbers(inside("scale"), 1.0);
            let scale = scale.map(|v| if v > 0.0 { v } else { 1.0 });
            let angle = inside("rotate").and_then(|r| r.arg_f64(0));
            (numbers(inside("translate"), 0.0), angle, scale)
        };
        let layer = footprint.value("layer").unwrap_or_default();
        let layer = layers.renamed.get(layer).map_or(layer, String::as_str);
        Self {
            origin,
            angle: angle.unwrap_or(0.0),
            scale,
            on_bottom: layer == "B.Cu",
            version,
            layers,
        }
    }

    /// Turns a direction on the board into one of the footprint.
    fn direction(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        // Exact for quarter turns, so that no place is off by a rounding.
        let (sin, cos) = match normal(self.angle) {
            0.0 => (0.0, 1.0),
            90.0 => (1.0, 0.0),
            180.0 => (0.0, -1.0),
            -90.0 => (-1.0, 0.0),
            angle => angle.to_radians().sin_cos(),
        };
        let [sx, sy] = self.scale;
        [(x * cos - y * sin) / sx, (x * sin + y * cos) / sy]
    }

    /// Moves every point of `item` that is given on the board into the footprint.
    fn move_points(&self, item: &mut Item) {
        if matches!(
            item.head(),
            "at" | "xy" | "start" | "mid" | "end" | "center"
        ) && let (Some(x), Some(y)) = (item.number(0), item.number(1))
        {
            let [x, y] = self.direction([x - self.origin[0], y - self.origin[1]]);
            item.set(0, length(x));
            item.set(1, length(y));
        }
        for child in item.lists_mut() {
            self.move_points(child);
        }
    }

    /// Takes the angle of the footprint off that of an item, and turns that over.
    fn turn(&self, item: &mut Item, over: impl Fn(f64) -> f64) {
        let Some(at) = item.child_mut("at") else {
            return;
        };
        let own = at.number(2).unwrap_or(0.0) - self.angle;
        let own = normal(if self.on_bottom { over(own) } else { own });
        if at.items().len() > 3 || own != 0.0 {
            at.set(2, length(own));
        }
    }

    /// Puts the footprint at the origin, not turned, on the front.
    fn bring_home(
        &self,
        footprint: &mut Item,
        author: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<(), LibraryError> {
        let skew = !matches!(normal(self.angle), 0.0 | 90.0 | 180.0 | -90.0);
        let mut aligned = 0;
        for item in footprint.lists_mut() {
            let head = item.head().to_owned();
            if skew && head == "dimension" {
                aligned += u32::from(align_dimension(item));
            }
            match head.as_str() {
                "zone" if self.version < LOCAL_ZONES_FROM => self.move_points(item),
                "barcode" | "dimension" | "image" => self.move_points(item),
                _ => {}
            }
            match head.as_str() {
                "property" | "fp_text" | "barcode" => self.turn(item, |a| 180.0 - a),
                "pad" => self.turn(item, |a| -a),
                "dimension" => self.turn_dimension(item),
                _ => {}
            }
            self.name_layers(item);
        }
        if aligned > 0 {
            diagnostics.push(
                Diagnostic::info(
                    "kicad.lib.dimension-changed",
                    "Horizontal and vertical dimensions measure along the turned part now, since it was \
                     placed at a skew angle. Their values stay.",
                )
                .times(aligned),
            );
        }
        if self.on_bottom {
            for item in footprint.lists_mut() {
                refuse(item)?;
            }
            let pictures = footprint.items().len();
            // Its pixels would have to be mirrored.
            footprint.retain(|i| !i.is("image"));
            if footprint.items().len() < pictures {
                diagnostics.push(Diagnostic::warning(
                    "kicad.lib.image-not-extracted",
                    "A reference image was left out, because it cannot be mirrored.",
                ));
            }
            for item in footprint.lists_mut() {
                self.turn_over(item);
            }
        }
        let renamed = self.on_bottom || self.layers.renamed.contains_key("F.Cu");
        if let Some(layer) = footprint.child_mut("layer").filter(|_| renamed) {
            layer.set(0, quote("F.Cu"));
        }
        let modern = self.version > UNVERSIONED && self.version != NEWEST;
        if let (Item::List(items), true) = (footprint, modern) {
            let version = Item::list("version", [self.version.to_string()]);
            let generator = Item::list("generator", [author.to_owned()]);
            items.splice(2.min(items.len())..2.min(items.len()), [version, generator]);
        }
        Ok(())
    }

    fn turn_dimension(&self, item: &mut Item) {
        if let Some(text) = item.child_mut("gr_text") {
            self.turn(text, |a| -a);
        }
        let upright = item.child("orientation").and_then(|o| o.number(0)) == Some(1.0);
        let is_orthogonal =
            item.child("type").and_then(|t| t.text(0)).as_deref() == Some("orthogonal");
        let height = item.child("height").and_then(|h| h.number(0));
        let (Some(height), true) = (height, is_orthogonal) else {
            return;
        };
        // The line is off the points along one axis, which turns with the footprint.
        let off = if upright {
            [height, 0.0]
        } else {
            [0.0, height]
        };
        let [x, y] = self.direction(off);
        let upright = x.abs() > y.abs();
        if let Some(h) = item.child_mut("height") {
            h.set(0, length(if upright { x } else { y }));
        }
        if let Some(o) = item.child_mut("orientation") {
            o.set(0, i32::from(upright).to_string());
        }
    }

    /// Gives copper layers the names that every file has for them.
    fn name_layers(&self, item: &mut Item) {
        if self.layers.renamed.is_empty() || item.is("model") {
            return;
        }
        if item.is("layer") || item.is("layers") {
            for i in 0..item.items().len().saturating_sub(1) {
                let own = item.text(i).and_then(|l| self.layers.renamed.get(&l));
                if let Some(own) = own {
                    item.set(i, quote(own));
                }
            }
        }
        for child in item.lists_mut() {
            self.name_layers(child);
        }
    }

    /// Mirrors an item of the footprint from top to bottom and moves it to the other side.
    fn turn_over(&self, item: &mut Item) {
        let head = item.head().to_owned();
        match head.as_str() {
            // They are in the frame of the front already, or have no side.
            "model" | "embedded_files" | "private_layers" | "stackup" | "group" | "constraint"
            | "net_tie_pad_groups" | "jumper_pad_groups" => return,
            "point" => {
                if let Some(at) = item.child_mut("at") {
                    at.negate(1);
                }
                return;
            }
            "property" | "fp_text" | "fp_text_box" | "gr_text" if is_of_a_side(item) => {
                mirror_text(item);
            }
            "dimension" => {
                let turned = item.child("orientation").and_then(|o| o.number(0)) == Some(1.0);
                if let Some(height) = item.child_mut("height").filter(|_| !turned) {
                    height.negate(0);
                }
            }
            "at" | "xy" | "start" | "mid" | "end" | "center" | "offset" | "rect_delta" => {
                item.negate(1);
            }
            "layer" | "layers" | "zone_layer_connections" => {
                for i in 0..item.items().len().saturating_sub(1) {
                    if let Some(name) = item.text(i) {
                        let other = self.layers.opposite(&name);
                        if other != name {
                            item.set(i, quote(&other));
                        }
                    }
                }
            }
            "chamfer" => swap_words(item, |w| match w {
                "top_left" => Some("bottom_left"),
                "bottom_left" => Some("top_left"),
                "top_right" => Some("bottom_right"),
                "bottom_right" => Some("top_right"),
                _ => None,
            }),
            "tenting" => swap_words(item, |w| match w {
                "front" => Some("back"),
                "back" => Some("front"),
                _ => None,
            }),
            _ => {}
        }
        match head.as_str() {
            "fp_text_box" => {
                let angle = item.child("angle").and_then(|a| a.number(0)).unwrap_or(0.0);
                let angle = Item::list("angle", [length(normal(180.0 - angle))]);
                put(item, angle);
            }
            // The arcs of KiCad 5.
            "fp_arc" | "gr_arc" => {
                if let Some(angle) = item.child_mut("angle") {
                    angle.negate(0);
                }
            }
            "fp_ellipse" | "fp_ellipse_arc" => {
                if let Some(angle) = item.child_mut("rotation_angle") {
                    angle.negate(0);
                }
                let ends = ["start_angle", "end_angle"]
                    .map(|head| item.child(head).and_then(|a| a.number(0)));
                if let [Some(start), Some(end)] = ends {
                    put(item, Item::list("start_angle", [length(-end)]));
                    put(item, Item::list("end_angle", [length(-start)]));
                }
            }
            _ => {}
        }
        for child in item.lists_mut() {
            self.turn_over(child);
        }
    }
}

/// Makes a dimension that measures along an axis of the board one between two points, which have its
/// value at every angle. Returns whether it was such a one.
fn align_dimension(item: &mut Item) -> bool {
    if item.child("type").and_then(|t| t.text(0)).as_deref() != Some("orthogonal") {
        return false;
    }
    let upright = item.child("orientation").and_then(|o| o.number(0)) == Some(1.0);
    let height = item.child("height").and_then(|h| h.number(0));
    let mut points = item.child_mut("pts").into_iter().flat_map(Item::lists_mut);
    let (Some(first), Some(second)) = (points.next(), points.next()) else {
        return false;
    };
    let across = usize::from(!upright);
    let (Some(from), Some(to)) = (first.number(1 - across), second.number(1 - across)) else {
        return false;
    };
    let Some(level) = first.raw(across).map(str::to_owned) else {
        return false;
    };
    second.set(across, level);
    drop(points);
    // The bar is on the side to the left of the way between the points, Y down.
    let ahead = if upright { from > to } else { to > from };
    if let (Some(height), Some(h)) = (height, item.child_mut("height")) {
        h.set(0, length(if ahead { height } else { -height }));
    }
    if let Some(kind) = item.child_mut("type") {
        kind.set(0, "aligned".to_owned());
    }
    item.retain(|i| !i.is("orientation"));
    true
}

/// Fails for what [`Frame::turn_over`] would get wrong.
fn refuse(item: &Item) -> Result<(), LibraryError> {
    let what = match item.head() {
        "table" => "a table".to_owned(),
        "pad" if item.child("padstack").is_some() => {
            let number = item.text(0).unwrap_or_default();
            format!("pad {number} with a shape for each layer")
        }
        _ => return Ok(()),
    };
    Err(LibraryError::Unsupported(format!(
        "the footprint is on the bottom and has {what}, which cannot be turned over here: \
         flip it to the front in KiCad first"
    )))
}

/// Puts `new` in the place of the list of its name, or after the points of `item`.
fn put(item: &mut Item, new: Item) {
    if let Some(old) = item.child_mut(new.head()) {
        *old = new;
        return;
    }
    if let Item::List(items) = item {
        let points = |i: &Item| i.is("end") || i.is("pts") || i.is("margins");
        let place = items
            .iter()
            .rposition(points)
            .map_or(items.len(), |i| i + 1);
        items.insert(place, new);
    }
}

/// Gives the words of a list, or the heads of the lists in it, other names.
fn swap_words(item: &mut Item, other: impl Fn(&str) -> Option<&'static str>) {
    let Item::List(items) = item else { return };
    for item in items.iter_mut().skip(1) {
        let word = match item {
            Item::Atom(word) => Some(word),
            Item::List(inner) => match inner.first_mut() {
                Some(Item::Atom(word)) => Some(word),
                _ => None,
            },
        };
        if let Some(word) = word
            && let Some(new) = other(word)
        {
            new.clone_into(word);
        }
    }
}

/// Mirrors a text, or takes that back.
fn mirror_text(item: &mut Item) {
    let Some(effects) = item.child_mut("effects") else {
        return;
    };
    let mirror = Item::Atom("mirror".to_owned());
    let Some(justify) = effects.child_mut("justify") else {
        if let Item::List(items) = effects {
            let place = items.iter().position(|i| i.is("font")).map_or(1, |i| i + 1);
            items.insert(place, Item::list("justify", ["mirror".to_owned()]));
        }
        return;
    };
    let before = justify.items().len();
    justify.retain(|word| *word != mirror);
    if justify.items().len() == before
        && let Item::List(items) = justify
    {
        items.push(mirror);
    }
    effects.retain(|i| !i.is("justify") || i.items().len() > 1);
}
