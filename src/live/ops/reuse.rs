//! A second sheet that uses the file of another one.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::ops::Range;
use std::path::PathBuf;

use crate::library_project::{ChangeSet, Disk};
use crate::write::patch::line_end;

use super::super::{ApiError, Schematic, to_mm};
use super::files::{apply, inside, restore};
use super::invalid;
use super::sheets::{SheetFiles, offset, sheet_name};
use super::step::on_document;
use super::symbols::{Placed, reference, split_reference};

/// The sheet that [`reuse_sheet`] adds.
#[derive(Debug, Clone, Copy)]
pub struct ReuseOptions<'a> {
    /// Its name.
    pub name: &'a str,
    /// The place of its symbol.
    pub at: [i64; 2],
    /// Added to the number of each reference. Without it, the next hundred that is free.
    pub reference_offset: Option<u32>,
    /// Works everything out and reports it, and leaves the files as they are.
    pub dry_run: bool,
}

/// What [`reuse_sheet`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReusedSheet {
    /// Whether the files were changed: not in a dry run.
    pub applied: bool,
    /// The names of the new sheet, such as `/Channel 2/`.
    pub sheet: String,
    /// The new references by the old ones.
    pub references: BTreeMap<String, String>,
    /// The files that change.
    pub files: Vec<PathBuf>,
    /// The name of the backup of these files, a folder in `library-backups` beside the project.
    pub backup: Option<String>,
}

/// The range of the list that starts at `start` in KiCad's file format.
fn list(text: &str, start: usize) -> Range<usize> {
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for (i, b) in text.as_bytes()[start..].iter().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return start..start + i + 1;
                }
            }
            _ => {}
        }
    }
    start..text.len()
}

/// Where `head` starts outside of quotes.
fn places<'a>(text: &'a str, head: &'a str) -> impl Iterator<Item = usize> + 'a {
    let (mut quoted, mut escaped) = (false, false);
    let bytes = text.as_bytes();
    bytes.iter().enumerate().filter_map(move |(i, b)| {
        let outside = !quoted;
        match b {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            _ => {}
        }
        (outside && bytes[i..].starts_with(head.as_bytes())).then_some(i)
    })
}

/// The text of the quoted value after `head`, which ends with its quote, in `inside`.
fn value(inside: &str, head: &str) -> Option<Range<usize>> {
    let start = places(inside, head).next()? + head.len();
    let mut escaped = false;
    let end = inside.as_bytes()[start..].iter().position(|b| {
        let ends = *b == b'"' && !escaped;
        escaped = *b == b'\\' && !escaped;
        ends
    })?;
    Some(start..start + end)
}

fn uuid() -> String {
    let bits = || RandomState::new().build_hasher().finish();
    let (a, b) = (bits(), bits());
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xffff,
        a & 0xfff,
        (b >> 48) & 0x3fff | 0x8000,
        b & 0xffff_ffff_ffff
    )
}

/// Gives every symbol and sheet below `old` a second place below `new`. `count` gets the old path of
/// each symbol.
fn second_place(
    text: &str,
    old: &str,
    new: &str,
    mut renamed: impl FnMut(&str) -> String,
    page: &mut u32,
    count: &mut impl FnMut(&str),
) -> String {
    let mut out = String::with_capacity(text.len() * 5 / 4);
    let mut done = 0;
    let head = format!("(path \"{old}");
    let eol = line_end(text);
    for found in places(text, &head) {
        let range = list(text, found);
        let entry = &text[range.clone()];
        // Not a path that only starts alike.
        if !entry[head.len()..].starts_with(['"', '/']) {
            continue;
        }
        out.push_str(&text[done..range.end]);
        done = range.end;
        let mut copy = entry.replacen(old, new, 1);
        if let Some(range) = value(&copy, "(reference \"") {
            if let Some(path) = value(entry, "(path \"") {
                count(&entry[path]);
            }
            let reference = renamed(&copy[range.clone()]);
            copy.replace_range(range, &reference);
        } else if let Some(range) = value(&copy, "(page \"") {
            *page = page.saturating_add(1);
            copy.replace_range(range, &page.to_string());
        }
        // On a line of its own when the first one is.
        let line = text[..range.start].rfind('\n').map_or(0, |n| n + 1);
        let indent = &text[line..range.start];
        if indent.trim().is_empty() {
            out.push_str(eol);
            out.push_str(indent);
        } else {
            out.push(' ');
        }
        out.push_str(&copy);
    }
    out.push_str(&text[done..]);
    out
}

/// A copy of the sheet's list with a name, a place, a page and identifiers of its own.
fn second_sheet(sheet: &str, id: &str, name: &str, shift: [f64; 2], page: u32) -> Option<String> {
    let mut out = sheet.to_owned();
    let mut from = 0;
    loop {
        let found = places(&out[from..], "(at ").next();
        let Some(found) = found else { break };
        let start = from + found + 4;
        let end = start + out[start..].find(')')?;
        let mut parts: Vec<String> = out[start..end].split(' ').map(str::to_owned).collect();
        for (part, by) in parts.iter_mut().zip(shift) {
            let moved = (part.parse::<f64>().ok()? + by) * 1e6;
            *part = (moved.round() / 1e6).to_string();
        }
        out.replace_range(start..end, &parts.join(" "));
        from = start;
    }
    let mut from = 0;
    let mut first = true;
    while let Some(range) = value(&out[from..], "(uuid \"") {
        let range = from + range.start..from + range.end;
        let new = if first { id.to_owned() } else { uuid() };
        first = false;
        // After the closing quote.
        from = range.start + new.len() + 1;
        out.replace_range(range, &new);
    }
    let range = value(&out, "(property \"Sheetname\" \"")?;
    let name = crate::write::quote(name);
    out.replace_range(range, name.get(1..name.len() - 1)?);
    let range = value(&out, "(page \"")?;
    out.replace_range(range, &page.to_string());
    Some(out)
}

/// The list of the sheet with the identifier `own`.
fn sheet_range(text: &str, own: &str) -> Option<Range<usize>> {
    let uuid = format!("(uuid \"{own}\")");
    places(text, "(sheet")
        .filter(|at| text[at + "(sheet".len()..].starts_with(|c: char| c.is_ascii_whitespace()))
        .map(|at| list(text, at))
        .find(|range| places(&text[range.clone()], &uuid).next().is_some())
}

/// Adds another sheet that uses the same file as `source`, such as for the next channel, so that later edits
/// of the drawing show in both. KiCad has no command for this: it changes the saved files and has KiCad read
/// them again. The schematic has to be saved, and its undo history is lost.
///
/// # Errors
/// For a root sheet, a schematic with unsaved changes, a file outside the project's folder or one that is
/// not as KiCad writes it, when a name or a reference is in use, and when a file cannot be written. When
/// KiCad does not show the sheet, the old files are put back.
pub fn reuse_sheet(
    schematic: &Schematic,
    source: &str,
    options: &ReuseOptions,
) -> Result<ReusedSheet, ApiError> {
    let placed = Placed::read(schematic.clone())?;
    let name = options.name;
    let source = &placed.sheets[placed.sheet(Some(source))?];
    if source.depth == 0 {
        return Err(invalid("a root sheet cannot be used again"));
    }
    let place = on_document("the place of the new sheet", options.at)?.map(to_mm);
    let (parent, own) = source.path.rsplit_once('/').unwrap_or_default();
    let above = placed.sheets.iter().position(|s| s.path == parent);
    let above = above.ok_or_else(|| invalid("the sheet has no parent"))?;
    let parent = &placed.sheets[above];
    sheet_name(&placed.sheets, parent, name)?;
    let sheet_files = SheetFiles::new(schematic, &placed.sheets);
    if sheet_files.is_shared(above) {
        return Err(invalid(format!(
            "{} is itself used by several sheets",
            parent.file
        )));
    }
    let within = |s: &str| {
        s == source.path
            || s.strip_prefix(&*source.path)
                .is_some_and(|r| r.starts_with('/'))
    };
    let below: Vec<_> = placed
        .symbols
        .iter()
        .filter(|(s, _)| within(&placed.sheets[*s].path))
        .map(|(_, s)| reference(s))
        .collect();
    let taken: BTreeSet<_> = placed.symbols.iter().map(|(_, s)| reference(s)).collect();
    let offset = offset(options.reference_offset, &below, &taken)?;
    let mut highest = placed.highest();
    let mut references = BTreeMap::new();
    let mut renamed = |old: &str| match split_reference(old) {
        Some((prefix, _)) if prefix.starts_with('#') => {
            let next = highest.entry(prefix.to_owned()).or_insert(0);
            *next = next.saturating_add(1);
            format!("{prefix}{next:02}")
        }
        Some((prefix, number)) => {
            let new = format!("{prefix}{}", number.saturating_add(offset));
            references.insert(old.to_owned(), new.clone());
            new
        }
        None => old.to_owned(),
    };
    if schematic.is_modified()? != Some(false) && !options.dry_run {
        return Err(invalid(
            "save the schematic first: this works on the saved files",
        ));
    }

    let folder = schematic.folder();
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    for (at, sheet) in placed.sheets.iter().enumerate() {
        if at != above && !within(&sheet.path) {
            continue;
        }
        let path = sheet_files.path(at);
        if !inside(&folder, &path) {
            return Err(invalid(format!(
                "{} is outside the project's folder and stays as it is",
                path.display()
            )));
        }
        if at != above {
            if sheet_files.same(at, above) {
                return Err(invalid("the sheet holds its own parent"));
            }
            files.insert(path);
        }
    }
    let main = sheet_files.path(above);
    let id = uuid();
    let new = format!("{}/{id}", parent.path);
    let mut page = placed
        .sheets
        .iter()
        .filter_map(|s| s.page.parse().ok())
        .max()
        .unwrap_or(placed.sheets.len() as u32)
        .saturating_add(1);
    let own_page = page;
    let mut changes = ChangeSet::new(&Disk);
    let read = |changes: &ChangeSet<'_>, path: &PathBuf| {
        let text = changes.text(path)?;
        text.ok_or_else(|| invalid(format!("{} is missing: save the schematic", path.display())))
    };
    let text = read(&changes, &main)?;
    let range = sheet_range(&text, own).ok_or_else(|| {
        invalid(format!(
            "{} does not hold the sheet as KiCad writes it",
            main.display()
        ))
    })?;
    let sheet = &text[range.clone()];
    let now = places(sheet, "(at ").next().and_then(|at| {
        let at = &sheet[at + "(at ".len()..];
        let mut at = at.split([' ', ')']).map(str::parse::<f64>);
        Some([at.next()?.ok()?, at.next()?.ok()?])
    });
    let now = now.ok_or_else(|| invalid("the sheet has no place in the file"))?;
    let copy = second_sheet(
        sheet,
        &id,
        name,
        [place[0] - now[0], place[1] - now[1]],
        own_page,
    );
    let copy = copy.ok_or_else(|| invalid("the sheet in the file is not as KiCad writes it"))?;
    let changed = format!(
        "{}{}\t{copy}{}",
        &text[..range.end],
        line_end(&text),
        &text[range.end..]
    );
    changes.write(&main, changed);
    let mut there: BTreeMap<String, usize> = BTreeMap::new();
    let mut count = |path: &str| *there.entry(path.to_owned()).or_default() += 1;
    for file in files {
        let text = read(&changes, &file)?;
        let changed = second_place(
            &text,
            &source.path,
            &new,
            &mut renamed,
            &mut page,
            &mut count,
        );
        changes.write(&file, changed);
    }
    // A symbol the file has no place for would be without a reference in the new sheet.
    for (at, sheet) in placed.sheets.iter().enumerate() {
        let symbols = placed.symbols.iter().filter(|(s, _)| *s == at).count();
        let known = there.get(&sheet.path).copied().unwrap_or(0);
        if within(&sheet.path) && known < symbols {
            return Err(invalid(format!(
                "{} has places for {known} of the {symbols} symbols on {}: save the schematic with \
                 KiCad 11 first",
                sheet_files.path(at).display(),
                sheet.names
            )));
        }
    }
    let mut report = ReusedSheet {
        applied: false,
        sheet: format!("{}{name}/", parent.names),
        references,
        files: changes.paths().cloned().collect(),
        backup: None,
    };
    if options.dry_run {
        return Ok(report);
    }
    let backup = apply(changes, &folder, &format!("reuse sheet {}", source.names))?;
    let read_again = schematic.revert().and_then(|()| {
        let there = Schematic::new(schematic)
            .sheets()?
            .into_iter()
            .any(|s| s.path == new);
        there
            .then_some(())
            .ok_or_else(|| invalid("KiCad does not list the new sheet"))
    });
    if let Err(e) = read_again {
        let back = restore(&folder, &backup, true, false)
            .and_then(|old| apply(old, &folder, &format!("restore {backup}")));
        // The error that led here is the one to report.
        let _ = schematic.revert();
        return Err(match back {
            Ok(_) => e,
            Err(more) => invalid(format!(
                "{e}; the old files could not be put back ({more}); the backup is {backup}"
            )),
        });
    }
    report.applied = true;
    report.backup = Some(backup);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_unix_sheet_line_endings() {
        for newline in ["\n", "\r\n"] {
            let sheet = format!("(sheet{newline}\t\t(uuid \"a\"){newline}\t)");
            let text = format!("(kicad_sch{newline}\t{sheet}{newline})");
            assert_eq!(&text[sheet_range(&text, "a").unwrap()], sheet);
            let placed = format!("\t(path \"/a\" (page \"1\")){newline}");
            let copy = second_place(&placed, "/a", "/b", str::to_owned, &mut 1, &mut |_| {});
            assert_eq!(
                copy,
                format!("{placed}\t(path \"/b\" (page \"2\")){newline}")
            );
        }
    }

    /// KT-TOOLS-4.9
    #[test]
    fn a_second_place_for_every_symbol() {
        let text = "(symbol\n\t(path \"/a/b\"\n\t\t(reference \"R1\"))\n\t(path \"/a/bc\"\n\t\t(reference \"R2\")))";
        let mut seen = Vec::new();
        let mut count = |p: &str| seen.push(p.to_owned());
        let out = second_place(
            text,
            "/a/b",
            "/a/n",
            |r| format!("{r}00"),
            &mut 3,
            &mut count,
        );
        assert!(out.contains("(path \"/a/n\"\n\t\t(reference \"R100\"))"));
        assert_eq!(out.matches("(path").count(), 3);
        assert_eq!(seen, ["/a/b"]);
        let nested = "(path \"/a/b/c\" (page \"3\"))";
        let out = second_place(nested, "/a/b", "/a/n", str::to_owned, &mut 3, &mut |_| {});
        assert!(out.ends_with("(path \"/a/n/c\" (page \"4\"))"));
    }

    /// KT-TOOLS-4.9
    #[test]
    fn a_second_place_beside_other_text() {
        let place = |text: &str| {
            let add = |r: &str| format!("{r}9");
            second_place(text, "/a/b", "/a/n", add, &mut 3, &mut |_| {})
        };
        let one_line = r#"(project "p" (path "/a/b" (reference "R1") (unit 1)))"#;
        assert_eq!(
            place(one_line),
            r#"(project "p" (path "/a/b" (reference "R1") (unit 1)) (path "/a/n" (reference "R19") (unit 1)))"#
        );
        let quoted = r#"(property "Note" "see (path \"/a/b\" (reference \"R1\"))")"#;
        assert_eq!(place(quoted), quoted);
        let lines = "(x\r\n\t(path \"/a/b\"\r\n\t))\r\n";
        assert!(!place(lines).replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn lists_end_at_their_own_parenthesis() {
        let text = r#"x (a "\")" (b)) c"#;
        assert_eq!(&text[list(text, 2)], r#"(a "\")" (b))"#);
        let (a, b) = (uuid(), uuid());
        assert!(a != b && a.len() == 36 && &a[14..15] == "4");
    }
}
