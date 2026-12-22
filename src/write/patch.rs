//! Changes an item of a library in place.
//!
//! The item is written twice, as it was read and as it should be. What differs between the two
//! is changed in the original text; the rest of the text stays as it is, whether this crate
//! understands it or not.

use std::collections::BTreeMap;
use std::ops::Range;

use ecad_model::board::{Board, TextRole};
use ecad_model::geometry::{Coord, Point, Shape};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol};

use super::{FootprintOptions, SYMBOL_VERSION, quote};
use crate::library::{LibraryError, wrong_file};
use crate::sexpr::{Node, ParseError, RootLists, root_lists};

/// A change the original text has no counterpart for; holds the keyword.
#[derive(Debug)]
pub(crate) struct Unmatched(String);

impl std::fmt::Display for Unmatched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the file holds its {} items in another way", self.0)
    }
}

impl From<ParseError> for Unmatched {
    fn from(e: ParseError) -> Self {
        Self(e.to_string())
    }
}

/// Changes to a text, by byte range.
#[derive(Default)]
struct Edits(Vec<(Range<usize>, String)>);

impl Edits {
    /// Fails when something in the range already gets another text.
    fn put(&mut self, range: &Range<usize>, new: String) -> Result<(), LibraryError> {
        let overlaps = |r: &Range<usize>| r.start < range.end && range.start < r.end;
        match self.0.iter().find(|(r, _)| overlaps(r)) {
            Some((r, old)) if r == range && *old == new => Ok(()),
            Some(_) => Err(LibraryError::Unsupported(
                "an item that several units share has to change in all of them".to_owned(),
            )),
            None => {
                self.0.push((range.clone(), new));
                Ok(())
            }
        }
    }

    fn apply(mut self, text: &str) -> String {
        // Insertions at one place keep their order.
        self.0.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (range, new) in self.0 {
            out.push_str(&text[at..range.start]);
            out.push_str(&new);
            at = range.end;
        }
        out.push_str(&text[at..]);
        out
    }
}

/// `range` with the blanks before it, up to the end of the line above.
fn with_line(text: &str, range: &Range<usize>) -> Range<usize> {
    let head = text[..range.start].trim_end_matches([' ', '\t']);
    let Some(above) = head.strip_suffix('\n') else {
        return range.clone();
    };
    let above = above.strip_suffix('\r').unwrap_or(above);
    let line = above.rsplit('\n').next().unwrap_or(above);
    if line.trim_start().starts_with('#') {
        // What follows would become part of the comment.
        return range.clone();
    }
    above.len()..range.end
}

/// `text` without what is at `range`.
pub(crate) fn without(text: &str, range: &Range<usize>) -> String {
    let range = with_line(text, range);
    format!("{}{}", &text[..range.start], &text[range.end..])
}

/// `new` on a line of its own after `at`, indented like the line of `at`.
fn line_after(text: &str, at: usize, new: &str) -> String {
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = text[line..]
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect();
    format!("\n{indent}{}", new.trim())
}

/// Tells whether two items have something in common.
type Same<'a, T> = &'a dyn Fn(&T, &T) -> bool;

/// How the items of one list become those of another: pairs of indices. A removed item has no
/// second index, a new one no first. `alike` holds what tells that an item is the same one
/// changed, best first.
fn align<T>(
    before: &[T],
    after: &[T],
    equal: impl Fn(&T, &T) -> bool,
    alike: &[Same<'_, T>],
) -> Vec<(Option<usize>, Option<usize>)> {
    let head = before.iter().zip(after).take_while(|(b, a)| equal(b, a));
    let head = head.count();
    let (b, a) = (&before[head..], &after[head..]);
    let tail = b.iter().rev().zip(a.iter().rev());
    let tail = tail.take_while(|(b, a)| equal(b, a)).count();
    let middle_b = head..before.len() - tail;
    let mut free: Vec<usize> = (head..after.len() - tail).collect();
    let mut out: Vec<(Option<usize>, Option<usize>)> = Vec::new();
    let mut left: Vec<usize> = middle_b.collect();
    for test in [&[&equal as Same<'_, T>], alike].concat() {
        left.retain(|&i| {
            let Some(k) = free.iter().position(|&j| test(&before[i], &after[j])) else {
                return true;
            };
            out.push((Some(i), Some(free.remove(k))));
            false
        });
    }
    out.extend(left.into_iter().map(|i| (Some(i), None)));
    out.extend(free.into_iter().map(|j| (None, Some(j))));
    out.retain(|(i, j)| match (i, j) {
        (Some(i), Some(j)) => !equal(&before[*i], &after[*j]),
        _ => true,
    });
    out.sort_by_key(|(i, j)| (i.is_none(), *i, *j));
    out
}

type Item<'a> = (Range<usize>, Node<'a>);

/// Tells whether an atom of a file is one the reader does not take over, so that a change has to
/// leave it. `more` is set when the file has more atoms than this crate wrote in their place.
fn unread(head: &str, atom: &Node<'_>, more: bool, leaf: bool) -> bool {
    let text = atom.as_str().unwrap_or("");
    match head {
        "attr" => !matches!(
            text,
            "smd" | "through_hole" | "virtual" | "board_only" | "exclude_from_bom" | "dnp"
        ),
        // A pad can also be on drawing layers.
        "layers" => ![".Cu", ".Mask", ".Paste"].iter().any(|k| text.ends_with(k)),
        "at" => text == "unlocked",
        // A flag of a larger item, such as `locked`.
        _ => {
            let word = |c: char| c.is_ascii_lowercase() || c == '_';
            more && !leaf && matches!(atom, Node::Atom(t) if t.chars().all(word))
        }
    }
}

/// Two atoms with the same meaning: `1.0` is `1`, and a word is the same with quotes.
fn same_atom(x: &Node<'_>, y: &Node<'_>) -> bool {
    x.as_str() == y.as_str()
        || matches!((x, y), (Node::Atom(_), Node::Atom(_)))
            && x.as_f64()
                .zip(y.as_f64())
                .is_some_and(|(x, y)| (x - y).abs() <= TOLERANCE)
}

/// What the atoms of the list `original` become when those of `before` change to those of
/// `after`.
fn patch_atoms(
    (original, ol): (&str, &RootLists<'_>),
    bl: &RootLists<'_>,
    (after, al): (&str, &RootLists<'_>),
    edits: &mut Edits,
) -> Result<(), LibraryError> {
    let (b, a) = (&bl.atoms[..], &al.atoms[..]);
    let head = ol.atoms.first().and_then(|(_, n)| n.as_str()).unwrap_or("");
    let leaf = ol.lists.is_empty();
    let more = ol.atoms.len() > b.len();
    let of_before = |n: &Node<'_>| b.iter().any(|(_, x)| same_atom(x, n));
    let o: Vec<&Item<'_>> = ol
        .atoms
        .iter()
        .enumerate()
        .filter(|(i, (_, n))| *i == 0 || of_before(n) || !unread(head, n, more, leaf))
        .map(|(_, item)| item)
        .collect();
    let from = b
        .iter()
        .zip(a)
        .take_while(|((_, b), (_, a))| b == a)
        .count();
    let tail = b[from..].iter().rev().zip(a[from..].iter().rev());
    let tail = tail.take_while(|((_, b), (_, a))| b == a).count();
    let known = o.len() == b.len()
        && (!leaf
            || o.iter()
                .zip(b)
                .skip(1)
                .all(|((_, o), (_, b))| same_atom(o, b)));
    // A list of plain values that is spelled in another way gets all the new ones.
    let (old, new) = if known {
        (&o[from..b.len() - tail], &a[from..a.len() - tail])
    } else if leaf {
        (&o[1..], &a[1..])
    } else {
        return Err(Unmatched(head.to_owned()).into());
    };
    let spelled = |item: &Item<'_>| after[item.0.clone()].to_owned();
    for (r, new) in old.iter().map(|(r, _)| r).zip(new) {
        edits.put(r, spelled(new))?;
    }
    for (r, _) in old.iter().skip(new.len()) {
        let blank = original[..r.start].trim_end().len();
        edits.put(&(blank..r.end), String::new())?;
    }
    if new.len() > old.len() {
        let before_new = if known { from.saturating_sub(1) } else { 0 };
        let last = old.last().copied().or(o.get(before_new).copied());
        let at = last.map_or(ol.end, |(r, _)| r.end);
        let more = new[old.len()..]
            .iter()
            .fold(String::new(), |text, n| text + " " + &spelled(n));
        edits.put(&(at..at), more)?;
    }
    Ok(())
}

/// The name a list goes by among others of its kind.
fn name_of<'n>(n: &'n Node<'_>) -> Option<&'n str> {
    match n.head() {
        Some("file") => n.value("name"),
        Some("property") => crate::sch::property_parts(n).map(|(_, name, _)| name),
        _ => n.arg_str(0),
    }
}

/// The reference and the value of a footprint, which KiCad 7 and older write as `fp_text`.
fn old_field(n: &Node<'_>) -> bool {
    n.is("fp_text") && matches!(n.arg_str(0), Some("reference" | "value"))
}

/// `(property "Reference" …)` as `(fp_text reference …)`.
fn as_old_field(property: &str) -> String {
    for (key, old) in [("Reference", "reference"), ("Value", "value")] {
        if let Some(rest) = property.strip_prefix(&format!("(property \"{key}\"")) {
            return format!("(fp_text {old}{rest}");
        }
    }
    property.to_owned()
}

/// A new field of an old library with a number that no other field has.
fn with_free_id(property: &str, others: &[&Item<'_>]) -> Result<String, ParseError> {
    let lists = root_lists(property)?.lists;
    let Some((r, _)) = lists.iter().find(|(_, n)| n.is("id")) else {
        return Ok(property.to_owned());
    };
    let ids = others
        .iter()
        .filter_map(|(_, n)| n.value("id")?.parse::<u32>().ok());
    let id = ids.max().map_or(0, |id| id.saturating_add(1));
    Ok(format!(
        "{}(id {id}){}",
        &property[..r.start],
        &property[r.end..]
    ))
}

/// Applies to the list `original` what changed from `before` to `after`.
fn patch(original: &str, before: &str, after: &str) -> Result<String, LibraryError> {
    let (ol, bl, al) = (
        root_lists(original)?,
        root_lists(before)?,
        root_lists(after)?,
    );
    let nodes = |l: &[Item<'_>], m: &[Item<'_>]| {
        l.len() == m.len() && l.iter().zip(m).all(|((_, x), (_, y))| x == y)
    };
    let same_atoms = nodes(&bl.atoms, &al.atoms);
    if same_atoms && nodes(&bl.lists, &al.lists) {
        return Ok(original.to_owned());
    }
    // The order of points counts, and the data of a file is one piece.
    if al
        .atoms
        .first()
        .is_some_and(|(_, n)| matches!(n.as_str(), Some("pts" | "data")))
    {
        return Ok(after.trim().to_owned());
    }
    let mut edits = Edits::default();
    if !same_atoms {
        patch_atoms((original, &ol), &bl, (after, &al), &mut edits)?;
    }
    let mut heads: Vec<&str> = Vec::new();
    for (_, n) in bl.lists.iter().chain(&al.lists) {
        let h = n.head().unwrap_or("");
        // The number of a field in an old library says nothing.
        if h != "id" && !heads.contains(&h) {
            heads.push(h);
        }
    }
    for h in heads {
        fn of<'l, 'a>(l: &'l RootLists<'a>, h: &str) -> Vec<&'l Item<'a>> {
            let lists = l.lists.iter();
            let lists = lists.filter(|(_, n)| n.head().unwrap_or("") == h && !old_field(n));
            lists.collect()
        }
        let (os, bs, as_) = (of(&ol, h), of(&bl, h), of(&al, h));
        // Named items are found by name; the rest have to be the same number of them.
        let named = matches!(h, "property" | "file");
        let place = |n: &Node<'_>| {
            let at = n.child("at")?;
            Some((at.arg_f64(0)?, at.arg_f64(1)?))
        };
        // A pad with another number at the same place is that pad renumbered.
        let numbered = matches!(h, "pad" | "pin");
        let changes = align(
            &bs,
            &as_,
            |x, y| x.1 == y.1,
            &[&|x, y| name_of(&x.1) == name_of(&y.1), &|x, y| {
                !named && (!numbered || place(&x.1) == place(&y.1))
            }],
        );
        for (i, j) in changes {
            let new = j.map(|j| &after[as_[j].0.clone()]);
            let old = i.map(|i| &before[bs[i].0.clone()]);
            let at_original = match i {
                // What the reader leaves out can be in the file all the same.
                None if h == "attr" => {
                    if let (Some((r, _)), Some(new)) = (os.first(), new) {
                        edits.put(r, patch(&original[r.clone()], "(attr)", new)?)?;
                        continue;
                    }
                    None
                }
                // Another list of plain values stands for one setting.
                None if bs.is_empty() && as_.len() == 1 && as_[0].1.lists().next().is_none() => {
                    os.first().filter(|_| os.len() == 1).copied()
                }
                None => None,
                Some(i) if named => {
                    let wanted = name_of(&bs[i].1);
                    // The last one of a name counts, as in the readers.
                    os.iter().rfind(|(_, n)| name_of(n) == wanted).copied()
                }
                Some(i) if os.len() == bs.len() => Some(os[i]),
                // The writer states what the file leaves to a default.
                Some(_) if os.is_empty() && bs.len() == 1 => None,
                Some(_) => return Err(Unmatched(h.to_owned()).into()),
            };
            if let (None, Some(old), Some(i)) = (at_original, old, i)
                && h == "property"
                && let Some(name @ ("Reference" | "Value")) = name_of(&bs[i].1)
                && let Some((r, _)) = ol.lists.iter().find(|(_, n)| {
                    old_field(n) && n.arg_str(0).is_some_and(|k| k.eq_ignore_ascii_case(name))
                })
            {
                let new = new.map(as_old_field).unwrap_or_default();
                let new = patch(&original[r.clone()], &as_old_field(old), &new)?;
                edits.put(r, new)?;
                continue;
            }
            match (at_original, new) {
                (Some((r, _)), Some(new)) => {
                    let new = match old {
                        Some(old) => patch(&original[r.clone()], old, new)?,
                        None => new.to_owned(),
                    };
                    edits.put(r, new)?;
                }
                (Some((r, _)), None) => {
                    let old = old.unwrap_or_default();
                    // Only the 3D models of the embedded files, and the read part of the
                    // attributes, are known to be gone.
                    if matches!(h, "embedded_files" | "attr") {
                        let left = patch(&original[r.clone()], old, &format!("({h})"))?;
                        if crate::sexpr::parse(&left)?.items().len() > 1 {
                            edits.put(r, left)?;
                            continue;
                        }
                    }
                    edits.put(&with_line(original, r), String::new())?;
                }
                (None, Some(new)) => {
                    let new = match h {
                        "property" => with_free_id(new, &os)?,
                        _ => new.to_owned(),
                    };
                    let last = os.last().map(|(r, _)| r);
                    let (at_end, new) = match last.or(ol.lists.last().map(|(r, _)| r)) {
                        Some(r) if original.contains('\n') => {
                            (r.end, line_after(original, r.start, &new))
                        }
                        Some(r) => (r.end, format!(" {}", new.trim())),
                        None => (ol.end, format!(" {}", new.trim())),
                    };
                    edits.put(&(at_end..at_end), new)?;
                }
                (None, None) => {}
            }
        }
    }
    Ok(edits.apply(original))
}

/// Differences up to this many millimetres (or parts of one, for a ratio) come from rounding.
const TOLERANCE: f64 = 1e-5;

/// Tells whether two written items mean the same, whatever the order of what they hold.
fn alike(x: &Node<'_>, y: &Node<'_>) -> bool {
    let atoms = |n| {
        let items = Node::items(n).iter();
        items.filter(|i| !matches!(i, Node::List(_)))
    };
    let lists = |n| -> Vec<&Node<'_>> {
        let items = Node::items(n).iter();
        items
            .filter(|i| matches!(i, Node::List(_)) && !i.is("id"))
            .collect()
    };
    if atoms(x).count() != atoms(y).count() || !atoms(x).zip(atoms(y)).all(|(x, y)| same_atom(x, y))
    {
        return false;
    }
    let (xs, mut ys) = (lists(x), lists(y));
    if xs.len() != ys.len() {
        return false;
    }
    if x.is("pts") {
        return xs.iter().zip(ys).all(|(x, y)| alike(x, y));
    }
    // From the end, where the counterpart usually is.
    xs.iter().rev().all(|x| {
        let found = ys.iter().rposition(|y| alike(x, y));
        found.map(|i| ys.remove(i)).is_some()
    })
}

/// Fails unless `result`, the changed item as it is read back and written, is the one that was
/// wanted, or what `again` makes of that by the same way.
fn check(
    result: &str,
    wanted: &str,
    again: impl FnOnce() -> Option<String>,
) -> Result<(), LibraryError> {
    let result = crate::sexpr::parse(result)?;
    let is = |t: &str| crate::sexpr::parse(t).is_ok_and(|t| alike(&result, &t));
    if is(wanted) || again().is_some_and(|t| is(&t)) {
        return Ok(());
    }
    Err(LibraryError::Unsupported(
        "the change does not fit the way the file holds this item, such as a pin that several \
         units share and that changes in one of them"
            .to_owned(),
    ))
}

/// Carries a change of the property `key` over to `field`, the field it was read from.
fn follow(before: &BTreeMap<String, String>, after: &mut BTreeMap<String, String>) {
    for (key, field) in [
        ("description", "Description"),
        ("description", "ki_description"),
        ("datasheet", "Datasheet"),
    ] {
        let old = before.get(field);
        if old.is_some_and(|v| !v.is_empty() && before.get(key) == Some(v))
            && after.get(field) == old
            && after.get(key) != old
        {
            let new = after.get(key).cloned().unwrap_or_default();
            after.insert(field.to_owned(), new);
        }
    }
}

/// `after` with the texts of the fields whose property alone was changed or removed.
fn with_field_texts(before: &Board, after: &Board) -> Board {
    let mut after = after.clone();
    let (Some(old), Some(new)) = (before.components.first(), after.components.first_mut()) else {
        return after;
    };
    follow(&old.properties, &mut new.properties);
    let mut used = Vec::new();
    for (key, value) in &old.properties {
        // The writer finds the text of a field in the same way.
        if matches!(
            key.as_str(),
            "Reference" | "Value" | "description" | "datasheet" | "tags"
        ) {
            continue;
        }
        let text = before.texts.iter().enumerate().find(|(i, t)| {
            !used.contains(i)
                && t.role == TextRole::Plain
                && t.component == Some(0)
                && t.text.text == *value
        });
        let Some((i, text)) = text else { continue };
        used.push(i);
        let new = new.properties.get(key);
        if new == Some(value) {
            continue;
        }
        if let Some(k) = after.texts.iter().position(|t| t == text) {
            match new {
                Some(new) => after.texts[k].text.text.clone_from(new),
                None => drop(after.texts.remove(k)),
            }
        }
    }
    after
}

/// See [`crate::library::update_footprint`].
pub(crate) fn footprint(text: &str, after: &Board) -> Result<String, LibraryError> {
    let design = crate::read_footprint("", text).map_err(|e| match e {
        crate::Error::Syntax(e) => LibraryError::Syntax(e),
        _ => wrong_file(text, "footprint"),
    })?;
    let options = FootprintOptions {
        embed_models: true,
        ..FootprintOptions::default()
    };
    let write = |b: &Board| {
        super::footprint(b, &options).map_err(|e| LibraryError::Unsupported(e.to_string()))
    };
    let read = |t: &str| crate::read_footprint("", t).ok()?.footprints.pop();
    let before = &design.footprints[0];
    let (b, a) = (write(before)?, write(&with_field_texts(before, after))?);
    let whole = root_lists(text)?;
    let library = whole
        .atoms
        .first()
        .is_some_and(|(_, n)| n.as_str() == Some("kicad_footprint_lib"));
    let range = if library {
        // A library header around the one footprint.
        let inner = whole.lists.iter().find(|(_, n)| n.is("footprint"));
        inner
            .ok_or_else(|| wrong_file(text, "footprint"))?
            .0
            .clone()
    } else {
        crate::sexpr::root_start(text)..whole.end + 1
    };
    let new = patch(&text[range.clone()], &b, &a)?;
    let new = format!("{}{new}{}", &text[..range.start], &text[range.end..]);
    if a != b {
        let result = read(&new).ok_or_else(|| Unmatched("footprint".to_owned()))?;
        check(&write(&result)?, &a, || write(&read(&a)?).ok())?;
    }
    Ok(new)
}

/// The unit and body style in the name of a unit, `NAME_1_1`.
fn unit_of(n: &Node<'_>) -> Option<(u32, u32)> {
    let mut parts = n.arg_str(0)?.rsplitn(3, '_');
    let style = parts.next()?.parse().ok()?;
    Some((parts.next()?.parse().ok()?, style))
}

fn point(n: &Node<'_>, key: &str) -> Option<Point> {
    let at = n.child(key)?;
    Some(Point::from_mm(at.arg_f64(0)?, at.arg_f64(1)?))
}

fn units(s: &SchSymbol) -> Vec<(u32, &[Pin], &[SchGraphic])> {
    let mut out = vec![(s.unit.max(1), &s.pins[..], &s.graphics[..])];
    let others = s.other_units.iter();
    out.extend(others.map(|u| (u.unit, &u.pins[..], &u.graphics[..])));
    out
}

/// See [`crate::library::update_symbol`].
pub(crate) fn symbol(text: &str, name: &str, after: &SchSymbol) -> Result<String, LibraryError> {
    let unsupported = |why: String| Err(LibraryError::Unsupported(why));
    let missing = || LibraryError::Missing(name.to_owned());
    let design =
        crate::read_symbol_library("", text).map_err(|_| wrong_file(text, "kicad_symbol_lib"))?;
    let before = design.symbols.iter().find(|s| s.lib_id == name);
    let before = before.ok_or_else(missing)?;
    let root = root_lists(text)?;
    let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
    let (range, node) = symbols()
        .rfind(|(_, n)| n.arg_str(0) == Some(name))
        .ok_or_else(missing)?;
    let version = design.source.version.as_ref();
    let version = version
        .and_then(|v| v.parse().ok())
        .unwrap_or(SYMBOL_VERSION);
    let entry = &text[range.clone()];
    let new_name = super::base_name(after);
    if new_name.is_empty() {
        return Err(LibraryError::NoName);
    }
    let mut after = after.clone();
    follow(&before.properties, &mut after.properties);
    let after = &after;

    // The pins and drawings, in the units they are in.
    let lists = root_lists(entry)?;
    let bodies: Vec<_> = lists
        .lists
        .iter()
        .filter(|(_, n)| n.is("symbol"))
        .filter_map(|(r, n)| Some((r, n, unit_of(n)?)))
        .collect();
    let mut inside: Vec<(Range<usize>, Node<'_>, u32)> = Vec::new();
    for (r, _, (unit, _)) in &bodies {
        for (inner, n) in root_lists(&entry[(*r).clone()])?.lists {
            inside.push((r.start + inner.start..r.start + inner.end, n, *unit));
        }
    }
    let mut edits = Edits::default();
    let (old_units, new_units) = (units(before), units(after));
    if old_units
        .iter()
        .map(|u| u.0)
        .ne(new_units.iter().map(|u| u.0))
    {
        return unsupported("units cannot be added or removed in place".to_owned());
    }
    for (old, new) in old_units.iter().zip(&new_units) {
        if old.1 == new.1 && old.2 == new.2 {
            continue;
        }
        if let Some(base) = node.value("extends") {
            return unsupported(format!(
                "{name} is derived from {base}, which holds its pins and drawing"
            ));
        }
        if bodies.iter().any(|(_, _, (_, style))| *style > 1) {
            return unsupported(format!(
                "{name} has an alternate body, whose pins would no longer agree"
            ));
        }
        // What the unit shows: its own items and those of all units.
        let shown = || inside.iter().filter(|(_, _, u)| *u == 0 || *u == old.0);
        let write = |p: &Pin| super::symbol::pin(p, version, false);
        let number = |a: &Pin, b: &Pin| a.number == b.number;
        let place = |a: &Pin, b: &Pin| a.position == b.position;
        for (i, j) in align(old.1, new.1, |a, b| a == b, &[&number, &place]) {
            let Some(i) = i else {
                let new_pin = write(&new.1[j.unwrap_or_default()]);
                let body = bodies.iter().find(|(_, _, u)| *u == (old.0, 1));
                let (at, new_pin) = match body {
                    Some((r, _, _)) => {
                        let pins = inside.iter().filter(|(p, ..)| r.contains(&p.start));
                        match pins.max_by_key(|(p, ..)| p.start) {
                            Some((p, ..)) => (p.end, line_after(entry, p.start, &new_pin)),
                            None => (r.end - 1, format!("\n{new_pin}\t\t")),
                        }
                    }
                    None => (
                        lists.end,
                        format!(
                            "\t(symbol {}\n{new_pin}\t\t)\n\t",
                            quote(&format!("{name}_{}_1", old.0))
                        ),
                    ),
                };
                edits.0.push((at..at, new_pin));
                continue;
            };
            let pin = &old.1[i];
            let mut found = false;
            for (r, ..) in shown().filter(|(_, n, _)| {
                n.is("pin")
                    && n.value("number") == Some(pin.number.as_str())
                    && point(n, "at") == Some(pin.position)
            }) {
                found = true;
                match j {
                    Some(j) => {
                        let new = patch(&entry[r.clone()], &write(pin), &write(&new.1[j]))?;
                        edits.put(r, new)?;
                    }
                    None => edits.put(&with_line(entry, r), String::new())?,
                }
            }
            if !found {
                return unsupported(format!("pin {} was not found in the file", pin.number));
            }
        }
        if old.2.len() != new.2.len() {
            return unsupported("drawings cannot be added or removed in place".to_owned());
        }
        for (b, a) in old.2.iter().zip(new.2).filter(|(b, a)| b != a) {
            let (
                Shape::Rect { min, max, .. },
                Shape::Rect {
                    min: low,
                    max: high,
                    ..
                },
            ) = (&b.shape, &a.shape)
            else {
                return unsupported("only rectangles can change in place".to_owned());
            };
            let corners = |p: Point, q: Point| -> [Coord; 4] {
                [p.x.min(q.x), p.y.min(q.y), p.x.max(q.x), p.y.max(q.y)]
            };
            let wanted = corners(*min, *max);
            let write = |g: &SchGraphic, from: Point, to: Point| {
                let g = SchGraphic {
                    shape: Shape::Rect {
                        min: from,
                        max: to,
                        corner_radius: 0,
                    },
                    ..g.clone()
                };
                super::symbol::graphic(&g, version)
            };
            // The file can start a rectangle at any corner.
            let moved = |p: Point| {
                Point::new(
                    if p.x == min.x { low.x } else { high.x },
                    if p.y == min.y { low.y } else { high.y },
                )
            };
            let mut found = false;
            for (r, n, _) in shown().filter(|(_, n, _)| n.is("rectangle")) {
                let Some((p, q)) = point(n, "start").zip(point(n, "end")) else {
                    continue;
                };
                if corners(p, q) == wanted {
                    found = true;
                    let (b, a) = (write(b, p, q), write(a, moved(p), moved(q)));
                    edits.put(r, patch(&entry[r.clone()], &b, &a)?)?;
                }
            }
            if !found {
                return unsupported("the body was not found in the file".to_owned());
            }
        }
    }
    let changed = edits.apply(entry);

    // Fields and flags.
    let bare = |s: &SchSymbol| {
        let bare = SchSymbol {
            lib_id: name.to_owned(),
            pins: Vec::new(),
            graphics: Vec::new(),
            other_units: Vec::new(),
            ..s.clone()
        };
        super::symbol(&bare, version)
    };
    let mut entry = patch(&changed, &bare(before), &bare(after))?;

    if new_name != name {
        if symbols().any(|(_, n)| n.arg_str(0) == Some(new_name)) {
            return Err(LibraryError::Exists(new_name.to_owned()));
        }
        entry = renamed(&entry, name, new_name)?;
    }
    let mut out = Edits::default();
    out.0.push((range.clone(), entry));
    if new_name != name {
        for (r, _) in symbols().filter(|(_, n)| n.value("extends") == Some(name)) {
            let derived = &text[r.clone()];
            let lists = root_lists(derived)?;
            if let Some((e, _)) = lists.lists.iter().find(|(_, n)| n.is("extends")) {
                let new = format!("(extends {})", quote(new_name));
                out.0.push((r.start + e.start..r.start + e.end, new));
            }
        }
    }
    let new = out.apply(text);
    let wanted = super::symbol(after, version);
    if wanted != super::symbol(before, version) {
        let write = |t: &str| {
            let design = crate::read_symbol_library("", t).ok()?;
            let symbol = design.symbols.iter().find(|s| s.lib_id == new_name)?;
            Some(super::symbol(symbol, version))
        };
        let result = write(&new).ok_or_else(|| Unmatched("symbol".to_owned()))?;
        check(&result, &wanted, || {
            write(&format!("(kicad_symbol_lib (version {version}) {wanted})"))
        })?;
    }
    Ok(new)
}

/// The symbol `entry` and its units under a new name.
pub(crate) fn renamed(entry: &str, old: &str, new: &str) -> Result<String, LibraryError> {
    /// The place of the first argument.
    fn argument(text: &str) -> Range<usize> {
        let start = text.find("symbol").map_or(0, |i| i + "symbol".len());
        let blank = text[start..].len() - text[start..].trim_start().len();
        let start = start + blank;
        let rest = &text[start..];
        let len = if rest.starts_with('"') {
            let mut escaped = false;
            let end = rest.char_indices().skip(1).find(|&(_, c)| {
                let quote = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                quote
            });
            end.map_or(rest.len(), |(i, _)| i + 1)
        } else {
            rest.find(|c: char| c.is_whitespace() || matches!(c, '(' | ')'))
                .unwrap_or(rest.len())
        };
        start..start + len
    }
    let mut edits = Edits::default();
    edits.0.push((argument(entry), quote(new)));
    for (r, n) in root_lists(entry)?
        .lists
        .iter()
        .filter(|(_, n)| n.is("symbol"))
    {
        let suffix = n.arg_str(0).and_then(|n| n.strip_prefix(old));
        if let Some(suffix) = suffix {
            let a = argument(&entry[r.clone()]);
            let new = quote(&format!("{new}{suffix}"));
            edits.0.push((r.start + a.start..r.start + a.end, new));
        }
    }
    Ok(edits.apply(entry))
}

#[cfg(test)]
mod tests {
    use ecad_model::board::{Pad, PadShape};
    use ecad_model::schematic::{PinDecoration, PinElectrical};

    use super::*;
    use crate::library::{remove_symbol, update_footprint, update_symbol};

    /// Spelled in ways this crate does not write, with entries it does not read.
    const SYMBOLS: &str = r#"(kicad_symbol_lib (version 20241209) (generator "x")
	(symbol "BUF"  (pin_names (offset 1.016))
		(future 1 "two")
		(property "Reference" "U" (at 0 7.62 0) (effects (font (size 1.27 1.27))))
		(property "Value" "BUF" (at 0 -7.62 0) (effects (font (size 1.27 1.27) (italic yes))))
		(property "MPN" "OLD" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(symbol "BUF_0_1"
			(rectangle (start -5.08 5.08) (end 5.08 -5.08) (stroke (width 0.254) (type default)) (fill (type background)))
			(pin power_in line (at 0 7.62 270) (length 2.54) (name "VCC" (effects (font (size 1.27 1.27)))) (number "8" (effects (font (size 1.27 1.27))))))
		(symbol "BUF_1_1"
			(pin input line (at -7.62 0 0) (length 2.54)
				(name "A" (effects (font (size 1.27 1.27))))
				(number "1" (effects (font (size 1.0 1.0))))
				(alternate "A_ALT" output line))
			(pin output line (at 7.62 0 180) (length 2.54)
				(name "Y" (effects (font (size 1.27 1.27))))
				(number "2" (effects (font (size 1.27 1.27))))))
		(symbol "BUF_2_1"
			(pin input line (at -7.62 0 0) (length 2.54)
				(name "B" (effects (font (size 1.27 1.27))))
				(number "3" (effects (font (size 1.27 1.27))))))
	)
	(symbol "BUF2" (extends "BUF")
		(property "Value" "BUF2" (at 0 -7.62 0) (effects (font (size 1.27 1.27))))
	)
)
"#;

    fn read(text: &str, name: &str) -> SchSymbol {
        let d = crate::read_symbol_library("l.kicad_sym", text).unwrap();
        d.symbols.into_iter().find(|s| s.lib_id == name).unwrap()
    }

    /// The lines of `new` that `old` does not have, and the other way around.
    fn changed(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
        let only = |a: &str, b: &str| {
            let b: Vec<&str> = b.lines().collect();
            let lines = a.lines().filter(|l| !b.contains(l));
            lines.map(|l| l.trim().to_owned()).collect()
        };
        (only(new, old), only(old, new))
    }

    #[test]
    fn unchanged_items_keep_their_text() {
        for name in ["BUF", "BUF2"] {
            let same = update_symbol(SYMBOLS, name, &read(SYMBOLS, name)).unwrap();
            assert_eq!(same, SYMBOLS);
        }
    }

    #[test]
    fn a_pin_changes_alone() {
        let mut s = read(SYMBOLS, "BUF");
        s.pins[1].name = "~{A}".into();
        s.pins[1].decoration = PinDecoration::Inverted;
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap();
        let (added, removed) = changed(SYMBOLS, &new);
        assert_eq!(
            added,
            [
                "(pin input inverted (at -7.62 0 0) (length 2.54)",
                "(name \"~{A}\" (effects (font (size 1.27 1.27))))"
            ]
        );
        // The first line is that of pin 3, too.
        assert_eq!(removed, ["(name \"A\" (effects (font (size 1.27 1.27))))"]);
        assert_eq!(read(&new, "BUF").pins, s.pins);
    }

    #[test]
    fn pins_are_added_moved_and_removed() {
        let mut s = read(SYMBOLS, "BUF");
        let mut pin = s.pins[1].clone();
        pin.number = "4".into();
        pin.position = Point::from_mm(-7.62, -2.54);
        s.pins.push(pin);
        s.pins.retain(|p| p.number != "2");
        // Pin 8 is in both units, and once in the file.
        for p in s.pins.iter_mut().chain(&mut s.other_units[0].pins) {
            if p.number == "8" {
                p.position = Point::from_mm(2.54, 7.62);
                p.electrical = PinElectrical::Passive;
            }
        }
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap();
        let back = read(&new, "BUF");
        let numbers = |s: &SchSymbol| -> Vec<String> {
            let mut n: Vec<_> = s.pins.iter().map(|p| p.number.clone()).collect();
            n.sort();
            n
        };
        assert_eq!(numbers(&back), ["1", "4", "8"]);
        assert_eq!(back.other_units[0].pins, s.other_units[0].pins);
        assert!(new.contains("(alternate \"A_ALT\" output line)"));

        s.pins.retain(|p| p.number != "8");
        assert!(matches!(
            update_symbol(SYMBOLS, "BUF", &s),
            Err(LibraryError::Unsupported(_))
        ));
    }

    #[test]
    fn fields_and_the_body_change() {
        let mut s = read(SYMBOLS, "BUF");
        s.properties.insert("MPN".into(), "NEW \"1\"".into());
        s.properties.insert("Maker".into(), "ACME".into());
        s.footprint = Some("Lib:SOT".into());
        for g in s.graphics.iter_mut().chain(&mut s.other_units[0].graphics) {
            if let Shape::Rect { min, .. } = &mut g.shape {
                min.y = -7_620_000;
            }
        }
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap();
        let back = read(&new, "BUF");
        assert_eq!(back.properties["MPN"], "NEW \"1\"");
        assert_eq!(back.properties["Maker"], "ACME");
        assert_eq!(back.footprint, s.footprint);
        assert_eq!(back.graphics, s.graphics);
        for kept in ["(future 1 \"two\")", "(italic yes)", "(type default)"] {
            assert!(new.contains(kept), "{kept}");
        }
    }

    #[test]
    fn derived_symbols_follow_a_rename() {
        let mut s = read(SYMBOLS, "BUF");
        s.lib_id = "GATE".into();
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap();
        assert!(new.contains("(symbol \"GATE_2_1\"") && new.contains("(extends \"GATE\")"));
        assert_eq!(read(&new, "BUF2").pins.len(), 3);
        s.lib_id = "BUF2".into();
        assert_eq!(
            update_symbol(SYMBOLS, "BUF", &s),
            Err(LibraryError::Exists("BUF2".into()))
        );

        let mut d = read(SYMBOLS, "BUF2");
        d.value = "X".into();
        let new = update_symbol(SYMBOLS, "BUF2", &d).unwrap();
        assert_eq!(changed(SYMBOLS, &new).0.len(), 1);
        d.pins[0].name = "Z".into();
        assert!(update_symbol(SYMBOLS, "BUF2", &d).is_err());
        assert!(remove_symbol(SYMBOLS, "BUF").is_err());
        let one = remove_symbol(SYMBOLS, "BUF2").unwrap();
        assert_eq!(changed(SYMBOLS, &one).0, Vec::<String>::new());
        assert_eq!(crate::library::symbol_names(&one).unwrap(), ["BUF"]);
    }

    const FOOTPRINT: &str = r#"(footprint "SOT" (version 20241229) (generator "x")
	(layer "F.Cu")
	(descr "old")
	(property "Reference" "REF**" (at 0 -2 0) (layer "F.SilkS") (uuid "a") (effects (font (size 1 1) (thickness 0.15))))
	(attr smd)
	(fp_line (start -1 -1) (end 1 -1) (stroke (width 0.12) (type solid)) (layer "F.SilkS") (uuid "b"))
	(pad "1" smd roundrect (at -1 0.95) (size 0.6 1) (layers "F.Cu" "F.Mask" "F.Paste") (roundrect_rratio 0.25) (thermal_bridge_angle 45) (uuid "c"))
	(pad "2" smd roundrect (at 1 0.95) (size 0.6 1) (layers "F.Cu" "F.Mask" "F.Paste") (roundrect_rratio 0.25) (uuid "d"))
	(embedded_fonts no)
	(model "${KICAD9_3DMODEL_DIR}/a.step" (offset (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0)))
)
"#;

    fn board(text: &str) -> Board {
        let d = crate::read_footprint("f.kicad_mod", text).unwrap();
        d.footprints.into_iter().next().unwrap()
    }

    #[test]
    fn pads_change_in_place() {
        let mut b = board(FOOTPRINT);
        assert_eq!(update_footprint(FOOTPRINT, &b).unwrap(), FOOTPRINT);
        b.pads[0].size.width = 700_000;
        b.pads[0].position.x = -1_100_000;
        let new = update_footprint(FOOTPRINT, &b).unwrap();
        let (added, _) = changed(FOOTPRINT, &new);
        // The ratio follows the size, as the radius stays.
        assert_eq!(added.len(), 1, "{added:?}");
        assert!(added[0].starts_with("(pad \"1\" smd roundrect (at -1.1 0.95) (size 0.7 1)"));
        assert!(added[0].ends_with("(thermal_bridge_angle 45) (uuid \"c\"))"));
        assert_eq!(board(&new).pads, b.pads);

        let extra = Pad {
            number: "3".into(),
            position: Point::from_mm(0.0, 0.95),
            shape: PadShape::Rect,
            ..b.pads[1].clone()
        };
        b.pads.push(extra);
        b.pads.remove(1);
        b.components[0]
            .properties
            .insert("description".into(), "new".into());
        b.components[0].footprint = "SOT-2".into();
        let new = update_footprint(FOOTPRINT, &b).unwrap();
        let back = board(&new);
        assert_eq!(back.pads, b.pads);
        assert_eq!(back.components[0].footprint, "SOT-2");
        assert_eq!(back.components[0].properties["description"], "new");
        for kept in ["(uuid \"a\")", "(uuid \"b\")", "(embedded_fonts no)"] {
            assert!(new.contains(kept), "{kept}");
        }
        assert!(!new.contains("(uuid \"d\")"));
    }

    #[test]
    fn a_description_is_not_written_twice() {
        let mut b = board(FOOTPRINT);
        let properties = &mut b.components[0].properties;
        assert_eq!(properties["description"], "old");
        properties.insert("description".into(), "new".into());
        let new = update_footprint(FOOTPRINT, &b).unwrap();
        assert_eq!(new.matches("(descr ").count(), 1);
        assert!(new.contains("(descr \"new\")"));
    }

    #[test]
    fn the_model_can_be_embedded() {
        use ecad_model::board::{ModelFormat, ModelSource};
        let mut b = board(FOOTPRINT);
        let model = &mut b.components[0].models[0];
        model.format = ModelFormat::Step;
        model.source = ModelSource::Embedded {
            name: "a.step".into(),
            data: b"ISO-10303-21;\nX\n".to_vec().into(),
        };
        let new = update_footprint(FOOTPRINT, &b).unwrap();
        assert!(!new.contains("KICAD9_3DMODEL_DIR"));
        let back = board(&new);
        assert_eq!(back.components[0].models, b.components[0].models);
        // The same model again changes nothing.
        assert_eq!(update_footprint(&new, &back).unwrap(), new);
    }

    /// Changes `from` to `to` in the old text of a footprint before reading it.
    fn footprint_with(from: &str, to: &str) -> String {
        assert!(FOOTPRINT.contains(from));
        FOOTPRINT.replace(from, to)
    }

    #[test]
    fn settings_the_reader_does_not_know_survive_a_change_beside_them() {
        let text = footprint_with("(attr smd)", "(attr smd exclude_from_pos_files)");
        let mut b = board(&text);
        b.components[0].do_not_populate = true;
        let new = update_footprint(&text, &b).unwrap();
        assert!(
            new.contains("(attr smd dnp exclude_from_pos_files)"),
            "{new}"
        );
        for p in &mut b.pads {
            p.copper = None;
        }
        b.components[0].do_not_populate = false;
        let new = update_footprint(&text, &b).unwrap();
        assert!(new.contains("(attr exclude_from_pos_files)"), "{new}");

        // Pads on a drawing layer, and with words of older versions.
        let text = footprint_with(
            "(pad \"2\" smd roundrect (at 1 0.95) (size 0.6 1) (layers \"F.Cu\" \"F.Mask\" \"F.Paste\")",
            "(pad \"2\" smd roundrect locked (at 1 0.95) (size 0.6 1) (layers F.Cu F.Paste F.SilkS F.Mask)",
        );
        let mut b = board(&text);
        b.pads[1].number = "3".into();
        b.pads[1].paste = [false; 2];
        let new = update_footprint(&text, &b).unwrap();
        assert!(new.contains("(pad \"3\" smd roundrect locked "), "{new}");
        assert!(new.contains("F.SilkS"), "{new}");
        assert_eq!(board(&new).pads, b.pads);

        let text = footprint_with(
            "(embedded_fonts no)",
            "(fp_text user \"T\" (at 0 3 unlocked) (layer \"F.Fab\") (effects (font (size 1 1))))",
        );
        let mut b = board(&text);
        let t = b.texts.iter_mut().find(|t| t.text.text == "T").unwrap();
        t.text.position.x = 1_000_000;
        let new = update_footprint(&text, &b).unwrap();
        assert!(new.contains("(at 1 3 0 unlocked)"), "{new}");
    }

    #[test]
    fn other_embedded_files_stay_when_a_model_goes() {
        use ecad_model::board::{ModelFormat, ModelSource};
        let mut b = board(FOOTPRINT);
        let model = &mut b.components[0].models[0];
        model.format = ModelFormat::Step;
        model.source = ModelSource::Embedded {
            name: "a.step".into(),
            data: b"ISO-10303-21;\nX\n".to_vec().into(),
        };
        let one = update_footprint(FOOTPRINT, &b).unwrap();
        let font = "(file (name \"f.ttf\") (type font) (data |AAAA|) (checksum \"0\"))";
        let start = one.find("(embedded_files").unwrap() + "(embedded_files".len();
        let two = format!("{} {font}{}", &one[..start], &one[start..]);
        for (text, kept) in [(&one, false), (&two, true)] {
            let mut b = board(text);
            b.components[0].models.clear();
            let new = update_footprint(text, &b).unwrap();
            assert!(!new.contains("a.step"));
            assert_eq!(new.contains(font), kept);
            assert_eq!(new.contains("embedded_files"), kept);
        }
    }

    #[test]
    fn a_new_corner_keeps_its_place_in_the_outline() {
        let square = "(fp_poly (pts (xy 0 0) (xy 4 0) (xy 4 4) (xy 0 4)) (stroke (width 0.1) (type solid)) (fill yes) (layer \"F.Fab\") (uuid \"p\"))";
        let text = footprint_with("(embedded_fonts no)", square);
        let mut b = board(&text);
        let five = "(xy 0 0) (xy 2 -1) (xy 4 0) (xy 4 4) (xy 0 4)";
        let with_five = text.replace("(xy 0 0) (xy 4 0) (xy 4 4) (xy 0 4)", five);
        b.graphics = board(&with_five).graphics;
        let new = update_footprint(&text, &b).unwrap();
        assert_eq!(board(&new).graphics, b.graphics);
        assert!(new.contains("(uuid \"p\")"));
    }

    #[test]
    fn a_field_changes_with_its_property() {
        let field = |v: &str| {
            format!(
                "(property \"MPN\" \"{v}\" (at 1 2 0) (layer \"F.Fab\") (hide yes) (uuid \"m\") (effects (font (size 1 1) (thickness 0.15))))"
            )
        };
        let described = field("text").replace("MPN", "Description");
        let text = footprint_with(
            "(embedded_fonts no)",
            &format!("{}\n\t{described}", field("OLD")),
        );
        let mut b = board(&text);
        let properties = &mut b.components[0].properties;
        properties.insert("MPN".into(), "NEW".into());
        properties.insert("description".into(), "other".into());
        let new = update_footprint(&text, &b).unwrap();
        assert!(new.contains(&field("NEW")), "{new}");
        assert!(new.contains(&described.replace("text", "other")), "{new}");
        assert!(!new.contains("fp_text"), "{new}");
        b.components[0].properties.remove("MPN");
        let new = update_footprint(&text, &b).unwrap();
        assert!(!new.contains("MPN") && !new.contains("fp_text"), "{new}");
    }

    #[test]
    fn the_reference_of_an_old_footprint_is_a_text() {
        let text = r#"# (made) by hand
(footprint "R" (version 20211014) (generator pcbnew)
  (layer "F.Cu")
  (fp_text reference "REF**" (at 0 -2) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))) (tstamp a))
  (fp_text value "R" (at 0 2) (layer "F.Fab") hide (effects (font (size 1 1) (thickness 0.15))) (tstamp b))
  (fp_text user "x" (at 0 0) (layer "F.Fab") (effects (font (size 1 1) (thickness 0.15))) (tstamp c))
)
"#;
        let mut b = board(text);
        b.components[0].value = "R2".into();
        for t in &mut b.texts {
            t.text.position.x = 1_000_000;
            if t.role == TextRole::Value {
                t.text.text = "R2".into();
            }
        }
        let new = update_footprint(text, &b).unwrap();
        assert!(!new.contains("property"), "{new}");
        assert!(new.contains("(fp_text value \"R2\" (at 1 2 0) (layer \"F.Fab\") hide "));
        assert_eq!(board(&new).texts, b.texts);
        assert!(new.starts_with("# (made) by hand\n(footprint \"R\""));
    }

    #[test]
    fn a_change_of_one_unit_leaves_the_others() {
        // Both units have a body and a pin of the same number at the same place.
        let unit = |n: u32| {
            format!("(symbol \"D_{n}_1\" (rectangle (start -1 1) (end 1 -1) (stroke (width 0) (type default)) (fill (type none)))
                (pin passive line (at -5 0 0) (length 2) (name \"A\" (effects (font (size 1 1)))) (number \"1\" (effects (font (size 1 1))))))")
        };
        let text = format!(
            "(kicad_symbol_lib (version 20241209) (generator x)\n(symbol \"D\"\n{}\n{}))",
            unit(1),
            unit(2)
        );
        let mut s = read(&text, "D");
        s.pins[0].name = "K".into();
        let Shape::Rect { max, .. } = &mut s.graphics[0].shape else {
            panic!("a rectangle");
        };
        max.y = 3_000_000;
        let new = update_symbol(&text, "D", &s).unwrap();
        assert!(new.contains(&unit(2)), "{new}");
        assert_eq!(read(&new, "D").graphics, s.graphics);
        assert_eq!(read(&new, "D").pins, s.pins);
    }

    #[test]
    fn a_hidden_pin_of_an_old_library_keeps_its_functions() {
        let pin = "(pin power_in line (at 0 0 0) (length 2.54) hide (name \"V\" (effects (font (size 1.27 1.27)))) (number \"1\" (effects (font (size 1.27 1.27)))) (alternate \"X\" input line))";
        let text = format!(
            "(kicad_symbol_lib (version 20211014) (generator x)\n(symbol \"P\"
            (property \"Reference\" \"U\" (id 0) (at 0 0 0) (effects (font (size 1.27 1.27))))
            (property \"Value\" \"P\" (id 1) (at 0 0 0) (effects (font (size 1.27 1.27))))
            (property \"Z\" \"z\" (id 9) (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
            (symbol \"P_1_1\" {pin})))"
        );
        let mut s = read(&text, "P");
        s.pins[0].electrical = PinElectrical::Passive;
        s.properties.insert("A".into(), "a".into());
        let new = update_symbol(&text, "P", &s).unwrap();
        assert!(new.contains(&pin.replace("power_in", "passive")), "{new}");
        assert!(
            new.contains("\"Z\" \"z\" (id 9)") && new.contains("(id 10)"),
            "{new}"
        );
        s.pins[0].hidden = false;
        let new = update_symbol(&text, "P", &s).unwrap();
        let field = "(property \"ki_description\" \"old\" (id 5) (at 0 0 0) (effects (font (size 1 1)) hide))";
        let described = text.replace("(symbol \"P_1_1\"", &format!("{field} (symbol \"P_1_1\""));
        let mut d = read(&described, "P");
        d.properties.insert("description".into(), "new".into());
        assert_eq!(
            update_symbol(&described, "P", &d).unwrap(),
            described.replace("\"old\"", "\"new\"")
        );
        assert!(!new.contains("(length 2.54) hide"), "{new}");
        assert!(new.contains("(alternate \"X\" input line)"));
    }

    #[test]
    fn a_change_the_file_cannot_take_is_an_error() {
        // `pin_names` hides them all, whatever a pin says.
        let text = SYMBOLS.replace(
            "(pin_names (offset 1.016))",
            "(pin_names (offset 1.016) (hide yes))",
        );
        let mut s = read(&text, "BUF");
        s.pins[1].show_name = true;
        assert!(matches!(
            update_symbol(&text, "BUF", &s),
            Err(LibraryError::Unsupported(_))
        ));
        // Pin 8 belongs to both units.
        let mut one = read(SYMBOLS, "BUF");
        let shared = one.pins.iter_mut().find(|p| p.number == "8").unwrap();
        shared.name = "V+".into();
        assert!(matches!(
            update_symbol(SYMBOLS, "BUF", &one),
            Err(LibraryError::Unsupported(_))
        ));
        s.lib_id = "Lib:".into();
        assert_eq!(update_symbol(&text, "BUF", &s), Err(LibraryError::NoName));
        // A derived symbol cannot drop a field of its parent.
        let mut s = read(SYMBOLS, "BUF2");
        s.properties.remove("MPN");
        s.fields.retain(|f| f.name != "MPN");
        assert!(update_symbol(SYMBOLS, "BUF2", &s).is_err());
    }

    #[test]
    fn comments_above_a_removed_item_do_not_take_what_follows() {
        let text = SYMBOLS
            .replace("\t(symbol \"BUF2\"", "# note\n\t(symbol \"BUF2\"")
            .replace("7))))\n\t)\n)\n", "7)))) ))");
        let new = remove_symbol(&text, "BUF2").unwrap();
        assert_eq!(crate::library::symbol_names(&new).unwrap(), ["BUF"]);
        // Of two symbols of one name the last counts, as for the reader.
        let twice = SYMBOLS.replace(
            "(symbol \"BUF2\"",
            "(symbol \"BUF2\" (extends \"BUF\"))\n\t(symbol \"BUF2\"",
        );
        let mut s = read(&twice, "BUF2");
        s.value = "X".into();
        let new = update_symbol(&twice, "BUF2", &s).unwrap();
        assert_eq!(read(&new, "BUF2").value, "X");
        assert_eq!(
            remove_symbol(&twice, "BUF2")
                .unwrap()
                .matches("BUF2")
                .count(),
            1
        );
    }
}
