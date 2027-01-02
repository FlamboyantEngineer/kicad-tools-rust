//! Files on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ecad_edit::file::{Keep, ReplaceError, backup_of, replace};
use ecad_edit::{Access, Applied, ApplyError, Change, Snapshot, Target};
use ecad_model::Diagnostic;
use ecad_model::stackup::Stackup;

use super::editor::Editor;
use super::via::differences;
use super::{
    EditError, ElectricalChange, ElectricalChanged, FieldChange, FieldsChanged, TextChange,
    TextsChanged, any_gone, as_planned, change_electrical, change_fields_of, change_texts,
    exclude_from_simulation_of, read,
};
use crate::files::{lock_file, schematic_lock};
use crate::pcb::{StackupChanged, change_stackup};

/// A `.kicad_pcb` file that no KiCad has open, as a [`Target`] for bursts of changes. For a board that is open, use
/// `live::BurstBoard`.
///
/// The net classes and rules come from the `.kicad_pro` and `.kicad_dru` files of the same name beside it. A board with KiCad's lock
/// file beside it is read but not written.
///
/// It remembers the board it read or wrote last, and does not read it again while the files are the same.
#[derive(Debug, Clone)]
pub struct BoardFile {
    path: PathBuf,
    keep: Keep,
    known: Option<Arc<Known>>,
}

/// The texts of a board and of what its rules are in.
#[derive(Debug, Clone, PartialEq)]
struct Texts {
    board: String,
    project: Option<String>,
    rules: Option<String>,
}

/// A board that was read from these texts.
struct Known {
    texts: Texts,
    snapshot: Snapshot,
    /// What of the rules was not used.
    diagnostics: Vec<Diagnostic>,
    /// Whether a [`BoardFile`] wrote it.
    written: bool,
}

impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = f.debug_struct("Known");
        out.field("length", &self.texts.board.len())
            .finish_non_exhaustive()
    }
}

/// The text of a file. What is not UTF-8 would be lost when it is written again.
fn text_of(path: &Path) -> Result<String, EditError> {
    let bytes = fs::read(path).map_err(|e| EditError::Io(path.to_owned(), e))?;
    String::from_utf8(bytes).map_err(|_| EditError::NotText(path.to_owned()))
}

/// The text of a file that is read only, or `None` when there is none.
fn text_if_there(path: &Path) -> std::io::Result<Option<String>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

impl BoardFile {
    /// The board in the file at `path`. The version of the user is kept beside it ([`Keep::Beside`]).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            keep: Keep::default(),
            known: None,
        }
    }

    /// The same file with another choice about backups.
    #[must_use]
    pub fn keeping(self, keep: Keep) -> Self {
        Self { keep, ..self }
    }

    /// Where the file is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the file is kept as it was before the bursts, or will be with the next one. `None` with
    /// [`Keep::Nothing`]. This looks at the files on disk.
    pub fn backup(&self) -> Option<PathBuf> {
        match self.keep {
            Keep::Beside => Some(backup_of(&self.path)),
            _ => None,
        }
    }

    /// Gives the board another stack-up, as [`change_stackup`]. `expected` is the one that `new` was made from.
    ///
    /// # Errors
    /// As [`change_stackup`], or when the file cannot be read or written, is open in KiCad, or its stack-up is no
    /// longer `expected`.
    pub fn change_stackup(
        &mut self,
        expected: &Stackup,
        new: &Stackup,
    ) -> Result<StackupChanged, EditError> {
        let now = self.current()?;
        if now.snapshot.board.stack() != *expected {
            return Err(EditError::Changed(self.path.clone()));
        }
        let changed = change_stackup(&self.name(), &now.texts.board, new)?;
        let written = self.parse(Texts {
            board: changed.text.clone(),
            ..now.texts.clone()
        })?;
        self.write(&now, written)?;
        Ok(changed)
    }

    /// The board that is in the file now.
    fn current(&mut self) -> Result<Arc<Known>, EditError> {
        let beside = |ending: &str| {
            let path = self.path.with_extension(ending);
            text_if_there(&path).map_err(|e| EditError::Io(path, e))
        };
        let texts = Texts {
            board: text_of(&self.path)?,
            project: beside("kicad_pro")?,
            rules: beside("kicad_dru")?,
        };
        if let Some(known) = self.known.as_ref().filter(|k| k.texts == texts) {
            return Ok(Arc::clone(known));
        }
        let known = Arc::new(self.parse(texts)?);
        self.known = Some(Arc::clone(&known));
        Ok(known)
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn parse(&self, texts: Texts) -> Result<Known, EditError> {
        let (project, rules) = (texts.project.as_deref(), texts.rules.as_deref());
        let (snapshot, diagnostics) = read(&self.name(), &texts.board, project, rules)?;
        Ok(Known {
            texts,
            snapshot,
            diagnostics,
            written: false,
        })
    }

    fn write(&mut self, now: &Known, mut new: Known) -> Result<(), EditError> {
        let (old, text) = (now.texts.board.as_bytes(), new.texts.board.as_bytes());
        let lock = |path: &Path| Some(lock_file(path));
        replace(&self.path, old, text, self.keep, lock)?;
        new.written = true;
        self.known = Some(Arc::new(new));
        Ok(())
    }
}

/// [`change_fields`](super::change_fields) on a `.kicad_sch` file that no KiCad has open. `keep` says what happens to the version that the
/// user left. Nothing is written when no field changes. Someone who saves at the same moment loses nothing: the changes are then
/// made in the new file.
///
/// # Errors
/// As [`change_fields`](super::change_fields), or when the file cannot be read or written, or is open in KiCad, also as a sheet of a project
/// ([`schematic_lock`]).
pub fn change_fields_in_file(
    path: &Path,
    changes: &[FieldChange],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    change_fields_of_in_file(path, changes, &[], keep)
}

/// [`change_fields_of`] on a file, as [`change_fields_in_file`].
///
/// # Errors
/// As [`change_fields_in_file`].
pub fn change_fields_of_in_file(
    path: &Path,
    changes: &[FieldChange],
    designs: &[String],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    rewrite_fields(path, keep, |text| change_fields_of(text, changes, designs))
}

fn rewrite_fields(
    path: &Path,
    keep: Keep,
    make: impl Fn(&str) -> Result<FieldsChanged, EditError>,
) -> Result<FieldsChanged, EditError> {
    let (mut result, backup) = rewrite(path, keep, make, |made| {
        (!made.changed.is_empty()).then_some(&made.bytes)
    })?;
    result.backup = backup;
    Ok(result)
}

/// [`change_electrical`] on a `.kicad_sch` or `.kicad_sym` file that no KiCad has open, with `keep` and conflicts as in
/// [`change_fields_in_file`]. A library that is open in KiCad's symbol editor has no lock file: save and close it first.
///
/// # Errors
/// As [`change_electrical`] and [`change_fields_in_file`].
pub fn change_electrical_in_file(
    path: &Path,
    changes: &[ElectricalChange],
    keep: Keep,
) -> Result<ElectricalChanged, EditError> {
    let make = |text: &str| change_electrical(text, changes);
    let (mut result, backup) = rewrite(path, keep, make, |made| {
        (!made.changed.is_empty()).then_some(made.text.as_bytes())
    })?;
    result.backup = backup;
    Ok(result)
}

/// [`super::exclude_from_simulation`] on a `.kicad_sch` file that no KiCad has open, with `keep` and conflicts as in
/// [`change_fields_in_file`].
///
/// # Errors
/// As [`super::exclude_from_simulation`] and [`change_fields_in_file`].
pub fn exclude_from_simulation_in_file(
    path: &Path,
    changes: &[(String, bool)],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    exclude_from_simulation_of_in_file(path, changes, &[], keep)
}

/// [`exclude_from_simulation_of`] on a file, as [`exclude_from_simulation_in_file`].
///
/// # Errors
/// As [`exclude_from_simulation_in_file`].
pub fn exclude_from_simulation_of_in_file(
    path: &Path,
    changes: &[(String, bool)],
    designs: &[String],
    keep: Keep,
) -> Result<FieldsChanged, EditError> {
    rewrite_fields(path, keep, |text| {
        exclude_from_simulation_of(text, changes, designs)
    })
}

/// [`change_texts`] on a `.kicad_sch` file that no KiCad has open, with `keep` and conflicts as in [`change_fields_in_file`].
///
/// # Errors
/// As [`change_texts`] and [`change_fields_in_file`].
pub fn change_texts_in_file(
    path: &Path,
    changes: &[TextChange],
    keep: Keep,
) -> Result<TextsChanged, EditError> {
    let make = |text: &str| change_texts(text, changes);
    let (mut result, backup) = rewrite(path, keep, make, |made| {
        (!made.changed.is_empty()).then_some(made.text.as_bytes())
    })?;
    result.backup = backup;
    Ok(result)
}

/// Writes what `make` makes of the text of the schematic or library at `path`. `bytes` are those to write, if any.
fn rewrite<T>(
    path: &Path,
    keep: Keep,
    make: impl Fn(&str) -> Result<T, EditError>,
    bytes: impl Fn(&T) -> Option<&[u8]>,
) -> Result<(T, Option<PathBuf>), EditError> {
    let mut tries = 0;
    loop {
        let text = text_of(path)?;
        let made = make(&text)?;
        let Some(new) = bytes(&made) else {
            return Ok((made, None));
        };
        tries += 1;
        let is_library = path.extension().is_some_and(|e| e == "kicad_sym");
        let lock = |path: &Path| {
            // An open schematic does not keep its libraries open.
            let lock = if is_library {
                lock_file
            } else {
                schematic_lock
            };
            Some(lock(path))
        };
        match replace(path, text.as_bytes(), new, keep, lock) {
            Ok(backup) => return Ok((made, backup)),
            Err(ReplaceError::Changed(_)) if tries < TRIES => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// How many times a file may change between reading and writing.
const TRIES: usize = 5;

impl Target for BoardFile {
    type Error = EditError;

    /// Nothing: a file has no undo, no check and no zones that fill themselves.
    fn access(&self) -> Access {
        Access::default()
    }

    fn read(&mut self) -> Result<Snapshot, EditError> {
        Ok(self.current()?.snapshot.clone())
    }

    fn apply(
        &mut self,
        _title: &str,
        expected: &Snapshot,
        changes: &[Change],
    ) -> Result<Applied, ApplyError<EditError>> {
        let now = self.current()?;
        let same = now.snapshot == *expected || now.snapshot.content() == expected.content();
        if !same || any_gone(changes, expected, &now.snapshot) {
            return Err(ApplyError::Changed);
        }
        let mut changed = Editor::new(&now.texts.board)?.change(&now.snapshot, changes)?;
        let written = self.parse(Texts {
            board: changed.text,
            ..now.texts.clone()
        })?;
        as_planned(&now.snapshot, changes, &written.snapshot, &changed.added)?;
        let told = differences(changes, &written.snapshot, &changed.added);
        changed.diagnostics.extend(told);
        match self.write(&now, written) {
            Err(EditError::Changed(_)) => return Err(ApplyError::Changed),
            done => done?,
        }
        changed.diagnostics.extend(now.diagnostics.iter().cloned());
        Ok(Applied {
            added: changed.added,
            diagnostics: changed.diagnostics,
        })
    }

    /// The changes that a board file cannot hold, with the designator of the part or the net and place of the copper.
    /// None when the board cannot be read: [`apply`](Target::apply) tells that.
    fn unsupported(&mut self, board: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let known = self.known.clone().or_else(|| self.current().ok());
        let editor = known.as_ref().map(|k| Editor::new(&k.texts.board));
        let Some(Ok(editor)) = editor else {
            return Vec::new();
        };
        editor.refused(board, changes)
    }

    fn written(&mut self) -> Option<Snapshot> {
        let known = self.known.as_ref().filter(|k| k.written);
        known.map(|k| k.snapshot.clone())
    }
}
