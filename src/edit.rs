//! Changes boards and schematics that are not open in KiCad, many items at once, through [`ecad_edit`] (feature
//! `edit`). KiCad does not have to be installed.
//!
//! [`change_board`] turns the text of a `.kicad_pcb` file into that of the changed board. What no change is about stays as
//! it is, byte for byte, including what this crate does not read. [`BoardFile`] does the same to a file on disk, as an
//! [`ecad_edit::Target`]:
//!
//! ```no_run
//! use ecad_edit::{Options, Target, run};
//! use kicad_tools::edit::BoardFile;
//!
//! let mut file = BoardFile::new("main.kicad_pcb");
//! let read = file.read()?;
//! // Take as long as you like to plan on `read.board`.
//! let changes = Vec::new();
//! let report = run(&mut file, &read, changes, &Options::default(), |_, _| Vec::new());
//! # Ok::<(), kicad_tools::edit::EditError>(())
//! ```
//!
//! [`change_fields`] sets values and other fields of many parts of a `.kicad_sch` file in the same way, and
//! [`change_electrical`] the electrical properties of parts, pins and nets. [`change_texts`] adds, changes and removes texts of a
//! sheet, such as the directives of a circuit simulation.
//!
//! Zones are not filled again: only KiCad can do that. For what is open in KiCad, and for its own checks, use `live`.

pub(crate) mod editor;
pub(crate) mod electrical;
mod fields;
#[cfg(not(target_family = "wasm"))]
mod file;
mod footprint;
pub(crate) mod texts;
pub(crate) mod via;

use std::collections::HashMap;
use std::path::PathBuf;

#[cfg(not(target_family = "wasm"))]
use ecad_edit::file::ReplaceError;
use ecad_edit::{BoardIds, Change, ChangeError, ItemId, Snapshot};
use ecad_model::geometry::{Point, Shape};
use ecad_model::layer::{Layer, LayerSpan};
use ecad_model::{Board, Diagnostic};

pub use ecad_edit::fields::{FieldChange, FieldConflict, FieldsChanged};
#[cfg(not(target_family = "wasm"))]
pub use ecad_edit::file::Keep;
pub use electrical::{
    ElectricalChange, ElectricalChanged, ElectricalConflict, PropertyOwner, change_electrical,
    change_electrical_of,
};
pub use fields::{
    change_fields, change_fields_of, design_ids, exclude_from_simulation,
    exclude_from_simulation_of, sheet_id,
};
#[cfg(not(target_family = "wasm"))]
pub use file::{
    BoardFile, change_electrical_in_file, change_fields_in_file, change_fields_of_in_file,
    change_texts_in_file, exclude_from_simulation_in_file, exclude_from_simulation_of_in_file,
};
pub use texts::{SheetText, TextChange, TextConflict, TextsChanged, change_texts, read_texts};

use crate::Error;
use crate::json::Json;
use crate::library::LibraryError;
use crate::pcb::{ItemIds, StackupError};
use crate::sch::ProjectText;
use crate::sexpr::ParseError;
use editor::Editor;

/// Why a file was not changed. The file on disk is then as before.
#[derive(Debug)]
#[non_exhaustive]
pub enum EditError {
    /// The text cannot be read.
    Read(Error),
    /// The file at the path cannot be read or written.
    Io(PathBuf, std::io::Error),
    /// The file is not UTF-8, so it cannot be written again without loss.
    NotText(PathBuf),
    /// An editor of KiCad has the file open, or one that crashed left this lock file behind.
    Open {
        /// KiCad's lock file.
        lock: PathBuf,
    },
    /// Someone else changed the file meanwhile: read it again.
    Changed(PathBuf),
    /// The file is read-only.
    ReadOnly(PathBuf),
    /// Another edit is at work, or one was interrupted.
    Busy {
        /// The folder of that edit. Delete it when there is none.
        staging: PathBuf,
    },
    /// A change does not go with the board.
    Change(ChangeError),
    /// These changes, by their places in the list, cannot be made in a file, and why.
    Refused(Vec<(usize, String)>),
    /// The changed text does not read back as planned.
    NotAsPlanned,
    /// The stack-up cannot be changed.
    Stackup(StackupError),
    /// The file is of a version that has no place for the change, so the KiCad it is from could not open it any more.
    TooOld {
        /// The version of the file.
        version: u32,
        /// The first version that can hold the change.
        needed: u32,
    },
}

/// The first release of KiCad whose schematics have at least this version, from the 8th on. The versions are those of
/// `SEXPR_SCHEMATIC_FILE_VERSION` in its branches.
fn release_of(version: u32) -> u32 {
    match version {
        ..=20_231_120 => 8,
        20_231_121..=20_250_114 => 9,
        20_250_115..=20_260_306 => 10,
        _ => 11,
    }
}

/// How many refused changes an error names.
const NAMED: usize = 5;

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => e.fmt(f),
            Self::Io(path, e) => write!(f, "{}: {e}", path.display()),
            Self::NotText(path) => write!(f, "{} is not UTF-8", path.display()),
            Self::Open { lock } => write!(
                f,
                "the file is open in KiCad: close it first. When it is not, delete {}",
                lock.display()
            ),
            Self::Changed(path) => {
                write!(f, "{} changed meanwhile: read it again", path.display())
            }
            Self::ReadOnly(path) => write!(f, "{} is read-only", path.display()),
            Self::Busy { staging } => write!(
                f,
                "{} exists: another edit is at work, or one was interrupted. In that case delete it; the file and its \
                 backups are beside it",
                staging.display()
            ),
            Self::Change(e) => e.fmt(f),
            Self::Refused(refused) => {
                for (i, (_, why)) in refused.iter().take(NAMED).enumerate() {
                    let separator = if i > 0 { "; " } else { "" };
                    write!(f, "{separator}{why}")?;
                }
                match refused.len().checked_sub(NAMED) {
                    None | Some(0) => Ok(()),
                    Some(more) => write!(f, "; and {more} more"),
                }
            }
            Self::NotAsPlanned => {
                f.write_str("the changed file does not read back as planned; it is as before")
            }
            Self::Stackup(e) => e.fmt(f),
            Self::TooOld { version, needed } => write!(
                f,
                "the file is of version {version}, and this change needs {needed}: open and save it in KiCad {} or newer first",
                release_of(*needed)
            ),
        }
    }
}

impl std::error::Error for EditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(e) => Some(e),
            Self::Io(_, e) => Some(e),
            Self::Change(e) => Some(e),
            Self::Stackup(e) => Some(e),
            Self::NotText(_)
            | Self::Open { .. }
            | Self::Changed(_)
            | Self::ReadOnly(_)
            | Self::Busy { .. }
            | Self::Refused(_)
            | Self::TooOld { .. }
            | Self::NotAsPlanned => None,
        }
    }
}

impl From<Error> for EditError {
    fn from(e: Error) -> Self {
        Self::Read(e)
    }
}

impl From<ParseError> for EditError {
    fn from(e: ParseError) -> Self {
        Self::Read(e.into())
    }
}

impl From<ChangeError> for EditError {
    fn from(e: ChangeError) -> Self {
        Self::Change(e)
    }
}

impl From<StackupError> for EditError {
    fn from(e: StackupError) -> Self {
        Self::Stackup(e)
    }
}

#[cfg(not(target_family = "wasm"))]
impl From<ReplaceError> for EditError {
    fn from(e: ReplaceError) -> Self {
        match e {
            ReplaceError::Changed(path) => Self::Changed(path),
            ReplaceError::ReadOnly(path) => Self::ReadOnly(path),
            ReplaceError::Open { lock } => Self::Open { lock },
            ReplaceError::Busy { staging } => Self::Busy { staging },
            ReplaceError::Io { path, error } => Self::Io(path, error),
            e => Self::Io(PathBuf::new(), std::io::Error::other(e)),
        }
    }
}

/// Two edits of one place in the text.
impl From<LibraryError> for EditError {
    fn from(_: LibraryError) -> Self {
        Self::NotAsPlanned
    }
}

/// A changed board.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Changed {
    /// The text of the file.
    pub text: String,
    /// The ids of the new tracks and vias, in the order of the changes that add them.
    pub added: Vec<ItemId>,
    /// What to do or to know when the file is opened in KiCad.
    pub diagnostics: Vec<Diagnostic>,
}

/// Reads the text of a `.kicad_pcb` for changing it: with KiCad's ids of what can be changed, and with its rules.
///
/// `project` and `rules` are the texts of the `.kicad_pro` and `.kicad_dru` files, which hold the net classes and the custom rules.
/// [`design_rules`](crate::design_rules) tells what of them is not used.
///
/// The ids stay with their items when KiCad saves the board. What is locked, itself or by its group, has none, and neither has
/// what shares its id with another item.
///
/// # Errors
/// As [`read_board`](crate::read_board()).
pub fn read_board(
    file_name: &str,
    text: &str,
    project: Option<&str>,
    rules: Option<&str>,
) -> Result<Snapshot, Error> {
    read(file_name, text, project, rules).map(|(snapshot, _)| snapshot)
}

/// [`read_board`], and what of the rules is not used.
fn read(
    file_name: &str,
    text: &str,
    project: Option<&str>,
    custom: Option<&str>,
) -> Result<(Snapshot, Vec<Diagnostic>), Error> {
    let json = project.and_then(Json::parse);
    let of_project = ProjectText {
        variables: crate::project::text_variables(json.as_ref()),
        ..ProjectText::default()
    };
    let read = crate::pcb::read_board_and_ids(file_name, text, &of_project, json.as_ref(), custom)?;
    let (design, ids) = read;
    let (rules, diagnostics) = crate::design_rules(project, Some(text), custom);
    let board = design.board.unwrap_or_default();
    Ok((Snapshot::new(board, board_ids(ids), rules), diagnostics))
}

/// KiCad's ids for a snapshot. Two items with one id cannot be told apart, so they have none.
pub(crate) fn board_ids(ids: ItemIds) -> BoardIds {
    let mut out = BoardIds {
        components: ids.components,
        tracks: ids.tracks,
        vias: ids.vias,
        stable: true,
    };
    let mut seen: HashMap<String, usize> = HashMap::new();
    let lists = [&out.components, &out.tracks, &out.vias];
    for id in lists.into_iter().flatten().flatten() {
        *seen.entry(id.clone()).or_default() += 1;
    }
    let lists = [&mut out.components, &mut out.tracks, &mut out.vias];
    for id in lists.into_iter().flatten() {
        id.take_if(|id| seen.get(id.as_str()).is_some_and(|count| *count > 1));
    }
    out
}

fn by_id(ids: &[Option<ItemId>]) -> HashMap<&ItemId, usize> {
    ids.iter()
        .enumerate()
        .filter_map(|(i, id)| Some((id.as_ref()?, i)))
        .collect()
}

/// Content ignores ids. Between the merge and the write an item can be locked,
/// deleted, or replaced by another item carrying its id. Check only ids we use.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn any_gone(changes: &[Change], was: &Snapshot, now: &Snapshot) -> bool {
    use std::cell::LazyCell;

    fn changed<'a>(
        before: &'a [Option<ItemId>],
        after: &'a [Option<ItemId>],
        same: impl Fn(usize, usize) -> bool + 'a,
    ) -> impl Fn(&ItemId) -> bool + 'a {
        let indices = LazyCell::new(move || (by_id(before), by_id(after)));
        move |id| match (indices.0.get(id), indices.1.get(id)) {
            (Some(&i), Some(&j)) => !same(i, j),
            (None, None) => false, // An invalid request is still an error of the writer.
            _ => true,
        }
    }

    // Saving can reorder both the items and the net table.
    let (old, new) = (&was.board, &now.board);
    let same_net = |a: Option<usize>, b: Option<usize>| {
        a.and_then(|i| old.nets.get(i)) == b.and_then(|j| new.nets.get(j))
    };
    let track = changed(&was.ids.tracks, &now.ids.tracks, |i, j| {
        let (Some(a), Some(b)) = (old.tracks.get(i), new.tracks.get(j)) else {
            return false;
        };
        a.layer == b.layer && a.width == b.width && a.shape == b.shape && same_net(a.net, b.net)
    });
    let via = changed(&was.ids.vias, &now.ids.vias, |i, j| {
        let (Some(a), Some(b)) = (old.vias.get(i), new.vias.get(j)) else {
            return false;
        };
        a.position == b.position
            && a.diameter == b.diameter
            && a.drill == b.drill
            && a.span == b.span
            && a.mask == b.mask
            && a.protection == b.protection
            && a.layer_diameters == b.layer_diameters
            && same_net(a.net, b.net)
    });
    let part = changed(&was.ids.components, &now.ids.components, |i, j| {
        old.components.get(i) == new.components.get(j)
    });
    changes.iter().any(|change| match change {
        Change::RemoveTrack { id } => track(id),
        Change::RemoveVia { id } => via(id),
        Change::MoveComponent { id, .. } => part(id),
        Change::AddTrack { .. } | Change::AddVia { .. } => false,
    })
}

/// The layers of a via from the top down, as KiCad has them.
pub(crate) fn downwards(span: LayerSpan) -> LayerSpan {
    let depth = |layer: Layer| match layer {
        Layer::TOP_COPPER => 0,
        Layer::Copper(n) => usize::from(n),
        _ => usize::MAX,
    };
    if depth(span.from) <= depth(span.to) {
        return span;
    }
    LayerSpan {
        from: span.to,
        to: span.from,
    }
}

/// Makes `changes` in the text of a `.kicad_pcb` file. `board` is what [`read_board`] gave for the same text, and the changes name
/// its items.
///
/// ```
/// use ecad_edit::Change;
/// use kicad_tools::edit::{change_board, read_board};
///
/// let path = "docs/samples/sensor-module.kicad_pcb";
/// let text = std::fs::read_to_string(path)?;
/// let read = read_board(path, &text, None, None)?;
/// let part = read.board.components.iter().position(|c| c.designator == "C1").ok_or("no C1")?;
/// let id = read.ids.components[part].clone().ok_or("C1 is locked")?;
/// let position = read.board.components[part].position;
/// let turn = Change::MoveComponent { id, position, rotation: 90.0 };
/// let changed = change_board(&text, &read, &[turn])?;
/// let board = kicad_tools::read_board(path, &changed.text)?.board.ok_or("no board")?;
/// assert_eq!(board.components[part].rotation, 90.0);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Nothing checks here whether new copper fits: use [`ecad_edit::merge()`] or [`ecad_edit::run`].
///
/// # Errors
/// When the text is not that of the board, or a change cannot be made in it. All changes are made, or none.
pub fn change_board(
    text: &str,
    board: &Snapshot,
    changes: &[Change],
) -> Result<Changed, EditError> {
    let mut changed = Editor::new(text)?.change(board, changes)?;
    let (written, _) = read("", &changed.text, None, None)?;
    as_planned(board, changes, &written, &changed.added)?;
    let told = via::differences(changes, &written, &changed.added);
    changed.diagnostics.extend(told);
    Ok(changed)
}

/// Whether two shapes of copper are the same, but for the rounding of an arc.
fn near(a: &Shape, b: &Shape) -> bool {
    let kinds = matches!(a, Shape::Arc { .. }) == matches!(b, Shape::Arc { .. });
    let along =
        |a: [Point; 3], b: [Point; 3]| std::iter::zip(a, b).all(|(a, b)| a.distance(b) < ROUNDING);
    kinds
        && a.start_mid_end()
            .zip(b.start_mid_end())
            .is_some_and(|(a, [start, mid, end])| {
                along(a, [start, mid, end]) || along(a, [end, mid, start])
            })
}

/// How far a place may be off after a turn, in nanometres.
const ROUNDING: f64 = 10.0;

/// Whether a text that was written holds what was planned. `added` are the ids of the new copper in it.
fn as_planned(
    before: &Snapshot,
    changes: &[Change],
    written: &Snapshot,
    added: &[ItemId],
) -> Result<(), EditError> {
    let planned = before.with(changes)?;
    let (w, p) = (&written.board, &planned.board);
    let count = |b: &Board| {
        let copper = [b.tracks.len(), b.vias.len(), b.pads.len()];
        (copper, b.components.len(), b.zones.len(), b.texts.len())
    };
    let close = |a: Point, b: Point| a.distance(b) < ROUNDING;
    // A centred pad can stay in place even when the writer misses its turn.
    // The file holds angles to six decimal places, on either side of zero.
    let aligned = |a: f64, b: f64| {
        let delta = (a - b).rem_euclid(360.0);
        delta.min(360.0 - delta) < 1e-6
    };
    let mut parts = std::iter::zip(&w.components, &p.components);
    let mut pads = std::iter::zip(&w.pads, &p.pads);
    let mut texts = std::iter::zip(&w.texts, &p.texts);
    let mut zones = std::iter::zip(&w.zones, &p.zones);
    let placed = count(w) == count(p)
        && parts.all(|(a, b)| close(a.position, b.position) && aligned(a.rotation, b.rotation))
        && pads.all(|(a, b)| close(a.position, b.position) && aligned(a.rotation, b.rotation))
        && texts.all(|(a, b)| close(a.text.position, b.text.position))
        && zones.all(|(a, b)| close(a.outline.start, b.outline.start));

    let (tracks, vias) = (by_id(&written.ids.tracks), by_id(&written.ids.vias));
    let net = |net: Option<usize>| Some(w.nets.get(net?)?.name.as_str());
    let new = |c: &&Change| matches!(c, Change::AddTrack { .. } | Change::AddVia { .. });
    let mut new = changes.iter().filter(new).zip(added);
    let made = new.all(|(change, id)| match change {
        Change::AddTrack {
            layer,
            width,
            shape,
            net: name,
        } => {
            let track = tracks.get(id).and_then(|i| w.tracks.get(*i));
            track.is_some_and(|t| {
                (t.layer, t.width, net(t.net)) == (*layer, *width, name.as_deref())
                    && near(&t.shape, shape)
            })
        }
        Change::AddVia {
            position,
            diameter,
            drill,
            span,
            net: name,
            ..
        } => {
            let via = vias.get(id).and_then(|i| w.vias.get(*i));
            via.is_some_and(|v| {
                (v.position, v.diameter, v.drill) == (*position, *diameter, *drill)
                    && (v.span, net(v.net)) == (downwards(*span), name.as_deref())
            })
        }
        _ => true,
    });
    if placed && made {
        Ok(())
    } else {
        Err(EditError::NotAsPlanned)
    }
}
