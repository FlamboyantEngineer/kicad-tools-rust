//! A `.pretty` folder: one library with a file for each footprint.

use std::borrow::Cow;
use std::collections::BTreeSet;

use ecad_model::board::{Board, Component};
use ecad_model::{Design, Diagnostic, SourceFormat};

use crate::files::{FileKind, file_name, stem};
use crate::sexpr::root_lists;
use crate::write::{self, FootprintOptions};

use super::{LibraryError, LibraryKind, base_name, check_name, update_footprint};

/// Reads the footprints of a `.pretty` folder as one library. `files` gives the path and content of each
/// file, in the order wanted; those that are no `.kicad_mod` are passed over.
///
/// A footprint is named after its file, as KiCad does, whatever name is written inside. A file that does
/// not read is left out, with the diagnostic `kicad.lib.unreadable-footprint`.
///
/// ```
/// use kicad_tools::library::read_footprint_folder;
///
/// let files = [
///     ("Parts.pretty/R_0603.kicad_mod", r#"(footprint "Copy of R")"#),
///     ("Parts.pretty/Damaged.kicad_mod", "(footprint"),
/// ];
/// let library = read_footprint_folder("Parts.pretty", files);
/// assert_eq!(library.footprints.len(), 1);
/// assert_eq!(library.footprints[0].components[0].footprint, "R_0603");
/// assert_eq!(library.diagnostics.len(), 1);
/// ```
pub fn read_footprint_folder<N: AsRef<str>, T: AsRef<[u8]>>(
    name: &str,
    files: impl IntoIterator<Item = (N, T)>,
) -> Design {
    let mut out = Design::new(SourceFormat::KiCad, name);
    for (path, content) in files {
        let path = path.as_ref();
        if FileKind::of(path) != Some(FileKind::Footprint) {
            continue;
        }
        let read = std::str::from_utf8(content.as_ref()).map_err(|e| e.to_string());
        let read = read.and_then(|text| {
            crate::read_footprints(file_name(path), text).map_err(|e| e.to_string())
        });
        match read {
            Ok(mut read) => {
                // A file with several, which KiCad does not write here, has no name for each.
                if let [one] = read.footprints.as_mut_slice() {
                    set_name(one, stem(path));
                }
                out.footprints.append(&mut read.footprints);
                out.diagnostics.append(&mut read.diagnostics);
            }
            Err(why) => out.diagnostics.push(Diagnostic::error(
                "kicad.lib.unreadable-footprint",
                format!("{}: {why}", file_name(path)),
            )),
        }
    }
    out
}

fn set_name(board: &mut Board, name: &str) {
    if let Some(component) = board.components.first_mut() {
        name.clone_into(&mut component.footprint);
    }
}

/// What a list of footprints says of one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FootprintSummary {
    /// The name written inside. KiCad goes by the name of the file.
    pub name: String,
    /// One line on what it is, empty when the file has none.
    pub description: String,
    /// How many different numbers its pads have: thermal vias and split pads share one.
    pub contacts: usize,
}

/// Reads what a list says of the footprint in the `.kicad_mod` file `text`, without decoding the 3D models and
/// other files embedded in it, which are most of the work of [`read_footprint`](crate::read_footprint).
///
/// ```
/// use kicad_tools::library::footprint_summary;
///
/// let text = r#"(footprint "R" (descr "Resistor") (pad "1" smd rect (size 1 1)) (pad "1" smd rect (size 2 1)))"#;
/// let found = footprint_summary(text)?;
/// assert_eq!((found.description.as_str(), found.contacts), ("Resistor", 1));
/// # Ok::<(), kicad_tools::Error>(())
/// ```
///
/// # Errors
/// When `text` is not one footprint.
pub fn footprint_summary(text: &str) -> Result<FootprintSummary, crate::Error> {
    let read = crate::read_footprint("", &without_embedded(text))?;
    let Some(board) = read.footprints.first() else {
        return Ok(FootprintSummary::default());
    };
    let component = board.components.first();
    let numbers = board.pads.iter().map(|p| p.number.as_str());
    let numbers: BTreeSet<&str> = numbers.filter(|n| !n.is_empty()).collect();
    Ok(FootprintSummary {
        name: component.map_or("", base_name).to_owned(),
        description: component.map_or("", Component::description).to_owned(),
        contacts: numbers.len(),
    })
}

/// `text` without the files embedded in it. One that does not parse stays, for the reader to refuse.
fn without_embedded(text: &str) -> Cow<'_, str> {
    let root = root_lists(text).ok();
    let lists = root.iter().flat_map(|root| &root.lists);
    let embedded = lists.filter(|(_, n)| n.is("embedded_files"));
    let mut out = Cow::Borrowed(text);
    // From the end, so that the places before stay as they are.
    for (range, _) in embedded.collect::<Vec<_>>().into_iter().rev() {
        out.to_mut().replace_range(range.clone(), "");
    }
    out
}

/// The names of the files in a `.pretty` folder, from which it is told what a change does to them. It does
/// not touch the files.
///
/// ```
/// use kicad_tools::library::FootprintFolder;
/// use kicad_tools::write::FootprintOptions;
///
/// let path = "docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
/// let text = std::fs::read_to_string(path)?;
/// let mut board = kicad_tools::read_footprint(path, &text)?.footprints.remove(0);
/// let folder = FootprintFolder::new(["QFN-16-1EP_3x3mm_P0.5mm.kicad_mod"]);
///
/// board.components[0].footprint = "QFN-16".into();
/// let change = folder.update("QFN-16-1EP_3x3mm_P0.5mm", &text, &board)?;
/// let files: Vec<_> = change.files.iter().map(|(name, text)| (name.as_str(), text.is_some())).collect();
/// assert_eq!(files, [("QFN-16.kicad_mod", true), ("QFN-16-1EP_3x3mm_P0.5mm.kicad_mod", false)]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FootprintFolder {
    files: Vec<String>,
}

/// What a change does to the files of a [`FootprintFolder`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FolderChange {
    /// The files to write and, with `None`, to delete, in the order to do it in: so that no footprint is
    /// gone when the second step fails, except where a name changes in case alone, which is one file on some
    /// systems.
    pub files: Vec<(String, Option<String>)>,
    /// The footprint as the new file reads. `None` when it was removed.
    pub footprint: Option<Board>,
    /// What the file does not hold of what was given. The codes are in `specs/LIMITS.md`.
    pub diagnostics: Vec<Diagnostic>,
}

impl FootprintFolder {
    /// A folder with files of these names. Others than `.kicad_mod` may be among them.
    pub fn new<N: Into<String>>(names: impl IntoIterator<Item = N>) -> Self {
        let names = names.into_iter().map(Into::into);
        let files = names.filter(|n: &String| FileKind::of(n) == Some(FileKind::Footprint));
        Self {
            files: files.collect(),
        }
    }

    /// The names of the footprints, in the order of the files.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|f| stem(f))
    }

    /// The file of a footprint. Where there is none of that name to the letter, one that differs in case.
    pub fn file_of(&self, name: &str) -> Option<&str> {
        let find = |same: &dyn Fn(&str) -> bool| self.files.iter().find(|f| same(stem(f)));
        let found = find(&|n| n == name).or_else(|| find(&|n| n.eq_ignore_ascii_case(name)));
        found.map(String::as_str)
    }

    /// Adds the component of `board`, or with `replace` puts it in the place of the footprint of its
    /// name.
    ///
    /// # Errors
    /// When its name is taken and `replace` is not set, is empty or cannot be a file name, or KiCad has no
    /// form for the footprint.
    pub fn put(
        &self,
        board: &Board,
        options: &FootprintOptions,
        replace: bool,
    ) -> Result<FolderChange, LibraryError> {
        let name = name_of(board)?;
        let old = self.file_of(name);
        if old.is_some() && !replace {
            return Err(LibraryError::Exists(name.to_owned()));
        }
        let written = write::footprint(board, options)
            .map_err(|e| LibraryError::Unsupported(e.to_string()))?;
        let read = crate::read_footprint("", &written.text);
        let footprint = read.ok().and_then(|mut design| design.footprints.pop());
        Ok(FolderChange {
            files: moved(old, name, written.text),
            footprint,
            diagnostics: written.diagnostics,
        })
    }

    /// Adds the footprint in the `.kicad_mod` file `text` as it is written, or with `replace` puts it in the
    /// place of the footprint of its name.
    ///
    /// # Errors
    /// When `text` is not one footprint, or its name is taken and `replace` is not set, is empty or cannot be a
    /// file name.
    pub fn put_text(&self, text: &str, replace: bool) -> Result<FolderChange, LibraryError> {
        let read = crate::read_footprint("", text);
        let mut read = read.map_err(|e| LibraryError::Unsupported(e.to_string()))?;
        let board = read.footprints.pop().ok_or(LibraryError::NoName)?;
        let name = name_of(&board)?;
        let old = self.file_of(name);
        if old.is_some() && !replace {
            return Err(LibraryError::Exists(name.to_owned()));
        }
        Ok(FolderChange {
            files: moved(old, name, text.to_owned()),
            footprint: Some(board),
            diagnostics: Vec::new(),
        })
    }

    /// Changes the footprint `name`, whose file holds `text`, into `after`, as
    /// [`update_footprint`](super::update_footprint) does. One with a new name moves to the file of that name.
    ///
    /// # Errors
    /// As for `update_footprint`, and when there is no such footprint or the new name is taken or cannot be
    /// a file name.
    pub fn update(
        &self,
        name: &str,
        text: &str,
        after: &Board,
    ) -> Result<FolderChange, LibraryError> {
        let missing = || LibraryError::Missing(name.to_owned());
        let old = self.file_of(name).ok_or_else(missing)?;
        let new_name = name_of(after)?;
        let new = self.file_of(new_name);
        if new.is_some_and(|new| new != old) {
            return Err(LibraryError::Exists(new_name.to_owned()));
        }
        let changed = update_footprint(text, after)?;
        Ok(FolderChange {
            files: moved(Some(old), new_name, changed.text),
            footprint: Some(changed.item),
            diagnostics: changed.diagnostics,
        })
    }

    /// Removes the footprint `name`.
    ///
    /// # Errors
    /// When there is none.
    pub fn remove(&self, name: &str) -> Result<FolderChange, LibraryError> {
        let missing = || LibraryError::Missing(name.to_owned());
        let file = self.file_of(name).ok_or_else(missing)?;
        Ok(FolderChange {
            files: vec![(file.to_owned(), None)],
            footprint: None,
            diagnostics: Vec::new(),
        })
    }
}

/// The name a board's footprint has in its library, when a file can have it.
fn name_of(board: &Board) -> Result<&str, LibraryError> {
    let component = board.components.first().ok_or(LibraryError::NoName)?;
    let name = base_name(component);
    check_name(name)?;
    Ok(name)
}

/// The steps that write `text` for the footprint `name`, whose file was `old`.
fn moved(old: Option<&str>, name: &str, text: String) -> Vec<(String, Option<String>)> {
    if let Some(old) = old.filter(|old| stem(old) == name) {
        return vec![(old.to_owned(), Some(text))];
    }
    let new = format!("{name}.{}", LibraryKind::Footprint.item_extension());
    let same = old.is_some_and(|old| old.eq_ignore_ascii_case(&new));
    let gone = old.map(|old| (old.to_owned(), None));
    let written = Some((new, Some(text)));
    let steps = if same {
        [gone, written]
    } else {
        [written, gone]
    };
    steps.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use ecad_model::board::{Model3d, ModelSource};

    use super::*;

    fn text(name: &str) -> String {
        format!(
            r#"(footprint "{name}" (version 20241229) (layer "F.Cu")
              (property "Reference" "REF**" (at 0 0 0) (layer "F.SilkS"))
              (property "Value" "V" (at 0 1 0) (layer "F.Fab"))
              (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu")))"#
        )
    }

    fn board(name: &str) -> Board {
        crate::read_footprint("", &text(name))
            .unwrap()
            .footprints
            .remove(0)
    }

    fn steps(change: &FolderChange) -> Vec<(&str, bool)> {
        let files = change.files.iter();
        files
            .map(|(name, text)| (name.as_str(), text.is_some()))
            .collect()
    }

    /// KT-TABLE-5.1
    #[test]
    fn footprints_are_named_after_their_files() {
        let (a, b, bad) = (text("Other"), text("B"), vec![0x28, 0xff]);
        let files = [
            ("x.pretty/A.KICAD_MOD", a.as_bytes()),
            ("x.pretty/B.kicad_mod", b.as_bytes()),
            ("x.pretty/bad.kicad_mod", &bad),
            ("x.pretty/board.kicad_mod", b"(kicad_pcb)"),
            ("x.pretty/readme.txt", b"hello"),
        ];
        let read = read_footprint_folder("x.pretty", files);
        let names: Vec<&str> = read
            .footprints
            .iter()
            .map(|b| b.components[0].footprint.as_str())
            .collect();
        assert_eq!(names, ["A", "B"]);
        let unreadable = read
            .diagnostics
            .iter()
            .filter(|d| d.code == "kicad.lib.unreadable-footprint");
        let messages: Vec<&str> = unreadable.map(|d| d.message.as_str()).collect();
        assert!(messages[0].starts_with("bad.kicad_mod: "), "{messages:?}");
        assert!(messages[1].starts_with("board.kicad_mod: "), "{messages:?}");
        assert_eq!(messages.len(), 2);
    }

    /// KT-TABLE-5.4
    #[test]
    fn a_summary_says_what_the_whole_footprint_does() {
        let folder = "docs/samples/parts.pretty";
        let mut embedded = 0;
        for file in std::fs::read_dir(folder).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            let whole = crate::read_footprint("", &text)
                .unwrap()
                .footprints
                .remove(0);
            let model = write::footprint(
                &Board {
                    components: vec![Component {
                        models: vec![Model3d {
                            source: ModelSource::Embedded {
                                name: "a.step".into(),
                                data: b"ISO-10303-21;".to_vec().into(),
                            },
                            ..Model3d::from_path("a.step")
                        }],
                        ..whole.components[0].clone()
                    }],
                    ..whole.clone()
                },
                &FootprintOptions {
                    embed_models: true,
                    ..FootprintOptions::default()
                },
            );
            let with_model = model.unwrap().text;
            embedded += usize::from(with_model.contains("(embedded_files"));
            assert!(!without_embedded(&with_model).contains("embedded_files"));
            let numbers: BTreeSet<_> = whole.pads.iter().map(|p| &p.number).collect();
            let expected = FootprintSummary {
                name: whole.components[0].footprint.clone(),
                description: whole.components[0].description().to_owned(),
                contacts: numbers.iter().filter(|n| !n.is_empty()).count(),
            };
            assert_eq!(footprint_summary(&text).unwrap(), expected);
            assert_eq!(footprint_summary(&with_model).unwrap(), expected);
        }
        assert!(embedded > 0);
        assert!(footprint_summary("(footprint").is_err());
        assert!(footprint_summary("(kicad_pcb)").is_err());
    }

    /// KT-TABLE-5.2
    #[test]
    fn a_footprint_is_added_and_replaced() {
        let folder = FootprintFolder::new(["a.kicad_mod", "readme.txt"]);
        assert_eq!(folder.names().collect::<Vec<_>>(), ["a"]);
        let options = FootprintOptions::default();
        let new = folder.put(&board("New"), &options, false).unwrap();
        assert_eq!(steps(&new), [("New.kicad_mod", true)]);
        assert_eq!(new.footprint.unwrap().components[0].footprint, "New");
        let taken = folder.put(&board("A"), &options, false);
        assert_eq!(taken, Err(LibraryError::Exists("A".into())));
        let again = folder.put(&board("a"), &options, true).unwrap();
        assert_eq!(steps(&again), [("a.kicad_mod", true)]);
        // One file on Windows, two on Linux: the old one goes first.
        let other_case = folder.put(&board("A"), &options, true).unwrap();
        assert_eq!(
            steps(&other_case),
            [("a.kicad_mod", false), ("A.kicad_mod", true)]
        );
    }

    /// KT-TABLE-5.2, KT-TABLE-5.3
    #[test]
    fn a_footprint_is_renamed_with_its_file() {
        let folder = FootprintFolder::new(["a.kicad_mod", "b.kicad_mod"]);
        let rename = |to: &str| {
            let mut after = board("a");
            after.components[0].footprint = to.to_owned();
            folder.update("a", &text("a"), &after)
        };
        let moved = rename("c").unwrap();
        assert_eq!(
            steps(&moved),
            [("c.kicad_mod", true), ("a.kicad_mod", false)]
        );
        assert_eq!(moved.footprint.unwrap().components[0].footprint, "c");
        assert_eq!(
            steps(&rename("A").unwrap()),
            [("a.kicad_mod", false), ("A.kicad_mod", true)]
        );
        assert_eq!(rename("B"), Err(LibraryError::Exists("B".into())));
        for bad in ["x/y", r"..\x", "x?"] {
            assert!(
                matches!(rename(bad), Err(LibraryError::Unsupported(_))),
                "{bad}"
            );
        }
        assert_eq!(rename(""), Err(LibraryError::NoName));
        let gone = folder.update("z", &text("z"), &board("z"));
        assert_eq!(gone, Err(LibraryError::Missing("z".into())));
    }

    /// KT-TABLE-5.2
    #[test]
    fn a_footprint_is_removed_with_its_file() {
        let folder = FootprintFolder::new(["a.kicad_mod", "A.kicad_mod"]);
        assert_eq!(
            steps(&folder.remove("A").unwrap()),
            [("A.kicad_mod", false)]
        );
        assert_eq!(folder.remove("b"), Err(LibraryError::Missing("b".into())));
    }
}
