//! Changes an item of a library in place.
//!
//! The item is written twice, as it was read and as it should be. What differs between the two
//! is changed in the original text; the rest of the text stays as it is, whether this crate
//! understands it or not.

use std::ops::Range;

use ecad_model::board::Board;
use ecad_model::geometry::{Coord, Point, Shape};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol};

use super::{FootprintOptions, SYMBOL_VERSION, quote};
use crate::library::LibraryError;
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
    let start = head.strip_suffix('\n').map_or(range.start, |h| {
        h.strip_suffix('\r').map_or(h.len(), str::len)
    });
    start..range.end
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

fn atoms<'n, 'a>(n: &'n Node<'a>) -> impl Iterator<Item = &'n Node<'a>> {
    n.items().iter().filter(|c| !matches!(c, Node::List(_)))
}

/// Applies to the list `original` what changed from `before` to `after`.
fn patch(original: &str, before: &str, after: &str) -> Result<String, Unmatched> {
    let node = |t| crate::sexpr::parse(t);
    let (o, b, a) = (node(original)?, node(before)?, node(after)?);
    if b == a {
        return Ok(original.to_owned());
    }
    let (ol, bl, al) = (
        root_lists(original)?,
        root_lists(before)?,
        root_lists(after)?,
    );
    let mut edits = Edits::default();
    if !atoms(&b).eq(atoms(&a)) {
        let trailing = |n: &Node<'_>| {
            let lists = n.items().iter();
            lists
                .skip_while(|c| !matches!(c, Node::List(_)))
                .any(|c| !matches!(c, Node::List(_)))
        };
        if bl.lists.is_empty() && al.lists.is_empty() || trailing(&o) || trailing(&a) {
            return Ok(after.trim().to_owned());
        }
        let head = |text: &str, l: &RootLists<'_>| {
            let start = text.find('(').map_or(0, |i| i + 1);
            let end = l.lists.first().map_or(l.end, |(r, _)| r.start);
            start..start + text[start..end].trim_end().len()
        };
        let new = after[head(after, &al)].to_owned();
        edits.0.push((head(original, &ol), new));
    }
    let mut heads: Vec<&str> = Vec::new();
    for (_, n) in bl.lists.iter().chain(&al.lists) {
        let h = n.head().unwrap_or("");
        if !heads.contains(&h) {
            heads.push(h);
        }
    }
    for h in heads {
        let of = |l: &'_ RootLists<'_>| -> Vec<Range<usize>> {
            let lists = l.lists.iter().filter(|(_, n)| n.head().unwrap_or("") == h);
            lists.map(|(r, _)| r.clone()).collect()
        };
        let (os, bs, as_) = (of(&ol), of(&bl), of(&al));
        // Named items are found by name; the rest have to be the same number of them.
        let named = matches!(h, "property" | "file");
        let name = |t: &str| -> Option<String> {
            let n = crate::sexpr::parse(t).ok()?;
            let n = match h {
                "file" => n.value("name"),
                _ => n.arg_str(0),
            };
            n.map(str::to_owned)
        };
        let bt: Vec<&str> = bs.iter().map(|r| &before[r.clone()]).collect();
        let at: Vec<&str> = as_.iter().map(|r| &after[r.clone()]).collect();
        let same = |x: &&str, y: &&str| crate::sexpr::parse(x) == crate::sexpr::parse(y);
        let place = |t: &str| {
            let n = crate::sexpr::parse(t).ok()?;
            let at = n.child("at")?;
            Some((at.arg_f64(0)?, at.arg_f64(1)?))
        };
        // A pad with another number at the same place is that pad renumbered.
        let numbered = matches!(h, "pad" | "pin");
        let changes = align(
            &bt,
            &at,
            same,
            &[&|x, y| name(x) == name(y), &|x, y| {
                !named && (!numbered || place(x) == place(y))
            }],
        );
        for (i, j) in changes {
            let at_original = match i {
                // What the reader leaves out can be in the file all the same.
                None if bs.is_empty() && matches!(h, "descr" | "tags" | "attr") => os.first(),
                None => None,
                Some(i) if named => {
                    let wanted = name(bt[i]);
                    os.iter().find(|r| name(&original[(*r).clone()]) == wanted)
                }
                Some(i) if os.len() == bs.len() => Some(&os[i]),
                // The writer states what the file leaves to a default.
                Some(_) if os.is_empty() && bs.len() == 1 => None,
                Some(_) => return Err(Unmatched(h.to_owned())),
            };
            match (at_original, j) {
                (Some(r), Some(j)) => {
                    let old = &original[r.clone()];
                    let new = match i {
                        Some(i) => patch(old, bt[i], at[j])?,
                        None => at[j].to_owned(),
                    };
                    edits.0.push((r.clone(), new));
                }
                (Some(r), None) => edits.0.push((with_line(original, r), String::new())),
                (None, Some(j)) => {
                    let last = os.last().or(ol.lists.last().map(|(r, _)| r));
                    let (at_end, new) = match last {
                        Some(r)
                            if original[r.clone()].contains('\n') || original.contains('\n') =>
                        {
                            (r.end, line_after(original, r.start, at[j]))
                        }
                        Some(r) => (r.end, format!(" {}", at[j].trim())),
                        None => (ol.end, format!(" {}", at[j].trim())),
                    };
                    edits.0.push((at_end..at_end, new));
                }
                (None, None) => {}
            }
        }
    }
    Ok(edits.apply(original))
}

/// See [`crate::library::update_footprint`].
pub(crate) fn footprint(text: &str, after: &Board) -> Result<String, LibraryError> {
    let design = crate::read_footprint("", text).map_err(|e| match e {
        crate::Error::Syntax(e) => LibraryError::Syntax(e),
        _ => LibraryError::WrongFile("footprint"),
    })?;
    let options = FootprintOptions {
        embed_models: true,
        ..FootprintOptions::default()
    };
    let write = |b: &Board| {
        super::footprint(b, &options).map_err(|e| LibraryError::Unsupported(e.to_string()))
    };
    let (b, a) = (write(&design.footprints[0])?, write(after)?);
    let whole = crate::sexpr::parse(text)?;
    if whole.is("kicad_footprint_lib") {
        // A library header around the one footprint.
        let root = root_lists(text)?;
        let inner = root.lists.iter().find(|(_, n)| n.is("footprint"));
        let (range, _) = inner.ok_or(LibraryError::WrongFile("footprint"))?;
        let new = patch(&text[range.clone()], &b, &a)?;
        return Ok(format!(
            "{}{new}{}",
            &text[..range.start],
            &text[range.end..]
        ));
    }
    let start = text.find('(').unwrap_or(0);
    let end = root_lists(text)?.end + 1;
    let new = patch(&text[start..end], &b, &a)?;
    Ok(format!("{}{new}{}", &text[..start], &text[end..]))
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
    let design = crate::read_symbol_library("", text)
        .map_err(|_| LibraryError::WrongFile("kicad_symbol_lib"))?;
    let before = design.symbols.iter().find(|s| s.lib_id == name);
    let before = before.ok_or_else(missing)?;
    let root = root_lists(text)?;
    let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
    let (range, node) = symbols()
        .find(|(_, n)| n.arg_str(0) == Some(name))
        .ok_or_else(missing)?;
    let version = design.source.version.as_ref();
    let version = version
        .and_then(|v| v.parse().ok())
        .unwrap_or(SYMBOL_VERSION);
    let entry = &text[range.clone()];
    let new_name = after
        .lib_id
        .rsplit_once(':')
        .map_or(after.lib_id.as_str(), |(_, n)| n);

    // The pins and drawings, in the units they are in.
    let lists = root_lists(entry)?;
    let bodies: Vec<_> = lists
        .lists
        .iter()
        .filter(|(_, n)| n.is("symbol"))
        .filter_map(|(r, n)| Some((r, n, unit_of(n)?)))
        .collect();
    let mut inside: Vec<(Range<usize>, Node<'_>)> = Vec::new();
    for (r, _, _) in &bodies {
        for (inner, n) in root_lists(&entry[(*r).clone()])?.lists {
            inside.push((r.start + inner.start..r.start + inner.end, n));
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
        let write = |p: &Pin| {
            let mut o = String::new();
            super::symbol::pin(&mut o, p, version >= super::symbol::YES_NO_FLAGS);
            o
        };
        let number = |a: &Pin, b: &Pin| a.number == b.number;
        let place = |a: &Pin, b: &Pin| a.position == b.position;
        for (i, j) in align(old.1, new.1, |a, b| a == b, &[&number, &place]) {
            let Some(i) = i else {
                let new_pin = write(&new.1[j.unwrap_or_default()]);
                let body = bodies.iter().find(|(_, _, u)| *u == (old.0, 1));
                let (at, new_pin) = match body {
                    Some((r, _, _)) => {
                        let pins = inside.iter().filter(|(p, _)| r.contains(&p.start));
                        match pins.max_by_key(|(p, _)| p.start) {
                            Some((p, _)) => (p.end, line_after(entry, p.start, &new_pin)),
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
            for (r, _) in inside.iter().filter(|(_, n)| {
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
                let mut o = String::new();
                super::symbol::graphic(&mut o, &g);
                o
            };
            // The file can start a rectangle at any corner.
            let moved = |p: Point| {
                Point::new(
                    if p.x == min.x { low.x } else { high.x },
                    if p.y == min.y { low.y } else { high.y },
                )
            };
            let mut found = false;
            for (r, n) in inside.iter().filter(|(_, n)| n.is("rectangle")) {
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
    Ok(out.apply(text))
}

/// The symbol `entry` and its units under a new name.
fn renamed(entry: &str, old: &str, new: &str) -> Result<String, LibraryError> {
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
}
