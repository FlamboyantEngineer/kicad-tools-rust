//! Counts what a reader could not take over from a document, and turns it into diagnostics.

use std::collections::BTreeMap;

use ecad_model::Diagnostic;

use crate::sexpr::{Node, line_at};

/// Most kinds of items of one diagnostic code that a document lists by name.
const MAX_NOTE_KINDS: usize = 8;
/// Most items that one diagnostic names.
const MAX_NOTE_ITEMS: usize = 8;

/// The counted notes of a document, by code and kind.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notes(BTreeMap<(&'static str, String), Note>);

#[derive(Debug, Clone, Default)]
struct Note {
    count: usize,
    /// Address in the text of the first item, until [`Notes::locate`] knows its line.
    address: Option<usize>,
    line: Option<u32>,
    items: Vec<String>,
}

impl Notes {
    /// Counts `count` items of the kind `what`. `node` is the first of them, and `item` names what it is
    /// about or belongs to.
    pub(crate) fn add(
        &mut self,
        code: &'static str,
        what: &str,
        count: usize,
        node: Option<&Node<'_>>,
        item: impl FnOnce() -> Option<String>,
    ) {
        let note = self.0.entry((code, what.to_owned())).or_default();
        if note.count == 0 {
            note.address = node.and_then(Node::address);
        }
        note.count += count;
        if note.items.len() < MAX_NOTE_ITEMS
            && let Some(item) = item().filter(|item| !note.items.contains(item))
        {
            note.items.push(item);
        }
    }

    /// Finds the lines of the notes in `text`, from which their nodes were parsed. Call it while the text is
    /// still there.
    pub(crate) fn locate(&mut self, text: &str) {
        let start = text.as_ptr().addr();
        let mut places: Vec<(usize, &mut Option<u32>)> = Vec::new();
        for note in self.0.values_mut() {
            let offset = note.address.take().and_then(|a| a.checked_sub(start));
            if let Some(offset) = offset.filter(|&o| o < text.len()) {
                places.push((offset, &mut note.line));
            }
        }
        places.sort_unstable_by_key(|(offset, _)| *offset);
        // One pass over the text, however many notes there are.
        let (mut line, mut from) = (1u32, 0);
        for (offset, place) in places {
            let part = text.get(from..offset).unwrap_or_default();
            line = line.saturating_add(line_at(part, part.len()) - 1);
            from = offset;
            *place = Some(line);
        }
    }

    /// Adds one diagnostic for each kind. The kinds are words of the file, so past [`MAX_NOTE_KINDS`] of one
    /// code the rest share one diagnostic. Items with the code `skipped` were left out.
    pub(crate) fn report(self, skipped: &str, file: &str, out: &mut Vec<Diagnostic>) {
        let mut listed: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut rest: BTreeMap<&'static str, (usize, Note)> = BTreeMap::new();
        for ((code, what), note) in self.0 {
            let kinds = listed.entry(code).or_default();
            *kinds += 1;
            if *kinds > MAX_NOTE_KINDS {
                let (kinds, all) = rest.entry(code).or_default();
                *kinds += 1;
                all.count += note.count;
                all.line = all.line.into_iter().chain(note.line).min();
                continue;
            }
            let count = note.count;
            let message = if code == skipped {
                format!("skipped {count} unsupported `{what}` item(s)")
            } else {
                format!("{what}: {count} item(s)")
            };
            out.push(note.diagnostic(code, message, file));
        }
        for (code, (kinds, note)) in rest {
            let message = format!("and {kinds} more kinds: {} item(s)", note.count);
            out.push(note.diagnostic(code, message, file));
        }
    }
}

impl Note {
    fn diagnostic(self, code: &'static str, message: String, file: &str) -> Diagnostic {
        // What is damaged, rather than unknown to this crate or the model.
        let damaged = [".invalid-number", ".unknown-value"];
        let make = if damaged.iter().any(|end| code.ends_with(end)) {
            Diagnostic::warning
        } else {
            Diagnostic::info
        };
        let count = u32::try_from(self.count).unwrap_or(u32::MAX);
        let mut note = make(code.to_owned(), message).times(count);
        note.file = (!file.is_empty()).then(|| file.to_owned());
        note.line = self.line;
        note.items = self.items;
        note
    }
}

/// Names `file` in the diagnostics that name none.
pub(crate) fn in_file(file: &str, diagnostics: &mut [Diagnostic]) {
    if file.is_empty() {
        return;
    }
    for d in diagnostics {
        d.file.get_or_insert_with(|| file.to_owned());
    }
}
