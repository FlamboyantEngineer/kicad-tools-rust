//! Texts of the open schematic, such as the directives of a circuit simulation.

use std::collections::BTreeMap;

use super::super::proto::Message;
use super::super::{ApiError, Schematic, Sheet, item_id};
use super::invalid;
use super::step::{Step, sheet as sheet_called, vector_nm};
use crate::edit::texts::{self as edit, beside};
use crate::edit::{SheetText, TextChange, TextConflict};
use crate::live::geometry;

/// The texts in KiCad's API.
const KINDS: [&str; 2] = ["KOT_SCH_TEXT", "KOT_SCH_TEXTBOX"];

/// What [`change_texts`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct TextsReport {
    /// Whether the schematic was changed. Not in a dry run, nor when there was nothing to do.
    pub applied: bool,
    /// The changes that were made, or would be, by their places in the list.
    pub changed: Vec<usize>,
    /// The changes with nothing to do.
    pub already: Vec<usize>,
    /// The new texts: the place of the change and the id. Without ids in a dry run.
    pub added: Vec<(usize, String)>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, TextConflict)>,
}

/// Where the text is in an item.
fn key(item: &Message) -> &'static str {
    if item.kind() == "SchematicTextBox" {
        "textbox.text"
    } else {
        "text.text"
    }
}

fn read(item: &Message) -> SheetText {
    let mut out = SheetText::default();
    item_id(item).clone_into(&mut out.id);
    item.text(key(item)).clone_into(&mut out.text);
    out.exclude_from_simulation = item.flag("exclude_from_sim");
    out
}

/// The texts and text boxes of the open schematic by sheet. A sheet that is used twice gives them for each of its places.
///
/// # Errors
/// When KiCad does not answer.
pub fn sheet_texts(schematic: &Schematic) -> Result<Vec<(Sheet, Vec<SheetText>)>, ApiError> {
    let sheets = schematic.sheets()?.into_iter().map(|sheet| {
        let items = schematic.on(&sheet).items(&KINDS)?;
        Ok((sheet, items.iter().map(read).collect()))
    });
    sheets.collect()
}

/// Adds, changes and removes texts in the open schematic, as one undo step. Changes that do not fit any more are conflicts,
/// and all others are made, as in [`change_texts`](crate::edit::change_texts) for a file. New texts go on the sheet with
/// the name or path `sheet`, or on the first one.
///
/// # Errors
/// [`ApiError::Invalid`] when a new text is empty, or when KiCad refuses a change or does not keep it, which drops the whole
/// step.
///
/// # Examples
///
/// ```no_run
/// use kicad_tools::edit::TextChange;
/// use kicad_tools::live::{Client, ops};
///
/// let directive = TextChange { text: Some(".tran 1u 10m".into()), ..TextChange::default() };
/// let schematic = Client::connect()?.schematic()?;
/// let report = ops::change_texts(&schematic, None, &[directive], &ops::Step::default())?;
/// println!("added {:?}", report.added);
/// # Ok::<(), kicad_tools::live::ApiError>(())
/// ```
pub fn change_texts(
    schematic: &Schematic,
    sheet: Option<&str>,
    changes: &[TextChange],
    step: &Step,
) -> Result<TextsReport, ApiError> {
    if let Some(why) = changes.iter().find_map(TextChange::fault) {
        return Err(invalid(why));
    }
    let mut out = TextsReport::default();
    let mut left: BTreeMap<&str, Vec<(usize, &TextChange)>> = BTreeMap::new();
    for (i, change) in changes.iter().enumerate() {
        if let Some(id) = &change.id {
            left.entry(id).or_default().push((i, change));
        }
    }
    let mut work = Vec::new();
    if !left.is_empty() {
        for place in schematic.sheets()? {
            let on = schematic.on(&place);
            let (mut changed, mut removed) = (Vec::new(), Vec::new());
            for mut item in on.items(&KINDS)? {
                let Some(asked) = left.remove(item_id(&item)) else {
                    continue;
                };
                match take(&mut item, asked, &mut out) {
                    Some(true) => changed.push(item),
                    Some(false) => removed.push(item_id(&item).to_owned()),
                    None => {}
                }
            }
            if !changed.is_empty() || !removed.is_empty() {
                work.push((on, changed, removed));
            }
        }
    }
    let missing = left.into_values().flatten();
    let missing = missing.map(|(i, _)| (i, TextConflict::NoText));
    out.conflicts.extend(missing);
    out.conflicts.sort_by_key(|(i, _)| *i);
    let new = changes.iter().enumerate();
    let new: Vec<_> = new.filter(|(_, c)| c.id.is_none()).collect();
    let new = if new.is_empty() {
        None
    } else {
        Some(new_texts(schematic, sheet, &new)?)
    };
    if work.is_empty() && new.is_none() {
        return Ok(out);
    }
    step.send(schematic, "Change texts", || {
        for (on, changed, removed) in work {
            if !changed.is_empty() {
                let asked: Vec<_> = changed.iter().map(read).collect();
                let kept = step.update(&on, changed)?;
                let kept: Vec<_> = kept.iter().map(read).collect();
                if let Some(lost) = asked.iter().find(|t| !kept.contains(t)) {
                    return Err(ApiError::UnexpectedAnswer(format!(
                        "KiCad did not keep the text {:?}",
                        lost.text
                    )));
                }
            }
            if !removed.is_empty() {
                let ids: Vec<&str> = removed.iter().map(String::as_str).collect();
                step.delete(&on, &ids)?;
            }
        }
        if let Some((on, places, items)) = new {
            let made = step.create(&on, &items)?;
            out.changed.extend(&places);
            if !step.dry_run {
                let ids = made.iter().map(|i| item_id(i).to_owned());
                out.added = places.into_iter().zip(ids).collect();
            }
        }
        Ok(())
    })?;
    out.changed.sort_unstable();
    out.applied = !step.dry_run;
    Ok(out)
}

/// Does to a text what the changes say. Tells whether it has another text or is to go, and `None` when it stays.
fn take(
    item: &mut Message,
    asked: Vec<(usize, &TextChange)>,
    out: &mut TextsReport,
) -> Option<bool> {
    let mut done = None;
    for (i, change) in asked {
        if done == Some(false) {
            out.conflicts.push((i, TextConflict::NoText));
            continue;
        }
        let key = key(item);
        done = match change.step(item.text(key)) {
            edit::Step::Already => {
                out.already.push(i);
                continue;
            }
            edit::Step::Conflict(why) => {
                out.conflicts.push((i, why));
                continue;
            }
            edit::Step::To(text) => {
                item.set(key, text);
                Some(true)
            }
            edit::Step::Remove => Some(false),
        };
        out.changed.push(i);
    }
    done
}

/// The sheet, the places of the changes and the items to make.
type New = (Schematic, Vec<usize>, Vec<Message>);

fn new_texts(
    schematic: &Schematic,
    sheet: Option<&str>,
    new: &[(usize, &TextChange)],
) -> Result<New, ApiError> {
    let sheet = if let Some(name) = sheet {
        sheet_called(schematic, name)?
    } else {
        let first = schematic.sheets()?.into_iter().next();
        first.ok_or_else(|| ApiError::not_found("sheet", "of the schematic"))?
    };
    let on = schematic.on(&sheet);
    let items = on.items(&["KOT_SCH_SYMBOL", "KOT_SCH_TEXT", "KOT_SCH_TEXTBOX"])?;
    let mut free = beside(items.iter().filter_map(geometry::position));
    let mut made = Vec::new();
    for (_, change) in new {
        let says = change.text.as_deref().unwrap_or_default();
        let place = change.place.unwrap_or_else(|| {
            let place = free;
            free[1] = edit::below(place[1], says);
            place
        });
        let size = vector_nm([edit::GRID, edit::GRID]);
        let item = Message::new("schematic.types.SchematicText")
            .with("text.text", says)
            .with("text.position", vector_nm(place))
            .with("text.attributes.size", size)
            .with("text.attributes.visible", true)
            .with("text.attributes.horizontal_alignment", "HA_LEFT")
            .with("text.attributes.vertical_alignment", "VA_BOTTOM");
        made.push(item);
    }
    Ok((on, new.iter().map(|(i, _)| *i).collect(), made))
}
