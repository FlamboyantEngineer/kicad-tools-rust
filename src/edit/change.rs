//! What a change of the fields of a schematic is, and what came of it.

use ecad_model::Diagnostic;

/// A new text for one field of one part.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FieldChange {
    /// The designator, such as `R1`, or the part's own id: KiCad's `uuid`.
    pub part: String,
    /// The name of the field, such as `Value`, `Footprint` or `MPN`, in any case. A field that the part does not have
    /// is added, hidden.
    pub field: String,
    /// The text it had when the change was planned. With another one the field was changed meanwhile and stays.
    /// `None` changes it in any case.
    pub was: Option<String>,
    /// The new text.
    pub text: String,
}

/// Why a field stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldConflict {
    /// The sheet has no such part.
    NoPart,
    /// Several parts have this designator; holds their ids.
    SeveralParts(Vec<String>),
    /// The field has another text by now, or none.
    Changed {
        /// The text, as the file has it.
        now: Option<String>,
    },
    /// The field cannot be changed: a designator.
    Fixed,
}

/// A sheet with changed fields.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FieldsChanged {
    /// The text of the file.
    pub text: String,
    /// The changes that were made, by their places in the list.
    pub changed: Vec<usize>,
    /// Those of them that gave the part a new field.
    pub added: Vec<usize>,
    /// The changes with nothing to do: the field has this text already.
    pub already: Vec<usize>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, FieldConflict)>,
    /// What to know about the changes that were made.
    pub diagnostics: Vec<Diagnostic>,
    /// Where [`change_fields_in_file`](super::change_fields_in_file) kept the file as the user left it. `None` when
    /// nothing was written or kept.
    pub backup: Option<std::path::PathBuf>,
}
