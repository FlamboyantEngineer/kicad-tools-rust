//! Texts of a schematic sheet.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use super::EditError;
use super::editor::{header, inside, new_id};
use crate::Error;
use crate::common::unescape_text;
use crate::sch::file_version;
use crate::sexpr::{RootLists, root_lists};
use crate::write::patch::{Edits, line_after, with_line, with_line_ends};
use crate::write::{decimal, quote_text};

/// A text or text box on a schematic sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct SheetText {
    /// Its `uuid`. Empty in a file from before KiCad 6, which has none.
    pub id: String,
    /// What it says.
    pub text: String,
    /// Whether the circuit simulation leaves it out. Otherwise a line such as `.tran 1u 10m` in it goes into the SPICE netlist.
    pub exclude_from_simulation: bool,
}

/// A new, another or no more text on a schematic sheet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextChange {
    /// The `uuid` of the text. `None` for a new one.
    pub id: Option<String>,
    /// What the text says before the change. With another text there is a conflict. `None` takes any.
    pub was: Option<String>,
    /// What it is to say. `None` removes it.
    pub text: Option<String>,
    /// Where a new text begins, in nanometres with Y down. Without one it goes beside what is on the sheet.
    pub place: Option<[i64; 2]>,
}

/// Why a change of a text was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TextConflict {
    /// No text on the sheet has the id.
    NoText,
    /// The text says something else by now.
    Changed {
        /// What it says.
        now: String,
    },
}

impl std::fmt::Display for TextConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoText => f.write_str("no text has this id"),
            Self::Changed { now } => write!(f, "the text was changed meanwhile, to {now:?}"),
        }
    }
}

/// What [`change_texts`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct TextsChanged {
    /// The file with the changes.
    pub text: String,
    /// The changes that were made, by their places in the list.
    pub changed: Vec<usize>,
    /// The changes with nothing to do.
    pub already: Vec<usize>,
    /// The new texts: the place of the change and the id.
    pub added: Vec<(usize, String)>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, TextConflict)>,
    /// Where the version of the user is kept, when a file was changed.
    pub backup: Option<PathBuf>,
}

/// What a change asks of the text that is there.
pub(crate) enum Step {
    Already,
    Conflict(TextConflict),
    To(String),
    Remove,
}

impl TextChange {
    /// Why the change cannot be for any text.
    pub(crate) fn fault(&self) -> Option<&'static str> {
        match (&self.id, &self.text) {
            (_, Some(text)) if text.trim().is_empty() => Some("a text cannot be empty"),
            (_, Some(text)) if text.contains(['\0', '\r']) => {
                Some("a text cannot hold this character")
            }
            (None, None) => Some("a change has an id or a text"),
            _ => None,
        }
    }

    pub(crate) fn step(&self, now: &str) -> Step {
        if self.text.as_deref() == Some(now) {
            return Step::Already;
        }
        if self.was.as_ref().is_some_and(|was| was != now) {
            return Step::Conflict(TextConflict::Changed {
                now: now.to_owned(),
            });
        }
        self.text.clone().map_or(Step::Remove, Step::To)
    }
}

/// KiCad's usual grid, and the distance of a new text from the drawing.
pub(crate) const GRID: i64 = 1_270_000;
const AWAY: i64 = 10 * GRID;

/// A place for a new text beside items at these places: above them, or below when they are near the top of the page.
pub(crate) fn beside(items: impl Iterator<Item = [i64; 2]>) -> [i64; 2] {
    let all = items.fold(None, |all: Option<[i64; 3]>, [x, y]| {
        let [left, top, bottom] = all.unwrap_or([x, y, y]);
        Some([left.min(x), top.min(y), bottom.max(y)])
    });
    let Some([left, top, bottom]) = all else {
        return [2 * AWAY, 2 * AWAY];
    };
    let y = if top >= 2 * AWAY {
        top - AWAY
    } else {
        bottom.saturating_add(AWAY)
    };
    [left.max(AWAY) / GRID * GRID, y / GRID * GRID]
}

/// Where the next text goes below one at `y`.
pub(crate) fn below(y: i64, text: &str) -> i64 {
    let lines = text.lines().count() as i64;
    y.saturating_add(GRID * 2 * (1 + lines))
}

struct Found {
    text: SheetText,
    /// The list of the item, and the string in it.
    range: Range<usize>,
    at: Range<usize>,
}

fn is_text(head: Option<&str>) -> bool {
    matches!(head, Some("text" | "text_box"))
}

fn find(text: &str, root: &RootLists<'_>) -> Result<Vec<Found>, EditError> {
    let head = root.atoms.first().and_then(|(_, n)| n.as_str());
    if head != Some("kicad_sch") {
        let found = head.unwrap_or("").to_owned();
        return Err(EditError::Read(Error::NotKicad {
            expected: "kicad_sch",
            found,
        }));
    }
    let mut out = Vec::new();
    for (range, node) in &root.lists {
        if !is_text(node.head()) {
            continue;
        }
        let atoms = inside(text, range)?.atoms;
        let (Some((at, _)), Some(says)) = (atoms.get(1), node.arg_str(0)) else {
            continue;
        };
        out.push(Found {
            text: SheetText {
                id: node.value("uuid").unwrap_or_default().to_owned(),
                text: unescape_text(says),
                exclude_from_simulation: node.flag("exclude_from_sim"),
            },
            range: range.clone(),
            at: at.clone(),
        });
    }
    Ok(out)
}

/// The texts and text boxes on the sheet of a `.kicad_sch` file, in the order of the file.
///
/// # Errors
/// When the text is not a KiCad schematic.
pub fn read_texts(text: &str) -> Result<Vec<SheetText>, EditError> {
    let found = find(text, &root_lists(text)?)?;
    Ok(found.into_iter().map(|f| f.text).collect())
}

/// The first file version in which a text says whether the simulation leaves it out.
const EXCLUDES: u32 = 20_231_120;

/// Adds, changes and removes texts in the text of a `.kicad_sch` file. The rest of the file stays as it is, byte for byte.
///
/// Each change stands for itself: what was changed meanwhile stays and is a conflict, and all others are made. A new text
/// takes part in the circuit simulation, so that a directive goes into the netlist.
///
/// ```
/// use kicad_tools::edit::{TextChange, change_texts, read_texts};
///
/// let sheet = std::fs::read_to_string("docs/samples/sensor-module.kicad_sch")?;
/// let directive = TextChange {
///     text: Some(".tran 1u 10m".into()),
///     ..TextChange::default()
/// };
/// let result = change_texts(&sheet, &[directive])?;
/// assert!(read_texts(&result.text)?.iter().any(|t| t.text == ".tran 1u 10m"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
/// When the text is not a KiCad schematic, or a new text is empty or would read back as another one.
pub fn change_texts(text: &str, changes: &[TextChange]) -> Result<TextsChanged, EditError> {
    let root = root_lists(text)?;
    let found = find(text, &root)?;
    let faults = changes.iter().enumerate();
    let faults: Vec<_> = faults
        .filter_map(|(i, c)| Some((i, c.fault()?.to_owned())))
        .collect();
    if !faults.is_empty() {
        return Err(EditError::Refused(faults));
    }
    let mut out = TextsChanged::default();
    let mut edits = Edits::default();
    let mut expected: Vec<SheetText> = found.iter().map(|f| f.text.clone()).collect();
    let mut removed = HashSet::new();
    let mut new = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        let Some(id) = &change.id else {
            new.push((i, change));
            continue;
        };
        let at = expected
            .iter()
            .position(|t| !id.is_empty() && t.id == *id && !removed.contains(&t.id));
        let (Some(now), Some(place)) = (
            at.and_then(|i| expected.get_mut(i)),
            at.and_then(|i| found.get(i)),
        ) else {
            out.conflicts.push((i, TextConflict::NoText));
            continue;
        };
        match change.step(&now.text) {
            Step::Already => {
                out.already.push(i);
                continue;
            }
            Step::Conflict(why) => {
                out.conflicts.push((i, why));
                continue;
            }
            Step::To(new) => {
                edits.put(&place.at, quote_text(&new))?;
                now.text = new;
            }
            Step::Remove => {
                edits.put(&with_line(text, &place.range), String::new())?;
                removed.insert(id.clone());
            }
        }
        out.changed.push(i);
    }
    expected.retain(|t| !removed.contains(&t.id));
    add(text, &root, &new, &mut edits, &mut out, &mut expected)?;
    out.changed.sort_unstable();
    out.text = edits.apply(text);
    let mut read = read_texts(&out.text)?;
    let by_id = |a: &SheetText, b: &SheetText| a.id.cmp(&b.id);
    read.sort_by(by_id);
    expected.sort_by(by_id);
    if read != expected {
        return Err(EditError::NotAsPlanned);
    }
    Ok(out)
}

fn add(
    text: &str,
    root: &RootLists<'_>,
    new: &[(usize, &TextChange)],
    edits: &mut Edits,
    out: &mut TextsChanged,
    expected: &mut Vec<SheetText>,
) -> Result<(), EditError> {
    if new.is_empty() {
        return Ok(());
    }
    let version = file_version(&header(root, &["version"]));
    let places = root.lists.iter().filter_map(|(_, n)| {
        let [x, y] = [0, 1].map(|i| n.child("at").and_then(|at| at.arg_f64(i)));
        Some([x?, y?].map(|v| (v * 1e6) as i64))
    });
    let mut free = beside(places);
    let last = |is: &dyn Fn(&str) -> bool| {
        let lists = root.lists.iter().rev();
        let mut lists = lists.filter(|(_, n)| n.head().is_some_and(is));
        lists.next().map(|(range, _)| range.end)
    };
    let end = last(&|h| is_text(Some(h)))
        .or_else(|| last(&|h| h == "lib_symbols"))
        .or_else(|| last(&|_| true))
        .unwrap_or(root.end);
    let mut lines = String::new();
    for (i, change) in new {
        let Some(says) = &change.text else {
            continue;
        };
        let id = new_id(text.len() as u64, says, *i, |id| text.contains(id));
        let place = change.place.unwrap_or_else(|| {
            let place = free;
            free[1] = below(place[1], says);
            place
        });
        let [x, y] = place.map(|v| decimal(v as f64 / 1e6, 6));
        let excludes = if version >= EXCLUDES {
            "\n\t\t(exclude_from_sim no)"
        } else {
            ""
        };
        let item = format!(
            "(text {}{excludes}\n\t\t(at {x} {y} 0)\n\t\t(effects\n\t\t\t(font\n\t\t\t\t(size 1.27 1.27)\n\t\t\t)\n\t\t\t\
             (justify left bottom)\n\t\t)\n\t\t(uuid \"{id}\")\n\t)",
            quote_text(says)
        );
        let item = with_line_ends(item, crate::write::patch::line_end(text));
        lines.push_str(&line_after(text, end, &item));
        out.changed.push(*i);
        out.added.push((*i, id.clone()));
        expected.push(SheetText {
            id,
            text: says.clone(),
            exclude_from_simulation: false,
        });
    }
    edits.put(&(end..end), lines)?;
    Ok(())
}
