//! Changes an item of a library in place.
//!
//! The item is written twice, as it was read and as it should be. What differs between the two
//! is changed in the original text; the rest of the text stays as it is, whether this crate
//! understands it or not.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use ecad_model::board::{Board, Component, Pad, TextRole};
use ecad_model::geometry::{Coord, Point, Shape};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol};

use super::symbol::NEWEST;
use super::{FootprintOptions, Form, Losses, Unmodelled, quote};
use crate::library::{Changed, LibraryError, read_root, read_symbol, read_symbol_of, wrong_file};
#[cfg(feature = "edit")]
use crate::sch::custom_properties;
use crate::sch::{CUSTOM_PROPERTY, symbol_id};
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
pub(crate) struct Edits(Vec<(Range<usize>, String)>);

impl Edits {
    /// Fails when something in the range already gets another text.
    pub(crate) fn put(&mut self, range: &Range<usize>, new: String) -> Result<(), LibraryError> {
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

    pub(crate) fn apply(mut self, text: &str) -> String {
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
pub(crate) fn with_line(text: &str, range: &Range<usize>) -> Range<usize> {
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

/// How the lines of `text` end.
pub(crate) fn line_end(text: &str) -> &'static str {
    let first = text.split_once('\n').map_or("", |(first, _)| first);
    if first.ends_with('\r') { "\r\n" } else { "\n" }
}

/// Text of this crate with the line ends of a file. Strings in it hold no line ends.
pub(crate) fn with_line_ends(written: String, line_end: &str) -> String {
    if line_end == "\n" {
        written
    } else {
        written.replace("\r\n", "\n").replace('\n', line_end)
    }
}

/// `new` on a line of its own after `at`, indented like the line of `at`.
pub(crate) fn line_after(text: &str, at: usize, new: &str) -> String {
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent: String = text[line..]
        .chars()
        .take_while(|c| matches!(c, ' ' | '\t'))
        .collect();
    format!("{}{indent}{}", line_end(text), new.trim())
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
            "smd"
                | "through_hole"
                | "virtual"
                | "board_only"
                | "exclude_from_pos_files"
                | "exclude_from_bom"
                | "dnp"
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

/// A new field of an old library with a number that no other field has; `next` is the first free
/// one once it is known.
fn with_free_id(
    property: &str,
    others: &[&Item<'_>],
    next: &mut Option<u32>,
) -> Result<String, ParseError> {
    let lists = root_lists(property)?.lists;
    let Some((r, _)) = lists.iter().find(|(_, n)| n.is("id")) else {
        return Ok(property.to_owned());
    };
    let ids = others
        .iter()
        .filter_map(|(_, n)| n.value("id")?.parse::<u32>().ok());
    let id = next.unwrap_or_else(|| ids.max().map_or(0, |id| id.saturating_add(1)));
    *next = Some(id.saturating_add(1));
    Ok(format!(
        "{}(id {id}){}",
        &property[..r.start],
        &property[r.end..]
    ))
}

/// Changes the files stored in the tables `tables` of `original` from those of the list `before` to
/// those of `after`. A table can also hold files the reader leaves out, such as fonts, and a file
/// can have several tables: a new file goes into the last one.
fn patch_embedded(
    original: &str,
    tables: &[&Item<'_>],
    before: Option<&str>,
    after: Option<&str>,
    edits: &mut Edits,
) -> Result<(), LibraryError> {
    /// The files of a written table: their names and texts.
    fn files(table: Option<&str>) -> Result<Vec<(String, &str)>, ParseError> {
        let Some(table) = table else {
            return Ok(Vec::new());
        };
        let lists = root_lists(table)?.lists;
        let named = lists.into_iter().filter(|(_, n)| n.is("file"));
        Ok(named
            .map(|(r, n)| (name_of(&n).unwrap_or("").to_owned(), &table[r]))
            .collect())
    }
    let (before, after) = (files(before)?, files(after)?);
    let holds = |table: &Node<'_>, name: &str| table.lists().any(|f| name_of(f) == Some(name));
    let table_of = |files: &[(String, &str)], wanted: &dyn Fn(&str) -> bool| {
        let kept = files.iter().filter(|(name, _)| wanted(name));
        kept.fold("(embedded_files".to_owned(), |text, (_, file)| {
            text + "\n" + file
        }) + ")"
    };
    for (i, (r, table)) in tables.iter().enumerate() {
        let is_new = |name: &str| !tables.iter().any(|(_, t)| holds(t, name));
        let here = |name: &str| holds(table, name) || i + 1 == tables.len() && is_new(name);
        let (old, new) = (table_of(&before, &here), table_of(&after, &here));
        if old == new {
            continue;
        }
        let left = patch(&original[r.clone()], &old, &new)?;
        if crate::sexpr::parse(&left)?.items().len() > 1 {
            edits.put(r, left)?;
        } else {
            edits.put(&with_line(original, r), String::new())?;
        }
    }
    Ok(())
}

/// Tells whether an arc of a file is a full circle, which this crate writes as one.
fn full_turn(arc: &Node<'_>) -> bool {
    if let Some(angle) = arc.number("angle") {
        return angle.abs() >= 360.0;
    }
    let at = |key| point(arc, key);
    at("start").is_some() && at("start") == at("end") && at("mid") != at("start")
}

/// The id of an arc of a file as part of `circle`, which takes its place.
fn in_place_of(arc: &str, circle: &str) -> Result<String, ParseError> {
    let lists = root_lists(arc)?.lists;
    let ids = lists.iter().filter(|(_, n)| n.is("uuid") || n.is("tstamp"));
    let circle = circle.trim();
    let mut out = circle.strip_suffix(')').unwrap_or(circle).to_owned();
    for (r, _) in ids {
        out = out + " " + &arc[r.clone()];
    }
    Ok(out + ")")
}

/// Gives the item `original` the custom properties `new` in place of all it has.
#[cfg(feature = "edit")]
pub(crate) fn with_custom_properties(
    original: &str,
    new: &BTreeMap<String, String>,
) -> Result<String, LibraryError> {
    let list = |properties: &BTreeMap<String, String>| {
        let texts = properties.iter().map(|(k, v)| super::custom_property(k, v));
        format!("(x {})", texts.collect::<Vec<_>>().join(" "))
    };
    let old = custom_properties(&crate::sexpr::parse(original)?);
    if old == *new {
        return Ok(original.to_owned());
    }
    patch(original, &list(&old), &list(new))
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
    let mut free_id = None;
    for h in heads {
        fn of<'l, 'a>(l: &'l RootLists<'a>, h: &str) -> Vec<&'l Item<'a>> {
            let head = |n: &Node<'a>| match n.head() {
                Some("fp_arc") if full_turn(n) => "fp_circle",
                head => head.unwrap_or(""),
            }
            == h;
            let lists = l.lists.iter();
            lists.filter(|(_, n)| head(n) && !old_field(n)).collect()
        }
        let (os, bs, as_) = (of(&ol, h), of(&bl, h), of(&al, h));
        if h == "embedded_files" && !os.is_empty() {
            let one = |lists: &[&Item<'_>]| lists.first().map(|(r, _)| r.clone());
            let old = one(&bs).map(|r| &before[r]);
            let new = one(&as_).map(|r| &after[r]);
            patch_embedded(original, &os, old, new, &mut edits)?;
            continue;
        }
        // Named items are found by name; the rest have to be the same number of them.
        let named = matches!(h, "property" | "file" | CUSTOM_PROPERTY);
        let place = |n: &Node<'_>| {
            let at = n.child("at")?;
            Some((at.arg_f64(0)?, at.arg_f64(1)?))
        };
        // A pad with another number at the same place is that pad renumbered.
        let numbered = h == "pad";
        let changes = align(
            &bs,
            &as_,
            |x, y| x.1 == y.1,
            &[
                &|x, y| name_of(&x.1) == name_of(&y.1) && (!numbered || place(&x.1) == place(&y.1)),
                &|x, y| name_of(&x.1) == name_of(&y.1),
                &|x, y| !named && (!numbered || place(&x.1) == place(&y.1)),
            ],
        );
        for (i, j) in changes {
            let new = j.map(|j| &after[as_[j].0.clone()]);
            let old = i.map(|i| &before[bs[i].0.clone()]);
            if h == CUSTOM_PROPERTY
                && j.is_none()
                && let Some(i) = i
            {
                // Removing just the last occurrence would bring an earlier value back.
                let key = name_of(&bs[i].1);
                for (r, _) in os.iter().filter(|(_, n)| name_of(n) == key) {
                    edits.put(&with_line(original, r), String::new())?;
                }
                continue;
            }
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
                (Some((r, n)), Some(new)) => {
                    let new = match old {
                        Some(_) if n.is("fp_arc") && h == "fp_circle" => {
                            in_place_of(&original[r.clone()], new)?
                        }
                        Some(old) => patch(&original[r.clone()], old, new)?,
                        None => new.to_owned(),
                    };
                    edits.put(r, new)?;
                }
                (Some((r, _)), None) => {
                    let old = old.unwrap_or_default();
                    // Only the read part of the attributes is known to be gone.
                    if h == "attr" {
                        let left = patch(&original[r.clone()], old, "(attr)")?;
                        if crate::sexpr::parse(&left)?.items().len() > 1 {
                            edits.put(r, left)?;
                            continue;
                        }
                    }
                    edits.put(&with_line(original, r), String::new())?;
                }
                (None, Some(new)) => {
                    let new = match h {
                        "property" => with_free_id(new, &os, &mut free_id)?,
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
    item: &str,
) -> Result<(), LibraryError> {
    let result = crate::sexpr::parse(result)?;
    let is = |t: &str| crate::sexpr::parse(t).is_ok_and(|t| alike(&result, &t));
    if is(wanted) || again().is_some_and(|t| is(&t)) {
        return Ok(());
    }
    Err(LibraryError::Unsupported(format!(
        "the change does not fit the way the file holds this {item}"
    )))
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

/// Brings together what a symbol says of a field in several places: the value, designator or
/// footprint itself, the property, the reader's own key for it and the text of the field. The one
/// that was changed, in this order, gives the others its text. A removed property takes its field
/// along; one that every symbol has becomes empty.
fn reconcile(before: &SchSymbol, after: &mut SchSymbol) {
    let text_of = |s: &SchSymbol, name: &str| {
        let field = s.fields.iter().find(|f| f.name == name);
        field.map(|f| f.text.text.clone())
    };
    let set_text = |s: &mut SchSymbol, name: &str, text: &str| {
        if let Some(f) = s.fields.iter_mut().find(|f| f.name == name) {
            text.clone_into(&mut f.text.text);
        }
    };
    let main = |s: &SchSymbol| {
        [
            ("Reference", s.designator.clone()),
            ("Value", s.value.clone()),
            ("Footprint", s.footprint.clone().unwrap_or_default()),
        ]
    };
    for ((name, old), (_, own)) in main(before).into_iter().zip(main(after)) {
        let property = after.properties.get(name);
        let property = property.filter(|p| before.properties.get(name) != Some(p));
        let text = text_of(after, name).filter(|t| text_of(before, name).as_ref() != Some(t));
        let new = if own == old {
            property.cloned().or(text).unwrap_or(own)
        } else {
            own
        };
        match name {
            "Reference" => after.designator.clone_from(&new),
            "Value" => after.value.clone_from(&new),
            _ if new.is_empty() => after.footprint = None,
            _ => after.footprint = Some(new.clone()),
        }
        if let Some(p) = after.properties.get_mut(name) {
            p.clone_from(&new);
        }
        set_text(after, name, &new);
    }

    // The keys the reader adds beside the name of the field.
    for (key, name) in [
        ("description", "Description"),
        ("description", "ki_description"),
        ("datasheet", "Datasheet"),
    ] {
        let (old, old_key) = (before.properties.get(name), before.properties.get(key));
        let tied = match (old, old_key) {
            (Some(old), Some(key)) => old == key,
            (Some(old), None) => old.is_empty() || old == "~",
            (None, _) => false,
        };
        if !tied {
            // A new field can come with its text alone.
            if old.is_none()
                && !after.properties.contains_key(name)
                && let Some(text) = text_of(after, name)
            {
                after.properties.insert(name.to_owned(), text);
            }
            continue;
        }
        let (new, new_key) = (after.properties.get(name), after.properties.get(key));
        let text = text_of(after, name).filter(|t| text_of(before, name).as_ref() != Some(t));
        let new = if new != old {
            new.cloned().unwrap_or_default()
        } else if new_key != old_key {
            new_key.cloned().unwrap_or_default()
        } else if let Some(text) = text {
            text
        } else {
            continue;
        };
        if new.is_empty() {
            after.properties.remove(key);
        } else {
            after.properties.insert(key.to_owned(), new.clone());
        }
        set_text(after, name, &new);
        after.properties.insert(name.to_owned(), new);
    }

    let special = |name: &str| {
        matches!(
            name,
            "" | "Reference"
                | "Value"
                | "Footprint"
                | "Description"
                | "ki_description"
                | "Datasheet"
                | "description"
                | "datasheet"
        )
    };
    for (name, old) in before.properties.iter().filter(|(name, _)| !special(name)) {
        let text = text_of(after, name).filter(|t| text_of(before, name).as_ref() != Some(t));
        match (after.properties.get(name), text) {
            (Some(new), Some(text)) if new == old => {
                after.properties.insert(name.clone(), text);
            }
            (Some(new), _) => {
                let new = new.clone();
                set_text(after, name, &new);
            }
            // A field with a text of its own is a new one of this name.
            (None, Some(_)) => {}
            (None, None) => after.fields.retain(|f| f.name != *name),
        }
    }
}

/// Fails when the writer leaves something out of an item after the change that it does not before it: the
/// file could not hold the change.
fn newly_lost(before: &Losses, after: &Losses) -> Result<(), LibraryError> {
    match after.new_since(before) {
        Some(what) => Err(LibraryError::Unsupported(format!(
            "the file cannot hold {what}"
        ))),
        None => Ok(()),
    }
}

/// Update the texts of the fields whose property alone was changed or removed.
fn follow_fields(before: &Board, after: &mut Board, placed: &[String]) {
    let (Some(old), Some(new)) = (before.components.first(), after.components.first_mut()) else {
        return;
    };
    follow(&old.properties, &mut new.properties);
    let texts = super::field_texts(before, old, placed);
    for (key, value) in super::extra_fields(old) {
        let Some(text) = texts.get(key).map(|&i| &before.texts[i]) else {
            continue;
        };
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
}

/// The footprint in `text` with only the designator and value of `after`.
fn with_names(
    text: &str,
    before: &Board,
    after: &Board,
    write: &dyn Fn(&Board) -> Result<String, LibraryError>,
) -> Result<String, LibraryError> {
    let bare = |names: &Board| {
        let mut bare = Board::default();
        let (Some(old), Some(new)) = (before.components.first(), names.components.first()) else {
            return bare;
        };
        bare.components.push(Component {
            designator: new.designator.clone(),
            value: new.value.clone(),
            footprint: old.footprint.clone(),
            ..Component::default()
        });
        let texts = before.texts.iter().filter(|t| t.role != TextRole::Plain);
        bare.texts.extend(texts.cloned());
        bare
    };
    patch(text, &write(&bare(before))?, &write(&bare(after))?)
}

/// `after` with the texts that the caller left alone as they are in `renamed`, which is `before`
/// with another designator or value: a text can hold them as variables.
fn follow_names(before: &Board, renamed: &Board, after: &mut Board) {
    if before.texts.len() != renamed.texts.len() {
        return;
    }
    let same_count = before.texts.len() == after.texts.len();
    let mut done = vec![false; after.texts.len()];
    let mut left = Vec::new();
    for (i, (old, new)) in before.texts.iter().zip(&renamed.texts).enumerate() {
        let mut texts = after.texts.iter().zip(&done);
        match texts.position(|(t, done)| !done && t == old) {
            Some(k) => {
                done[k] = true;
                if old.role == TextRole::Plain {
                    after.texts[k].clone_from(new);
                }
            }
            None => left.push((i, old, new)),
        }
    }
    // One that moved or looks different still says the same.
    for (i, old, new) in left {
        if same_count
            && !done[i]
            && old.role == TextRole::Plain
            && after.texts[i].role == TextRole::Plain
            && after.texts[i].text.text == old.text.text
        {
            after.texts[i].text.text.clone_from(&new.text.text);
        }
    }
}

/// The fields of a footprint that the reader makes texts of, in the order of the file.
fn placed_fields(text: &str) -> Result<Vec<String>, LibraryError> {
    let root = crate::sexpr::parse(text)?;
    let footprint = if root.is("kicad_footprint_lib") {
        root.child("footprint")
    } else {
        Some(&root)
    };
    let fields = footprint.into_iter().flat_map(|n| n.children("property"));
    let placed = fields.filter(|p| p.child("at").is_some() && p.child("layer").is_some());
    Ok(placed
        .filter_map(|p| p.arg_str(0).map(str::to_owned))
        .collect())
}

/// See [`crate::library::update_footprint`].
pub(crate) fn footprint(text: &str, after: &Board) -> Result<(String, Board), LibraryError> {
    let design = crate::read_footprint("", text).map_err(|e| match e {
        crate::Error::Syntax(e) => LibraryError::Syntax(e),
        _ => wrong_file(text, "footprint"),
    })?;
    let options = FootprintOptions::default();
    let version = design.source.version.as_ref();
    let version = version.and_then(|v| v.parse::<u32>().ok());
    let form = Form {
        version: version.unwrap_or(NEWEST),
        in_place: true,
    };
    let line_end = line_end(text);
    let placed = placed_fields(text)?;
    let written_as = |b: &Board, order: &[String]| {
        let written = super::footprint_as(b, &options, form, order);
        let (text, lost) = written.map_err(|e| LibraryError::Unsupported(e.to_string()))?;
        Ok::<_, LibraryError>((with_line_ends(text, line_end), lost))
    };
    let written = |b: &Board| written_as(b, &placed);
    let write = |b: &Board| written(b).map(|(text, _)| text);
    let read = |t: &str| crate::read_footprint("", t).ok()?.footprints.pop();
    let before = design.footprints.into_iter().next();
    let mut before = before.ok_or_else(|| Unmatched("footprint".to_owned()))?;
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
    let (head, tail) = (&text[..range.start], &text[range.end..]);
    let mut entry = std::borrow::Cow::Borrowed(&text[range]);
    let mut after = after.clone();
    if let (Some(old), Some(new)) = (before.components.first(), after.components.first())
        && (old.designator != new.designator || old.value != new.value)
    {
        let renamed = with_names(&entry, &before, &after, &write)?;
        let new = read(&format!("{head}{renamed}{tail}"));
        let new = new.ok_or_else(|| Unmatched("footprint".to_owned()))?;
        follow_names(&before, &new, &mut after);
        (before, entry) = (new, renamed.into());
    }
    // The outlines that were read are those of the drawings, which can have changed. New ones are drawn.
    let (outlines, cutouts) = (
        std::mem::take(&mut before.outlines),
        std::mem::take(&mut before.cutouts),
    );
    after.outlines.retain(|c| !outlines.contains(c));
    after.cutouts.retain(|c| !cutouts.contains(c));
    let (b, lost_before) = written(&before)?;
    follow_fields(&before, &mut after, &placed);
    let (a, lost_after) = written(&after)?;
    newly_lost(&lost_before, &lost_after)?;
    let new = patch(&entry, &b, &a)?;
    let new = format!("{head}{new}{tail}");
    let result = read(&new).ok_or_else(|| Unmatched("footprint".to_owned()))?;
    if a != b {
        // The writer has the fields by name, and not in the order of the file.
        let again = || {
            let (text, _) = written_as(&read(&a)?, &placed_fields(&a).ok()?).ok()?;
            Some(text)
        };
        check(&write(&result)?, &a, again, "footprint")?;
        same_pads_stay(&before.pads, after.pads, &result.pads)?;
    } else if !same_pads(&before, &after) {
        return Err(LibraryError::Unsupported(
            "the file cannot hold what changed in a pad".to_owned(),
        ));
    }
    Ok((new, result))
}

/// Fails unless the pads that `after` has from `before` are in `result` as they were. Two pads at
/// one place can be written alike and differ in what this crate does not write.
fn same_pads_stay(before: &[Pad], after: Vec<Pad>, result: &[Pad]) -> Result<(), LibraryError> {
    fn by_position(pads: &[Pad]) -> HashMap<Point, Vec<&Pad>> {
        let mut groups = HashMap::<_, Vec<_>>::new();
        for pad in pads {
            groups.entry(pad.position).or_default().push(pad);
        }
        groups
    }
    fn take(groups: &mut HashMap<Point, Vec<&Pad>>, pad: &mut Pad) -> Option<()> {
        let here = groups.get_mut(&pad.position)?;
        let i = here.iter().position(|p| {
            // Either copy may go if only their ids differ. Adjust the temporary
            // pad's id for comparison instead of copying all three sets of geometry.
            if pad.id != p.id {
                pad.id.clone_from(&p.id);
            }
            **p == *pad
        })?;
        here.swap_remove(i);
        Some(())
    }
    if after == result {
        return Ok(());
    }
    let (mut old, mut new) = (by_position(before), by_position(result));
    for mut pad in after {
        if take(&mut old, &mut pad).is_some() && take(&mut new, &mut pad).is_none() {
            return Err(LibraryError::Unsupported(format!(
                "pad {} cannot be told from another one at its place",
                pad.number
            )));
        }
    }
    Ok(())
}

/// Tells whether two boards have pads that differ in nothing but rounding or a net.
fn same_pads(before: &Board, after: &Board) -> bool {
    before.pads.len() == after.pads.len()
        && before.pads.iter().zip(&after.pads).all(|(b, a)| {
            b.layer_overrides == a.layer_overrides && b.die == a.die && b.copper == a.copper
        })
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

/// Two pins that exchange their numbers stay the pins they are.
fn pin_changes(before: &[Pin], after: &[Pin]) -> Vec<(Option<usize>, Option<usize>)> {
    align(
        before,
        after,
        |a, b| a == b,
        &[
            &|a, b| a.number == b.number && a.name == b.name,
            &|a, b| a.position == b.position && a.name == b.name,
            &|a, b| a.number == b.number,
            &|a, b| a.position == b.position,
        ],
    )
}

/// A caller editing a pin's drawing need not supply the pin's library properties.
fn keep_pin_properties(before: &SchSymbol, after: &mut SchSymbol) {
    let updated =
        std::iter::once(&mut after.pins).chain(after.other_units.iter_mut().map(|u| &mut u.pins));
    for ((_, old, _), new) in units(before).into_iter().zip(updated) {
        if !old.iter().any(|p| p.custom.is_some()) || old == new.as_slice() {
            continue;
        }
        for (i, j) in pin_changes(old, new) {
            let Some(source) = i.and_then(|i| old[i].custom.as_deref()) else {
                continue;
            };
            let Some(j) = j else { continue };
            let target = new[j].custom.get_or_insert_default();
            if target.library.is_empty() {
                target.library.clone_from(&source.library);
            }
        }
    }
}

/// Changes the drawings of a unit from `old` to `new`. `shown` holds the items of `entry` that they
/// were read from, with the unit of each, 0 for all units, and `body` is the place of the unit's own
/// items. Gives the new drawings of a unit without such a place.
fn change_drawings(
    (entry, version): (&str, u32),
    shown: &[&(Range<usize>, Node<'_>, u32)],
    body: Option<&Range<usize>>,
    (old, new): (&[SchGraphic], &[SchGraphic]),
    kept_elsewhere: impl Fn(&SchGraphic) -> bool,
    edits: &mut Edits,
) -> Result<String, LibraryError> {
    let unsupported = |why: &str| Err(LibraryError::Unsupported(why.to_owned()));
    if shown.len() != old.len() {
        return unsupported("the drawings of the symbol could not be matched with the file");
    }
    let line_end = line_end(entry);
    let write = |g: &SchGraphic| with_line_ends(super::symbol::graphic(g, version), line_end);
    let kind = |b: &SchGraphic, a: &SchGraphic| {
        std::mem::discriminant(&b.shape) == std::mem::discriminant(&a.shape)
    };
    let mut added = Vec::new();
    for (i, j) in align(old, new, |a, b| a == b, &[&kind]) {
        let Some((b, (r, node, unit))) = i.and_then(|i| Some((old.get(i)?, *shown.get(i)?))) else {
            added.extend(j);
            continue;
        };
        let a = j.and_then(|j| new.get(j));
        if *unit == 0 && kept_elsewhere(b) {
            return unsupported("a drawing that several units share has to change in all of them");
        }
        match a {
            None => edits.put(&with_line(entry, r), String::new())?,
            Some(a) => {
                let text = &entry[r.clone()];
                let new = match corners_changed(node, b, a) {
                    Some((b, a)) => patch(text, &write(&b), &write(&a))?,
                    None => write(a).trim().to_owned(),
                };
                edits.put(r, new)?;
            }
        }
    }
    // What is drawn later covers what is there, so the new ones go after the last one.
    let text: String = added
        .iter()
        .filter_map(|j| new.get(*j))
        .map(&write)
        .collect();
    let Some(body) = body.filter(|_| !text.is_empty()) else {
        return Ok(text);
    };
    let own = shown.iter().filter(|(r, ..)| body.contains(&r.start));
    let (at, text) = if let Some((r, ..)) = own.max_by_key(|(r, ..)| r.start) {
        (r.end, line_after(entry, r.start, &text))
    } else {
        // Before the pins, as KiCad writes them.
        let lists = root_lists(&entry[body.clone()])?;
        match lists.lists.first().map(|(r, _)| body.start + r.start) {
            Some(at) => {
                let blank = line_after(entry, at, "");
                (at, format!("{}{blank}", text.trim()))
            }
            None => (body.end - 1, format!("{line_end}{text}\t\t")),
        }
    };
    edits.0.push((at..at, text));
    Ok(String::new())
}

/// A rectangle before and after a change of its size or look, both with the corners in the order of
/// the file, which can start at any of them. `None` for other changes.
fn corners_changed(
    node: &Node<'_>,
    before: &SchGraphic,
    after: &SchGraphic,
) -> Option<(SchGraphic, SchGraphic)> {
    let (
        Shape::Rect {
            min,
            corner_radius: was,
            ..
        },
        Shape::Rect {
            min: low,
            max: high,
            corner_radius: is,
        },
    ) = (&before.shape, &after.shape)
    else {
        return None;
    };
    if was != is {
        return None;
    }
    let (p, q) = point(node, "start").zip(point(node, "end"))?;
    let with = |g: &SchGraphic, min: Point, max: Point| SchGraphic {
        shape: Shape::Rect {
            min,
            max,
            corner_radius: *is,
        },
        ..g.clone()
    };
    let moved = |p: Point| {
        Point::new(
            if p.x == min.x { low.x } else { high.x },
            if p.y == min.y { low.y } else { high.y },
        )
    };
    Some((with(before, p, q), with(after, moved(p), moved(q))))
}

/// Derived symbols share their parent's pins, but each can carry its own node assignments.
fn check_simulation_pins(
    root: &RootLists<'_>,
    version: u32,
    name: &str,
    before: &SchSymbol,
    after: &SchSymbol,
) -> Result<(), LibraryError> {
    let is_pins = |key: &str| key.eq_ignore_ascii_case("Sim.Pins");
    if before.properties.iter().any(|(key, value)| {
        is_pins(key)
            && !value.trim().is_empty()
            && after.properties.get(key) == Some(value)
            && (after.simulation.is_none() || !key.starts_with("Sim."))
    }) {
        return Err(LibraryError::Unsupported(format!(
            "replace or clear Sim.Pins on {name} when removing or renumbering pins"
        )));
    }

    // The reader uses the last definition of a name. Index the links once, even for
    // a long chain of symbols that appear in reverse order in the library.
    let mut defined = HashSet::new();
    let mut children = HashMap::<_, Vec<_>>::new();
    for (_, node) in root.lists.iter().rev().filter(|(_, n)| n.is("symbol")) {
        if let Some(child) = node.arg_str(0)
            && defined.insert(child)
            && let Some(parent) = node.value("extends")
        {
            children.entry(parent).or_default().push((child, node));
        }
    }
    let mut pending = vec![name];
    while let Some(parent) = pending.pop() {
        // Taking each list once also ends a cycle in a damaged library.
        for (child, node) in children.remove(parent).unwrap_or_default() {
            if node
                .children("property")
                .filter_map(crate::sch::property_parts)
                .any(|(_, key, value)| {
                    is_pins(key) && !crate::sch::property_value(value, version).trim().is_empty()
                })
            {
                return Err(LibraryError::Unsupported(format!(
                    "{child} inherits the pins of {name} and has its own Sim.Pins mapping"
                )));
            }
            pending.push(child);
        }
    }
    Ok(())
}

/// See [`crate::library::update_symbol`].
pub(crate) fn symbol(
    text: &str,
    name: &str,
    after: &SchSymbol,
) -> Result<Changed<SchSymbol>, LibraryError> {
    let unsupported = |why: String| Err(LibraryError::Unsupported(why));
    let missing = || LibraryError::Missing(name.to_owned());
    let name = &*symbol_id(name);
    let root = read_root(text, "kicad_symbol_lib")?;
    let before = &read_symbol_of(text, &root, name)?;
    let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
    let (range, node) = symbols()
        .rfind(|(_, n)| n.arg_str(0) == Some(name))
        .ok_or_else(missing)?;
    let version = crate::library::version(&root);
    let line_end = line_end(text);
    let entry = &text[range.clone()];
    let mut told = Losses::default();
    // A name that stays can have a colon of its own.
    let new_name = if symbol_id(&after.lib_id) == name {
        name
    } else {
        &*symbol_id(super::base_name(after))
    };
    super::symbol::name_in(after, new_name, &mut told);
    if new_name.is_empty() {
        return Err(LibraryError::NoName);
    }
    if let Some(what) = super::symbol::not_finite(after).new_since(&Losses::default()) {
        return unsupported(format!("the file cannot hold {what}"));
    }
    let placed = |s: &SchSymbol| {
        let turned = (s.rotation, s.mirror_x, s.mirror_y);
        (s.position, turned, s.do_not_populate)
    };
    if placed(before) != placed(after) {
        return unsupported(
            "a library symbol has no place, and its parts are always populated".to_owned(),
        );
    }
    let mut after = after.clone();
    super::symbol::number_by_pads(&mut after, &mut told);
    reconcile(before, &mut after);
    keep_pin_properties(before, &mut after);
    let after = &after;
    let nothing = Unmodelled::default();
    let written = |s: &SchSymbol, name: &str| super::symbol::entry(s, name, version, &nothing);
    newly_lost(&written(before, name).1, &written(after, name).1)?;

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
    let mut check_mapping = false;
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
        let write =
            |p: &Pin, exact: bool| with_line_ends(super::symbol::pin(p, version, exact), line_end);
        let mut new_unit = String::new();
        for (i, j) in pin_changes(old.1, new.1) {
            let Some(i) = i else {
                let pin = &new.1[j.unwrap_or_default()];
                // One that moved and changed its number is still not one without text sizes.
                let zero = |p: &Pin| p.name == pin.name && p.name_size.min(p.number_size) == 0;
                let new_pin = write(pin, old.1.iter().any(zero));
                let body = bodies.iter().find(|(_, _, u)| *u == (old.0, 1));
                let Some((r, _, _)) = body else {
                    new_unit += &new_pin;
                    continue;
                };
                let pins = inside.iter().filter(|(p, ..)| r.contains(&p.start));
                let (at, new_pin) = match pins.max_by_key(|(p, ..)| p.start) {
                    Some((p, ..)) => (p.end, line_after(entry, p.start, &new_pin)),
                    None => (r.end - 1, format!("{line_end}{new_pin}\t\t")),
                };
                edits.0.push((at..at, new_pin));
                continue;
            };
            let pin = &old.1[i];
            check_mapping |= j.is_none_or(|j| pin.number != new.1[j].number);
            let mut found = false;
            for (r, ..) in shown().filter(|(_, n, _)| {
                n.is("pin")
                    && n.value("number") == Some(pin.number.as_str())
                    && point(n, "at") == Some(pin.position)
            }) {
                found = true;
                match j {
                    Some(j) => {
                        let (old, new) = (write(pin, true), write(&new.1[j], true));
                        let new = patch(&entry[r.clone()], &old, &new)?;
                        edits.put(r, new)?;
                    }
                    None => edits.put(&with_line(entry, r), String::new())?,
                }
            }
            if !found {
                return unsupported(format!("pin {} was not found in the file", pin.number));
            }
        }
        if old.2 != new.2 {
            let elsewhere = old_units.iter().zip(&new_units);
            let kept_elsewhere = |g: &SchGraphic| {
                let mut others = elsewhere.clone().filter(|(other, _)| other.0 != old.0);
                others.any(|(_, other)| other.2.contains(g))
            };
            let shown: Vec<_> = inside
                .iter()
                .filter(|(_, n, u)| (*u == 0 || *u == old.0) && crate::sch::draws(n, version))
                .collect();
            let body = bodies.iter().find(|(_, _, u)| *u == (old.0, 1));
            new_unit += &change_drawings(
                (entry, version),
                &shown,
                body.map(|(r, _, _)| *r),
                (old.2, new.2),
                kept_elsewhere,
                &mut edits,
            )?;
        }
        if !new_unit.is_empty() {
            let name = quote(&format!("{name}_{}_1", old.0));
            let new_unit = format!("\t(symbol {name}{line_end}{new_unit}\t\t){line_end}\t");
            edits.0.push((lists.end..lists.end, new_unit));
        }
    }
    if check_mapping {
        check_simulation_pins(&root, version, name, before, after)?;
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
        with_line_ends(written(&bare, name).0, line_end)
    };
    let mut entry = patch(&changed, &bare(before), &bare(after))?;

    if new_name != name {
        if symbols().any(|(_, n)| n.arg_str(0) == Some(new_name)) {
            return Err(LibraryError::Exists(new_name.to_owned()));
        }
        entry = renamed(&entry, name, new_name)?;
    }
    let mut out = Edits::default();
    out.put(range, entry)?;
    if new_name != name {
        // Earlier ones of the name would come to light.
        for (r, n) in symbols() {
            if n.arg_str(0) == Some(name) && r != range {
                out.put(&with_line(text, r), String::new())?;
            }
        }
        let derived = |n: &Node<'_>| n.value("extends") == Some(name) && n.arg_str(0) != Some(name);
        for (r, _) in symbols().filter(|(_, n)| derived(n)) {
            let derived = &text[r.clone()];
            let lists = root_lists(derived)?;
            if let Some((e, _)) = lists.lists.iter().find(|(_, n)| n.is("extends")) {
                let new = format!("(extends {})", quote(new_name));
                out.put(&(r.start + e.start..r.start + e.end), new)?;
            }
        }
    }
    let new = out.apply(text);
    let wanted = written(after, new_name).0;
    let result = read_symbol(&new, new_name)
        .map_err(|_| Unmatched("symbol".to_owned()))?
        .item;
    if wanted == written(before, name).0 {
        let pins = |s: &SchSymbol| -> Vec<[Coord; 2]> {
            let pins = units(s).into_iter().flat_map(|(_, pins, _)| pins);
            pins.map(|p| [p.name_size, p.number_size]).collect()
        };
        if pins(before) != pins(after) && pins(&result) != pins(after) {
            return unsupported("the file cannot hold the text size of a pin".to_owned());
        }
    } else {
        let again = || {
            let alone = format!("(kicad_symbol_lib (version {version}) {wanted})");
            Some(written(&read_symbol(&alone, new_name).ok()?.item, new_name).0)
        };
        let item = "symbol, such as a pin that several units share and that changes in one of them";
        check(&written(&result, new_name).0, &wanted, again, item)?;
    }
    Ok(Changed {
        text: new,
        item: result,
        diagnostics: told.into_diagnostics(),
    })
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
    let lists = root_lists(entry)?.lists;
    // A damaged library can derive a symbol from itself.
    let own = |n: &Node<'_>| n.is("extends") && n.arg_str(0).is_some_and(|n| symbol_id(n) == old);
    for (r, _) in lists.iter().filter(|(_, n)| own(n)) {
        edits.put(r, format!("(extends {})", quote(new)))?;
    }
    for (r, n) in lists.iter().filter(|(_, n)| n.is("symbol")) {
        let unit = n.arg_str(0).map(symbol_id);
        if let Some(suffix) = unit.as_deref().and_then(|n| n.strip_prefix(old)) {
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
            let same = update_symbol(SYMBOLS, name, &read(SYMBOLS, name))
                .unwrap()
                .text;
            assert_eq!(same, SYMBOLS);
        }
    }

    #[test]
    fn a_pin_changes_alone() {
        let mut s = read(SYMBOLS, "BUF");
        s.pins[1].name = "~{A}".into();
        s.pins[1].decoration = PinDecoration::Inverted;
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap().text;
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
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap().text;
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
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap().text;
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
    fn renumbering_requires_new_simulation_pins() {
        let text = SYMBOLS.replace(r#""MPN" "OLD""#, r#""Sim.Pins" "1=in 2=out""#);
        let mut s = read(&text, "BUF");
        s.pins[1].number = "2".into();
        s.pins[2].number = "1".into();
        assert!(matches!(
            update_symbol(&text, "BUF", &s),
            Err(LibraryError::Unsupported(why)) if why.contains("Sim.Pins")
        ));
        s.properties.insert("Sim.Pins".into(), "2=in 1=out".into());
        let changed = update_symbol(&text, "BUF", &s).unwrap();
        assert_eq!(
            read(&changed.text, "BUF2").properties["Sim.Pins"],
            "2=in 1=out"
        );
    }

    #[test]
    fn simulation_pins_of_a_descendant_follow_the_whole_chain() {
        let text = SYMBOLS.replace(
            r#"(symbol "BUF2""#,
            r#"(symbol "AMP" (extends "BUF2") (property "Sim.Pins" "1=in 2=out"))
    (symbol "BUF2""#,
        );
        let mut s = read(&text, "BUF");
        s.pins[1].name = "IN".into();
        let mut extra = s.pins[1].clone();
        extra.number = "4".into();
        extra.position = Point::from_mm(-7.62, -2.54);
        s.pins.insert(2, extra);
        let changed = update_symbol(&text, "BUF", &s).unwrap();
        let inherited = read(&changed.text, "AMP");
        assert_eq!(inherited.pins[1].name, "IN");
        assert!(inherited.pins.iter().any(|p| p.number == "4"));
        assert_eq!(inherited.properties["Sim.Pins"], "1=in 2=out");

        s.pins.retain(|p| p.number != "2");
        assert!(matches!(
            update_symbol(&text, "BUF", &s),
            Err(LibraryError::Unsupported(why)) if why.contains("AMP") && why.contains("Sim.Pins")
        ));
        let unrelated = text.replace(r#"(extends "BUF2")"#, "");
        let changed = update_symbol(&unrelated, "BUF", &s).unwrap();
        assert!(
            read(&changed.text, "BUF")
                .pins
                .iter()
                .all(|p| p.number != "2")
        );
    }

    #[test]
    fn empty_descendant_simulation_pins_allow_pin_removal() {
        for (version, value) in [("20241209", "~"), ("20250318", "{space}")] {
            let text = SYMBOLS.replace("20241209", version).replace(
                r#"(extends "BUF")"#,
                &format!(r#"(extends "BUF") (property "Sim.Pins" "{value}")"#),
            );
            let mut s = read(&text, "BUF");
            s.pins.retain(|p| p.number != "2");
            let changed = update_symbol(&text, "BUF", &s).unwrap();
            let child = read(&changed.text, "BUF2");
            assert_eq!(child.properties["Sim.Pins"].trim(), "");
            assert!(child.pins.iter().all(|p| p.number != "2"));
        }
    }

    #[test]
    fn derived_symbols_follow_a_rename() {
        let mut s = read(SYMBOLS, "BUF");
        s.lib_id = "GATE".into();
        let new = update_symbol(SYMBOLS, "BUF", &s).unwrap().text;
        assert!(new.contains("(symbol \"GATE_2_1\"") && new.contains("(extends \"GATE\")"));
        assert_eq!(read(&new, "BUF2").pins.len(), 3);
        s.lib_id = "BUF2".into();
        assert_eq!(
            update_symbol(SYMBOLS, "BUF", &s),
            Err(LibraryError::Exists("BUF2".into()))
        );

        let mut d = read(SYMBOLS, "BUF2");
        d.value = "X".into();
        let new = update_symbol(SYMBOLS, "BUF2", &d).unwrap().text;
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

    /// KT-WFOOT-7.6
    #[test]
    fn one_of_two_pads_that_differ_in_their_ids_alone_can_go() {
        let twin = FOOTPRINT.replace("\"2\" smd roundrect (at 1 ", "\"1\" smd roundrect (at -1 ");
        let twin = twin.replace(" (thermal_bridge_angle 45)", "");
        for gone in 0..2 {
            let mut b = board(&twin);
            b.pads.remove(gone);
            let new = update_footprint(&twin, &b).unwrap().text;
            assert_eq!(board(&new).pads.len(), 1);
        }
    }

    #[test]
    fn pads_change_in_place() {
        let mut b = board(FOOTPRINT);
        assert_eq!(update_footprint(FOOTPRINT, &b).unwrap().text, FOOTPRINT);
        b.pads[0].size.width = 700_000;
        b.pads[0].position.x = -1_100_000;
        let new = update_footprint(FOOTPRINT, &b).unwrap().text;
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
            id: None,
            ..b.pads[1].clone()
        };
        b.pads.push(extra);
        b.pads.remove(1);
        b.components[0]
            .properties
            .insert("description".into(), "new".into());
        b.components[0].footprint = "SOT-2".into();
        let new = update_footprint(FOOTPRINT, &b).unwrap().text;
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
        let new = update_footprint(FOOTPRINT, &b).unwrap().text;
        assert_eq!(new.matches("(descr ").count(), 1);
        assert!(new.contains("(descr \"new\")"));
    }

    fn with_embedded_model() -> Board {
        use ecad_model::board::{ModelFormat, ModelSource};
        let mut b = board(FOOTPRINT);
        let model = &mut b.components[0].models[0];
        model.format = ModelFormat::Step;
        model.source = ModelSource::Embedded {
            name: "a.step".into(),
            data: b"ISO-10303-21;\nX\n".to_vec().into(),
        };
        b
    }

    #[test]
    fn the_model_can_be_embedded() {
        let b = with_embedded_model();
        let new = update_footprint(FOOTPRINT, &b).unwrap().text;
        assert!(!new.contains("KICAD9_3DMODEL_DIR"));
        let back = board(&new);
        assert_eq!(back.components[0].models, b.components[0].models);
        // The same model again changes nothing.
        assert_eq!(update_footprint(&new, &back).unwrap().text, new);
    }

    /// Changes `from` to `to` in the old text of a footprint before reading it.
    fn footprint_with(from: &str, to: &str) -> String {
        assert!(FOOTPRINT.contains(from));
        FOOTPRINT.replace(from, to)
    }

    #[test]
    fn settings_the_reader_does_not_know_survive_a_change_beside_them() {
        let text = footprint_with("(attr smd)", "(attr smd allow_missing_courtyard)");
        let mut b = board(&text);
        b.components[0].do_not_populate = true;
        let new = update_footprint(&text, &b).unwrap().text;
        assert!(
            new.contains("(attr smd dnp allow_missing_courtyard)"),
            "{new}"
        );
        for p in &mut b.pads {
            p.copper = None;
        }
        b.components[0].do_not_populate = false;
        let new = update_footprint(&text, &b).unwrap().text;
        assert!(new.contains("(attr allow_missing_courtyard)"), "{new}");

        // Pads on a drawing layer, and with words of older versions.
        let text = footprint_with(
            "(pad \"2\" smd roundrect (at 1 0.95) (size 0.6 1) (layers \"F.Cu\" \"F.Mask\" \"F.Paste\")",
            "(pad \"2\" smd roundrect locked (at 1 0.95) (size 0.6 1) (layers F.Cu F.Paste F.SilkS F.Mask)",
        );
        let mut b = board(&text);
        b.pads[1].number = "3".into();
        b.pads[1].paste = [false; 2];
        let new = update_footprint(&text, &b).unwrap().text;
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
        let new = update_footprint(&text, &b).unwrap().text;
        assert!(new.contains("(at 1 3 0 unlocked)"), "{new}");
    }

    #[test]
    fn other_embedded_files_stay_when_a_model_goes() {
        let b = with_embedded_model();
        let one = update_footprint(FOOTPRINT, &b).unwrap().text;
        let font = "(file (name \"f.ttf\") (type font) (data |AAAA|) (checksum \"0\"))";
        let start = one.find("(embedded_files").unwrap() + "(embedded_files".len();
        let two = format!("{} {font}{}", &one[..start], &one[start..]);
        for (text, kept) in [(&one, false), (&two, true)] {
            let mut b = board(text);
            b.components[0].models.clear();
            let new = update_footprint(text, &b).unwrap().text;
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
        let new = update_footprint(&text, &b).unwrap().text;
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
        let new = update_footprint(&text, &b).unwrap().text;
        assert!(new.contains(&field("NEW")), "{new}");
        assert!(new.contains(&described.replace("text", "other")), "{new}");
        assert!(!new.contains("fp_text"), "{new}");
        b.components[0].properties.remove("MPN");
        let new = update_footprint(&text, &b).unwrap().text;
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
        let new = update_footprint(text, &b).unwrap().text;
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
        let new = update_symbol(&text, "D", &s).unwrap().text;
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
        let new = update_symbol(&text, "P", &s).unwrap().text;
        assert!(new.contains(&pin.replace("power_in", "passive")), "{new}");
        assert!(
            new.contains("\"Z\" \"z\" (id 9)") && new.contains("(id 10)"),
            "{new}"
        );
        s.pins[0].hidden = false;
        let new = update_symbol(&text, "P", &s).unwrap().text;
        let field = "(property \"ki_description\" \"old\" (id 5) (at 0 0 0) (effects (font (size 1 1)) hide))";
        let described = text.replace("(symbol \"P_1_1\"", &format!("{field} (symbol \"P_1_1\""));
        let mut d = read(&described, "P");
        d.properties.insert("description".into(), "new".into());
        assert_eq!(
            update_symbol(&described, "P", &d).unwrap().text,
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
        let new = update_symbol(&twice, "BUF2", &s).unwrap().text;
        assert_eq!(read(&new, "BUF2").value, "X");
        assert_eq!(
            remove_symbol(&twice, "BUF2")
                .unwrap()
                .matches("BUF2")
                .count(),
            0
        );
    }
}
