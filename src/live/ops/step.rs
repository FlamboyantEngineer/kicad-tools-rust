//! How operations change a document, and what they look at first.

use super::super::proto::Message;
use super::super::{ApiError, Client, Document, LibraryType, Schematic, Sheet, nm, to_mm};
use super::invalid;

/// How an operation changes the open document.
#[derive(Debug, Clone, Copy, Default)]
pub struct Step<'a> {
    /// The name of the undo step. Without one the operation has its own.
    pub title: Option<&'a str>,
    /// Works everything out and reports it, and leaves the document as it is.
    pub dry_run: bool,
}

impl Step<'_> {
    /// Makes the changes of `change` one undo step, or takes them back in a dry run.
    pub(in crate::live) fn make<T>(
        &self,
        document: &Document,
        title: &str,
        change: impl FnOnce() -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        if self.dry_run {
            return tried(document, change);
        }
        document.commit(self.title.unwrap_or(title), |_| change())
    }

    /// [`Step::make`] for a change that sends all it changes through [`Step::create`], [`Step::delete`] and
    /// [`Step::update`]. They send nothing in a dry run, so that there is no step to take back.
    pub(in crate::live) fn send<T>(
        &self,
        document: &Document,
        title: &str,
        change: impl FnOnce() -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        if self.dry_run {
            return change();
        }
        self.make(document, title, change)
    }

    /// Adds items inside [`Step::send`]. In a dry run they stay without the id that KiCad gives.
    pub(in crate::live) fn create(
        &self,
        document: &Document,
        items: &[Message],
    ) -> Result<Vec<Message>, ApiError> {
        if self.dry_run {
            return Ok(items.to_vec());
        }
        document.create(items)
    }

    /// Deletes items inside [`Step::send`].
    #[cfg(feature = "live-tools")]
    pub(in crate::live) fn delete(
        &self,
        document: &Document,
        ids: &[&str],
    ) -> Result<(), ApiError> {
        if self.dry_run {
            return Ok(());
        }
        document.delete(ids)
    }

    /// Changes items inside [`Step::make`] or [`Step::send`]. A dry run sends nothing: when a change of a
    /// footprint in a group is dropped, KiCad 11.0.0-rc1 crashes at the next save.
    pub(in crate::live) fn update(
        &self,
        document: &Document,
        items: Vec<Message>,
    ) -> Result<Vec<Message>, ApiError> {
        if self.dry_run {
            return Ok(items);
        }
        document.update(&items)
    }
}

/// Makes changes to see what KiCad makes of them, and takes them back. When KiCad refuses that, they are
/// on the document, and the error says so.
pub(in crate::live) fn tried<T>(
    document: &Document,
    change: impl FnOnce() -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let mut seen = None;
    let dropped = document.commit("Look", |_| {
        seen = Some(change()?);
        // An error is what makes `commit` take the changes back.
        Err::<(), _>(invalid(
            "changes made only to look at them could not be taken back",
        ))
    });
    match (seen, dropped) {
        (_, Err(open @ ApiError::StepOpen { .. })) | (None, Err(open)) => Err(open),
        (Some(seen), _) => Ok(seen),
        (None, Ok(())) => Err(invalid("KiCad made nothing to look at")),
    }
}

/// `Device:R` as its two parts.
pub(in crate::live) fn library_id(id: &str) -> Result<(&str, &str), ApiError> {
    let parts = id
        .split_once(':')
        .filter(|(l, n)| !l.is_empty() && !n.is_empty());
    parts.ok_or_else(|| invalid(format!("{id} names no library: write it like Device:R")))
}

/// Has a KiCad without a window load its libraries; asking again is cheap. An editor loads them
/// itself and refuses. What is missing afterwards shows in the command that needs it.
pub(in crate::live) fn load_libraries(client: &Client, kind: LibraryType) {
    // Told by the command that needs the library, see above.
    let _ = client.load_libraries(&[kind]);
}

/// The farthest a place can be from the origin and the longest a length can be, in nanometres (KT-LIMIT-3).
const FARTHEST: i64 = 2_147_483_637;

/// Millimetres as nanometres, when `what` can be that long.
pub(in crate::live) fn nanometres(what: &str, mm: f64) -> Result<i64, ApiError> {
    let length = nm(mm);
    if mm.is_finite() && length.unsigned_abs() <= FARTHEST.unsigned_abs() {
        return Ok(length);
    }
    Err(invalid(format!(
        "{what} is {mm}: lengths are millimetres, at most 2147"
    )))
}

/// A place that was worked out, when a document reaches that far.
pub(in crate::live) fn on_document(what: &str, place: [i64; 2]) -> Result<[i64; 2], ApiError> {
    for value in place {
        nanometres(what, to_mm(value))?;
    }
    Ok(place)
}

/// A place as an error shows it, in millimetres.
pub(super) fn shown(place: [i64; 2]) -> String {
    let [x, y] = place.map(to_mm);
    format!("[{x:?},{y:?}]")
}

/// The sheet with this path of identifiers or of names, or this name.
pub(in crate::live) fn sheet(schematic: &Schematic, name: &str) -> Result<Sheet, ApiError> {
    let sheets = schematic.sheets()?;
    let wanted = name.trim_end_matches('/');
    let root = name == "/";
    let mut found = sheets.iter().filter(|s| {
        s.path == name
            || s.names.trim_end_matches('/') == wanted && (root || !wanted.is_empty())
            || s.name == name
    });
    match (found.next(), found.next()) {
        (Some(sheet), None) => Ok(sheet.clone()),
        (Some(_), Some(_)) => Err(invalid(format!(
            "more than one sheet is named {name}: give its path"
        ))),
        (None, _) => {
            let known = sheets.iter().map(|s| s.names.clone());
            Err(ApiError::NotFound {
                what: "sheet",
                name: name.to_owned(),
                known: known.collect(),
            })
        }
    }
}

/// A place or size in nanometres as KiCad's message.
pub(in crate::live) fn vector_nm([x, y]: [i64; 2]) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", x)
        .with("y_nm", y)
}
