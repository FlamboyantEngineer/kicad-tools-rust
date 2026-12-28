//! What a schematic, board or symbol library names in other libraries, and changing those names.

use std::ops::Range;

use crate::library::{LibraryError, LibraryKind, SymbolCopy};
use crate::sch::symbol_id;
use crate::sexpr::{Node, RootLists, root_keyword, root_lists};
use crate::write::patch;
use crate::write::quote;

/// A library item that something in a file names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// Whether it is a symbol or a footprint.
    pub kind: LibraryKind,
    /// The item, such as `Device:R`.
    pub id: String,
    /// The reference of the symbol or footprint that names it. In a symbol library, the symbol's
    /// name.
    pub owner: String,
}

/// The library items a `.kicad_sch`, `.kicad_pcb` or `.kicad_sym` file names: the symbols and
/// footprints of placed symbols, the footprints of a board, and the footprints that the symbols of
/// a library come with. Each unit of a symbol counts. The copies of symbols that a schematic keeps
/// do not.
///
/// # Errors
/// When `text` is not such a file.
pub fn links(text: &str) -> Result<Vec<Link>, LibraryError> {
    let mut out = Vec::new();
    each(text, |place| {
        if !place.copy && place.id.contains(':') {
            out.push(Link {
                kind: place.kind,
                id: place.id.to_owned(),
                owner: place.owner.to_owned(),
            });
        }
    })?;
    Ok(out)
}

/// Gives the library items `text` names the ids that `new_id` returns, also in the copies of
/// symbols that a schematic keeps. `None` when nothing changes; all else stays as it is.
///
/// # Errors
/// As [`links`].
pub fn relink(
    text: &str,
    new_id: impl Fn(LibraryKind, &str) -> Option<String>,
) -> Result<Option<String>, LibraryError> {
    let mut edits = Vec::new();
    each(text, |place| {
        let new = new_id(place.kind, place.id).filter(|new| new != place.id);
        let Some(new) = new else { return };
        // A copy names its units after the item, without the library.
        if place.copy && place.kind == LibraryKind::Symbol {
            let name = |id: &'_ str| id.split_once(':').map_or(id, |(_, n)| n).to_owned();
            let (old, name) = (name(place.id), name(&new));
            for (range, unit) in &place.units {
                if let Some(suffix) = unit.strip_prefix(&old) {
                    edits.push((range.clone(), quote(&format!("{name}{suffix}"))));
                }
            }
        }
        edits.push((place.range, quote(&new)));
    })?;
    if edits.is_empty() {
        return Ok(None);
    }
    Ok(Some(applied(text, edits)))
}

/// `text` with other texts at some places.
fn applied(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, new) in edits {
        out.push_str(&text[at..range.start]);
        out.push_str(&new);
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// One place where a file names a library item.
struct Place<'a> {
    kind: LibraryKind,
    id: &'a str,
    owner: &'a str,
    /// Where the id stands, with its quotes.
    range: Range<usize>,
    /// Whether it is in a copy of a library symbol.
    copy: bool,
    /// The units of such a copy with the places of their names, and its Value field, which follows
    /// the name when it was the same.
    units: Vec<(Range<usize>, String)>,
}

/// A list with its lists and atoms, placed in the whole file.
struct Inner<'a>(RootLists<'a>, usize);

impl<'a> Inner<'a> {
    fn read(text: &'a str, range: &Range<usize>) -> Result<Self, LibraryError> {
        Ok(Self(root_lists(&text[range.clone()])?, range.start))
    }

    fn lists(&self) -> impl Iterator<Item = (Range<usize>, &Node<'a>)> {
        let lists = self.0.lists.iter();
        lists.map(|(r, n)| (r.start + self.1..r.end + self.1, n))
    }

    /// The place of an argument, the first being 0.
    fn argument(&self, index: usize) -> Option<Range<usize>> {
        let (r, _) = self.0.atoms.get(index + 1)?;
        Some(r.start + self.1..r.end + self.1)
    }
}

/// The reference of a footprint. Before KiCad 8 it is a text.
fn reference_of<'n>(footprint: &'n Node<'_>) -> &'n str {
    property(footprint, "Reference")
        .or_else(|| {
            let mut texts = footprint.children("fp_text");
            let text = texts.find(|t| t.arg_str(0) == Some("reference"))?;
            text.arg_str(1)
        })
        .unwrap_or_default()
}

fn property<'n>(node: &'n Node<'_>, name: &str) -> Option<&'n str> {
    let mut all = node.children("property");
    all.find(|p| p.arg_str(0) == Some(name))?.arg_str(1)
}

fn each(text: &str, mut found: impl FnMut(Place<'_>)) -> Result<(), LibraryError> {
    let root = root_keyword(text);
    if !matches!(root, "kicad_sch" | "kicad_pcb" | "kicad_symbol_lib") {
        return Err(crate::library::wrong_file(text, "kicad_sch"));
    }
    for (range, node) in &root_lists(text)?.lists {
        match (root, node.head()) {
            // `module` up to KiCad 5.
            ("kicad_pcb", Some("footprint" | "module")) => {
                let inner = Inner::read(text, range)?;
                if let (Some(id), Some(range)) = (node.arg_str(0), inner.argument(0)) {
                    found(Place {
                        kind: LibraryKind::Footprint,
                        id,
                        owner: reference_of(node),
                        range,
                        copy: false,
                        units: Vec::new(),
                    });
                }
            }
            ("kicad_sch", Some("lib_symbols")) => {
                for (range, symbol) in Inner::read(text, range)?.lists() {
                    copy(text, &range, symbol, &mut found)?;
                }
            }
            ("kicad_sch", Some("symbol")) => {
                let owner = property(node, "Reference").unwrap_or_default();
                let inner = Inner::read(text, range)?;
                for (range, child) in inner.lists().filter(|(_, n)| n.is("lib_id")) {
                    let range = Inner::read(text, &range)?.argument(0);
                    if let (Some(id), Some(range)) = (child.arg_str(0), range) {
                        found(Place {
                            kind: LibraryKind::Symbol,
                            id,
                            owner,
                            range,
                            copy: false,
                            units: Vec::new(),
                        });
                    }
                }
                footprint(text, &inner, owner, false, &mut found)?;
            }
            ("kicad_symbol_lib", Some("symbol")) => {
                let owner = node.arg_str(0).unwrap_or_default();
                footprint(text, &Inner::read(text, range)?, owner, false, &mut found)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The copy of a library symbol in a schematic.
fn copy(
    text: &str,
    range: &Range<usize>,
    symbol: &Node<'_>,
    found: &mut impl FnMut(Place<'_>),
) -> Result<(), LibraryError> {
    let inner = Inner::read(text, range)?;
    let mut units = Vec::new();
    for (range, unit) in inner.lists().filter(|(_, n)| n.is("symbol")) {
        let place = Inner::read(text, &range)?.argument(0);
        if let (Some(name), Some(place)) = (unit.arg_str(0), place) {
            units.push((place, name.to_owned()));
        }
    }
    if let (Some(id), Some(range)) = (symbol.arg_str(0), inner.argument(0)) {
        let name = id.split_once(':').map_or(id, |(_, n)| n);
        for (range, _) in inner.lists().filter(|(_, n)| has_value(n, name)) {
            units.extend(
                Inner::read(text, &range)?
                    .argument(1)
                    .map(|r| (r, name.to_owned())),
            );
        }
        found(Place {
            kind: LibraryKind::Symbol,
            id,
            owner: "",
            range,
            copy: true,
            units,
        });
    }
    footprint(text, &inner, "", true, found)
}

/// The Footprint field of a symbol.
fn footprint(
    text: &str,
    symbol: &Inner<'_>,
    owner: &str,
    copy: bool,
    found: &mut impl FnMut(Place<'_>),
) -> Result<(), LibraryError> {
    let field = |n: &Node<'_>| n.is("property") && n.arg_str(0) == Some("Footprint");
    for (range, node) in symbol.lists().filter(|(_, n)| field(n)) {
        let range = Inner::read(text, &range)?.argument(1);
        if let (Some(id), Some(range)) = (node.arg_str(1).filter(|id| !id.is_empty()), range) {
            found(Place {
                kind: LibraryKind::Footprint,
                id,
                owner,
                range,
                copy,
                units: Vec::new(),
            });
        }
    }
    Ok(())
}

/// See [`crate::library::copy_symbol`] and [`crate::library::replace_symbol`].
pub(crate) fn copy_symbol(copy: &SymbolCopy<'_>, replace: bool) -> Result<String, LibraryError> {
    let read = |text| crate::library::read_root(text, "kicad_symbol_lib");
    let (name, new_name) = (&*symbol_id(copy.name), &*symbol_id(copy.new_name));
    let source = read(copy.from)?;
    let named = |lists: &RootLists<'_>, name: &str| {
        let mut all = lists.lists.iter().filter(|(_, n)| n.is("symbol"));
        all.rfind(|(_, n)| n.arg_str(0) == Some(name))
            .map(|(r, n)| (r.clone(), n.value("extends").map(str::to_owned)))
    };
    let (range, base) =
        named(&source, name).ok_or_else(|| LibraryError::Missing(copy.name.to_owned()))?;
    if copy.new_name.is_empty() {
        return Err(LibraryError::NoName);
    }
    let version = crate::library::version;
    let empty;
    let into = if let Some(into) = copy.into {
        into
    } else {
        // One that states no version gives one that states none, which is read by the same rules.
        let stated = match version(&source) {
            crate::write::NEWEST => String::new(),
            version => format!("\t(version {version})\n"),
        };
        empty = format!("(kicad_symbol_lib\n{stated}\t(generator \"kicad-tools\")\n)\n");
        &empty
    };
    let target = read(into)?;
    let old = named(&target, new_name).map(|(range, _)| range);
    if old.is_some() && !replace {
        return Err(LibraryError::Exists(copy.new_name.to_owned()));
    }
    if let Some(base) = base.filter(|b| named(&target, b).is_none()) {
        return Err(LibraryError::MissingParent {
            symbol: copy.name.to_owned(),
            parent: base,
        });
    }
    if version(&source) > version(&target) {
        return Err(LibraryError::Unsupported(
            "the other library is of an older format: save it once with KiCad's symbol editor"
                .into(),
        ));
    }
    let entry = patch::renamed(&copy.from[range], name, new_name)?;
    let entry = with_value(&entry, name, new_name)?;
    if let Some(old) = old {
        return Ok(applied(into, vec![(old, entry)]));
    }
    Ok(crate::library::insert(
        into,
        target.end,
        &format!("\t{entry}\n"),
    ))
}

/// See [`crate::library::rename_symbol`].
pub(crate) fn rename_symbol(text: &str, name: &str, new: &str) -> Result<String, LibraryError> {
    let (name, new) = (&*symbol_id(name), &*symbol_id(new));
    let root = crate::library::read_root(text, "kicad_symbol_lib")?;
    let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
    if new.is_empty() {
        return Err(LibraryError::NoName);
    }
    if symbols().any(|(_, n)| n.arg_str(0) == Some(new)) {
        return Err(LibraryError::Exists(new.to_owned()));
    }
    let (range, _) = symbols()
        .rfind(|(_, n)| n.arg_str(0) == Some(name))
        .ok_or_else(|| LibraryError::Missing(name.to_owned()))?;
    let entry = patch::renamed(&text[range.clone()], name, new)?;
    let mut edits = vec![(range.clone(), with_value(&entry, name, new)?)];
    let own = |n: &Node<'_>| n.arg_str(0) == Some(name);
    // The reader hides earlier symbols of the name; they would come forward under it.
    for (earlier, _) in symbols().filter(|(r, n)| own(n) && r != range) {
        edits.push((patch::with_line(text, earlier), String::new()));
    }
    // One that is derived from itself is done with its own entry.
    for (range, _) in symbols().filter(|(_, n)| !own(n) && n.value("extends") == Some(name)) {
        for (range, _) in Inner::read(text, range)?
            .lists()
            .filter(|(_, n)| n.is("extends"))
        {
            edits.extend(
                Inner::read(text, &range)?
                    .argument(0)
                    .map(|r| (r, quote(new))),
            );
        }
    }
    Ok(applied(text, edits))
}

/// See [`crate::library::rename_footprint`].
pub(crate) fn rename_footprint(text: &str, name: &str) -> Result<String, LibraryError> {
    let root = crate::library::read_root(text, "footprint")?;
    let old = root.atoms.get(1).and_then(|(_, n)| n.as_str());
    let (Some(old), false) = (old, name.is_empty()) else {
        return Err(LibraryError::NoName);
    };
    let place = root.atoms[1].0.clone();
    with_value(&applied(text, vec![(place, quote(name))]), old, name)
}

fn has_value(field: &Node<'_>, value: &str) -> bool {
    field.is("property") && field.arg_str(0) == Some("Value") && field.arg_str(1) == Some(value)
}

/// The Value field of an item follows its name when it was the same.
fn with_value(text: &str, old: &str, new: &str) -> Result<String, LibraryError> {
    let item = Inner(root_lists(text)?, 0);
    let mut edits = Vec::new();
    for (range, _) in item.lists().filter(|(_, n)| has_value(n, old)) {
        edits.extend(
            Inner::read(text, &range)?
                .argument(1)
                .map(|r| (r, quote(new))),
        );
    }
    Ok(applied(text, edits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{copy_symbol, rename_footprint, rename_symbol, symbol_names};

    const SHEET: &str = include_str!("../docs/samples/sensor-module.kicad_sch");
    const BOARD: &str = include_str!("../docs/samples/sensor-module.kicad_pcb");
    const PARTS: &str = include_str!("../docs/samples/parts.kicad_sym");

    fn ids(text: &str, kind: LibraryKind) -> Vec<String> {
        let all = links(text).unwrap().into_iter();
        let mut ids: Vec<_> = all.filter(|l| l.kind == kind).map(|l| l.id).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    #[test]
    fn a_schematic_names_symbols_and_footprints() {
        assert!(ids(SHEET, LibraryKind::Symbol).contains(&"parts:R".to_owned()));
        assert!(ids(SHEET, LibraryKind::Footprint).contains(&"parts:R_0603".to_owned()));
        let r1 = links(SHEET).unwrap();
        assert!(r1.iter().any(|l| l.owner == "R1" && l.id == "parts:R"));
        assert!(ids(BOARD, LibraryKind::Footprint).contains(&"parts:R_0603".to_owned()));
        assert_eq!(ids(BOARD, LibraryKind::Symbol), [""; 0]);
        assert!(links("(footprint \"x\")").is_err());
    }

    #[test]
    fn relinking_changes_the_names_alone() {
        let new = |kind, id: &str| {
            (kind == LibraryKind::Symbol && id == "parts:R").then(|| "basic:RES".to_owned())
        };
        let changed = relink(SHEET, new).unwrap().unwrap();
        let symbols = ids(&changed, LibraryKind::Symbol);
        assert!(symbols.contains(&"basic:RES".to_owned()) && !symbols.contains(&"parts:R".into()));
        assert_eq!(
            ids(&changed, LibraryKind::Footprint),
            ids(SHEET, LibraryKind::Footprint)
        );
        // The kept copy and its units follow.
        assert!(
            changed.contains("(symbol \"basic:RES\"") && changed.contains("(symbol \"RES_0_1\"")
        );
        assert!(!changed.contains("(symbol \"R_0_1\""));
        assert_eq!(changed.lines().count(), SHEET.lines().count());
        let back = relink(&changed, |_, id| {
            (id == "basic:RES").then(|| "parts:R".to_owned())
        });
        assert_eq!(back.unwrap().unwrap(), SHEET);
        assert_eq!(relink(BOARD, |_, _| None).unwrap(), None);
    }

    #[test]
    fn copies_a_symbol_as_it_is_written() {
        let one = SymbolCopy {
            from: PARTS,
            name: "R",
            into: None,
            new_name: "RES",
        };
        let library = copy_symbol(&one).unwrap();
        assert_eq!(symbol_names(&library).unwrap(), ["RES"]);
        assert!(library.contains("(symbol \"RES_0_1\""));
        assert_eq!(
            copy_symbol(&SymbolCopy {
                into: Some(&library),
                ..one
            }),
            Err(LibraryError::Exists("RES".into()))
        );
        let missing = SymbolCopy {
            name: "NONE",
            ..one
        };
        assert_eq!(
            copy_symbol(&missing),
            Err(LibraryError::Missing("NONE".into()))
        );

        let derived =
            "(kicad_symbol_lib (version 20241209) (symbol \"A\") (symbol \"B\" (extends \"A\")))";
        let b = SymbolCopy {
            from: derived,
            name: "B",
            into: None,
            new_name: "B",
        };
        assert!(matches!(
            copy_symbol(&b),
            Err(LibraryError::MissingParent { .. })
        ));
        let a = copy_symbol(&SymbolCopy {
            name: "A",
            new_name: "A",
            ..b
        });
        let both = copy_symbol(&SymbolCopy {
            into: Some(&a.unwrap()),
            ..b
        });
        assert_eq!(symbol_names(&both.unwrap()).unwrap(), ["A", "B"]);
        assert_eq!(
            rename_symbol(derived, "A", "C").unwrap(),
            "(kicad_symbol_lib (version 20241209) (symbol \"C\") (symbol \"B\" (extends \"C\")))"
        );
        assert_eq!(
            rename_symbol(derived, "A", "B"),
            Err(LibraryError::Exists("B".into()))
        );
        let old = "(kicad_symbol_lib (version 20211014))";
        let old = copy_symbol(&SymbolCopy {
            into: Some(old),
            ..one
        });
        assert!(matches!(old, Err(LibraryError::Unsupported(_))));
    }

    #[test]
    fn a_footprint_is_renamed_with_the_value_that_was_its_name() {
        let text =
            "(footprint \"A\"\n\t(property \"Value\" \"A\" (at 0 0))\n\t(property \"X\" \"A\"))\n";
        assert_eq!(
            rename_footprint(text, "B \"2\"").unwrap(),
            "(footprint \"B \\\"2\\\"\"\n\t(property \"Value\" \"B \\\"2\\\"\" (at 0 0))\n\t(property \"X\" \"A\"))\n"
        );
        assert_eq!(rename_footprint(text, ""), Err(LibraryError::NoName));
    }

    #[test]
    fn renaming_leaves_no_earlier_symbol_of_the_name() {
        let twice = "(kicad_symbol_lib (version 20241209)\n\t(symbol \"A\" (property \"X\" \"1\"))\n\t(symbol \"A\" (property \"X\" \"2\"))\n)";
        assert_eq!(
            rename_symbol(twice, "A", "B").unwrap(),
            "(kicad_symbol_lib (version 20241209)\n\t(symbol \"B\" (property \"X\" \"2\"))\n)"
        );
        // A damaged library: derived from itself.
        let own = "(kicad_symbol_lib (version 20241209) (symbol \"A\" (extends \"A\")))";
        assert_eq!(
            rename_symbol(own, "A", "B").unwrap(),
            "(kicad_symbol_lib (version 20241209) (symbol \"B\" (extends \"B\")))"
        );
    }

    /// KT-SEXPR-4.3
    #[test]
    fn a_library_without_a_version_is_the_newest() {
        let bare = "(kicad_symbol_lib (symbol \"A\"))";
        let old = "(kicad_symbol_lib (version 20211014) (symbol \"C\"))";
        let copy = |from, name, into| {
            copy_symbol(&SymbolCopy {
                from,
                name,
                into,
                new_name: name,
            })
        };
        assert!(matches!(
            copy(bare, "A", Some(old)),
            Err(LibraryError::Unsupported(_))
        ));
        let both = copy(old, "C", Some(bare)).unwrap();
        assert_eq!(symbol_names(&both).unwrap(), ["A", "C"]);
        assert!(!copy(bare, "A", None).unwrap().contains("version"));
        assert!(copy(old, "C", None).unwrap().contains("(version 20211014)"));
    }

    #[test]
    fn a_board_of_kicad_5_names_its_modules() {
        let old = "(kicad_pcb (version 20171130)\n (module fp:X (layer F.Cu) (fp_text reference R1 (at 0 0)))\n)";
        let found = links(old).unwrap();
        assert_eq!(
            (found[0].id.as_str(), found[0].owner.as_str()),
            ("fp:X", "R1")
        );
        let new = relink(old, |_, _| Some("fp:Z".into())).unwrap().unwrap();
        assert_eq!(new, old.replace("fp:X", "\"fp:Z\""));
    }
}
