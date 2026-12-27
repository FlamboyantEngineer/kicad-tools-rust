//! Changes to several files that are made together or not at all, with a backup to go back to.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ecad_model::Diagnostic;

use super::LibraryProjectError as Error;
use super::files::LibraryFiles;

/// A short text that differs when the bytes do.
pub(crate) fn digest(bytes: &[u8]) -> String {
    let add = |hash: u64, byte: &u8| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{:016x}", bytes.iter().fold(0xcbf2_9ce4_8422_2325, add))
}

/// What happens to a file or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// It is not there yet.
    Added,
    /// It gets another text.
    Changed,
    /// It goes.
    Deleted,
}

/// What the files will be. Reading through it sees the changes made so far. Nothing is written before
/// `apply`, which is not there on the web: a program without a disk takes the new files from
/// [`Self::files`].
#[derive(Debug, Clone)]
pub struct ChangeSet<'f> {
    pub(super) on: &'f dyn LibraryFiles,
    pub(super) files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    pub(super) folders: BTreeSet<PathBuf>,
    /// Folders to remove at the end when they are empty.
    pub(super) gone: BTreeSet<PathBuf>,
    /// What the files were when they were read: `None` for one that was not there.
    pub(super) seen: RefCell<BTreeMap<PathBuf, Option<String>>>,
}

impl<'f> ChangeSet<'f> {
    /// No changes yet to these files.
    pub fn new(files: &'f dyn LibraryFiles) -> Self {
        Self {
            on: files,
            files: BTreeMap::new(),
            folders: BTreeSet::new(),
            gone: BTreeSet::new(),
            seen: RefCell::default(),
        }
    }

    /// The bytes of a file as it will be, `None` when there is none.
    ///
    /// # Errors
    /// When the file cannot be read.
    pub fn bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, Error> {
        if let Some(new) = self.files.get(path) {
            return Ok(new.clone());
        }
        let now = self.on.read(path).map_err(|e| Error::io(path, e))?;
        let mut seen = self.seen.borrow_mut();
        seen.entry(path.to_owned())
            .or_insert_with(|| now.as_deref().map(digest));
        Ok(now)
    }

    /// The text of a file as it will be, `None` when there is none.
    ///
    /// # Errors
    /// When the file cannot be read or is not UTF-8.
    pub fn text(&self, path: &Path) -> Result<Option<String>, Error> {
        let read = |bytes| String::from_utf8(bytes).map_err(|_| Error::NotText(path.to_owned()));
        self.bytes(path)?.map(read).transpose()
    }

    /// The text of a file that has to be there.
    pub(super) fn needs_text(&self, path: &Path) -> Result<String, Error> {
        let text = self.text(path)?;
        text.ok_or_else(|| Error::Missing(path.to_owned()))
    }

    /// Gives a file this content.
    pub fn write(&mut self, path: &Path, new: impl Into<Vec<u8>>) {
        self.files.insert(path.to_owned(), Some(new.into()));
    }

    /// Takes a file away. A `.pretty` folder goes with its last file.
    pub fn delete(&mut self, path: &Path) {
        self.files.insert(path.to_owned(), None);
    }

    /// Makes an empty folder. Those that files need are made without it.
    pub fn make_folder(&mut self, path: &Path) {
        self.folders.insert(path.to_owned());
    }

    /// Removes a folder after the files, when nothing is left in it.
    pub fn remove_folder(&mut self, path: &Path) {
        self.gone.insert(path.to_owned());
    }

    /// Whether there is a file or folder, or will be.
    pub fn exists(&self, path: &Path) -> bool {
        match self.files.get(path) {
            Some(new) => new.is_some(),
            None => {
                self.on.kind(path).is_some()
                    || self.folders.contains(path)
                    || self
                        .files
                        .iter()
                        .any(|(p, new)| new.is_some() && p.starts_with(path))
            }
        }
    }

    /// The files that change, with what they will hold; `None` for one that goes.
    pub fn files(&self) -> impl Iterator<Item = (&Path, Option<&[u8]>)> {
        self.files.iter().map(|(p, new)| (&**p, new.as_deref()))
    }

    /// The files that change.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.files.keys()
    }

    /// The folders to make and to remove.
    pub(super) fn all_folders(&self) -> impl Iterator<Item = &PathBuf> {
        self.folders.iter().chain(&self.gone)
    }

    /// What happens to each file, and to the folders that are made or removed for themselves.
    pub fn summary(&self) -> Vec<(&Path, ChangeKind)> {
        let there = |path: &Path| self.on.kind(path).is_some();
        let files = self.files.iter().map(|(path, new)| {
            let change = match new {
                None => ChangeKind::Deleted,
                Some(_) if there(path) => ChangeKind::Changed,
                Some(_) => ChangeKind::Added,
            };
            (&**path, change)
        });
        let folders = self.folders.iter().map(|f| (&**f, ChangeKind::Added));
        let gone = self.gone.iter().filter(|f| there(f));
        let gone = gone.map(|f| (&**f, ChangeKind::Deleted));
        files.chain(folders).chain(gone).collect()
    }

    /// The changes at the places that links lead to, so that a link stays one, with notes on links that
    /// are removed themselves.
    pub(super) fn without_links(self) -> Result<(Self, Vec<Diagnostic>), Error> {
        let on = self.on;
        let mut out = Self::new(on);
        let mut moved = false;
        let mut notes = Vec::new();
        let mut done: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
        for (path, new) in &self.files {
            let is_link = on.is_link(path);
            let to = if new.is_some() {
                if is_link && on.kind(path).is_none() {
                    return Err(Error::LinkToNothing(path.clone()));
                }
                on.real(path)
            } else {
                if is_link {
                    let why = format!("{} is a link: what it leads to stays", path.display());
                    let note = Diagnostic::info("kicad.lib.link-removed", why);
                    notes.push(note.in_file(path.to_string_lossy()));
                }
                let folder = path.parent().map(|p| on.real(p)).unwrap_or_default();
                folder.join(path.file_name().unwrap_or_default())
            };
            if done.get(&to).is_some_and(|before| before != new) {
                return Err(Error::TwoWays(to));
            }
            moved |= to != *path;
            out.files.insert(to.clone(), new.clone());
            if let Some(seen) = self.seen.borrow().get(path) {
                let mut known = out.seen.borrow_mut();
                known.entry(to.clone()).or_insert_with(|| seen.clone());
            }
            done.insert(to, new.clone());
        }
        let at = |all: &BTreeSet<PathBuf>| all.iter().map(|f| on.real(f)).collect();
        out.folders = at(&self.folders);
        out.gone = at(&self.gone);
        moved |= !out.all_folders().eq(self.all_folders());
        Ok((if moved { out } else { self }, notes))
    }
}
