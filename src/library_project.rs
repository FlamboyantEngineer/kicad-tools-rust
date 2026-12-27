//! Library maintenance across the files of projects: where a library really is, what uses it, and renaming,
//! moving and deleting libraries and items with all that use them. No KiCad has to run.
//!
//! A [`LibraryWorkspace`] stands for a project, further ones that share its libraries, and what KiCad's global
//! tables list. Each of its changes gives a [`LibraryEdit`] and writes nothing. [`ChangeSet::apply`] then writes all
//! files or none, and keeps the old ones in a folder of [`Backups`] when it is given one.
//!
//! ```
//! use kicad_tools::library::LibraryKind;
//! use kicad_tools::library_project::{Backups, Disk, EditOptions, KicadPlaces, LibraryWorkspace};
//! # let folder = std::env::temp_dir().join(format!("kicad-tools-doc-{}", std::process::id()));
//! # std::fs::create_dir_all(folder.join("parts.pretty"))?;
//! # std::fs::write(folder.join("parts.pretty/R.kicad_mod"), "(footprint \"R\")")?;
//! # let table = r#"(fp_lib_table (lib (name "parts")(type "KiCad")(uri "${KIPRJMOD}/parts.pretty")))"#;
//! # std::fs::write(folder.join("fp-lib-table"), table)?;
//! # std::fs::write(folder.join("a.kicad_pcb"), r#"(kicad_pcb (footprint "parts:R"))"#)?;
//!
//! let project = LibraryWorkspace::new(&Disk, &folder, KicadPlaces::default());
//! let options = EditOptions::default();
//! let edit = project.rename_library(LibraryKind::Footprint, "parts", "team", options)?;
//! assert_eq!(edit.files_with_uses, Some(1));
//! let backups = Backups::new(&folder, folder.join("backups"));
//! let kept = edit.changes.apply("rename parts", Some(&backups))?;
//! assert!(std::fs::read_to_string(folder.join("a.kicad_pcb"))?.contains("team:R"));
//! // And back.
//! let old = backups.restore(&kept.expect("a backup"), Default::default())?;
//! old.apply("restore", None)?;
//! assert!(std::fs::read_to_string(folder.join("a.kicad_pcb"))?.contains("parts:R"));
//! # std::fs::remove_dir_all(&folder)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Files come from a [`LibraryFiles`]: [`Disk`], or a map of paths and bytes for a program without one, which takes
//! the new files from [`ChangeSet::files`].
//!
//! [`compare_footprints`] and [`compare_placed_footprint`] tell whether footprints are the same.

#[cfg(not(target_family = "wasm"))]
mod backup;
mod changes;
mod compare;
mod error;
mod files;
mod items;
mod tables;
mod uses;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ecad_model::Diagnostic;

use crate::library::{LibraryKind, TableRow, change_table_row, check_name, put_table_row};
use crate::paths::expand;
use crate::write::{SYMBOL_VERSION, quote};

#[cfg(all(feature = "live", not(target_family = "wasm")))]
pub(crate) use backup::inside;
#[cfg(not(target_family = "wasm"))]
pub use backup::{Backup, Backups, RestoreOptions};
#[cfg(all(feature = "live-tools", not(target_family = "wasm")))]
pub(crate) use changes::digest;
pub use changes::{ChangeKind, ChangeSet};
pub use compare::{FootprintDifference, compare_footprints, compare_placed_footprint};
pub use error::LibraryProjectError;
#[cfg(not(target_family = "wasm"))]
pub use files::Disk;
pub use files::{EntryKind, LibraryFiles};
pub(crate) use files::{is_design, plain};
pub use items::ItemMove;
pub use tables::{KicadFolders, KicadPlaces, ResolvedRow};
pub use uses::{LibraryUse, LibraryUses};

use LibraryProjectError as Error;
use files::{ends_with, is_full};
use uses::Notes;

/// How many folders deep further projects are looked for.
const MAX_PROJECT_DEPTH: usize = 4;

/// What a change may do that it otherwise refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditOptions {
    /// Change the global library table, which counts for all projects. A new library is listed there.
    pub global: bool,
    /// Change files outside the folder that holds the project's folder.
    pub outside: bool,
    /// Take away what designs still use, or may use.
    pub ignore_uses: bool,
}

/// A change to the libraries of a project that is ready and not made.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LibraryEdit<'f> {
    /// The files, for [`ChangeSet::apply`].
    pub changes: ChangeSet<'f>,
    /// How many files get new names of the library or item. `None` when the change is not of that kind.
    pub files_with_uses: Option<usize>,
    /// The place of a new row as its table has it.
    pub address: Option<String>,
    /// What the user should know: what keeps an old name, and what was not searched.
    pub diagnostics: Vec<Diagnostic>,
}

/// A project with the libraries it knows, and other projects that share them.
///
/// Paths are full ones. A relative one counts from the project's folder. Places are compared without links.
#[derive(Debug, Clone)]
pub struct LibraryWorkspace<'f> {
    files: &'f dyn LibraryFiles,
    places: KicadPlaces,
    folder: PathBuf,
    /// The folder of the project as it was given.
    given: PathBuf,
    /// The folders of all projects, the first one first.
    projects: Vec<PathBuf>,
    /// Designs that the caller has open itself.
    open: BTreeSet<PathBuf>,
    /// The texts of those that are not saved.
    unsaved: BTreeMap<PathBuf, Vec<u8>>,
}

impl<'f> LibraryWorkspace<'f> {
    /// The project in the folder `project`, with these places of a KiCad.
    pub fn new(
        files: &'f dyn LibraryFiles,
        project: impl AsRef<Path>,
        mut places: KicadPlaces,
    ) -> Self {
        let given = plain(project.as_ref());
        let real = |p: &Path| {
            if is_full(p) {
                files.real(&plain(p))
            } else {
                p.to_owned()
            }
        };
        let folder = real(&given);
        places.settings = places.settings.map(|p| real(&p));
        places.stock = places.stock.iter().map(|p| real(p)).collect();
        Self {
            files,
            places,
            projects: vec![folder.clone()],
            folder,
            given,
            open: BTreeSet::new(),
            unsaved: BTreeMap::new(),
        }
    }

    /// Further projects whose tables and designs follow: `.kicad_pro` files, or folders to look for them in.
    ///
    /// # Errors
    /// When there is no project at one of the places.
    pub fn with_projects(
        mut self,
        others: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Result<Self, Error> {
        for given in others {
            let given = self.files.real(&self.path(given));
            let mut found = BTreeSet::new();
            if ends_with(&given, "kicad_pro") && self.files.kind(&given) == Some(EntryKind::File) {
                found.extend(given.parent().map(Path::to_owned));
            } else {
                uses::projects_in(self.files, &given, MAX_PROJECT_DEPTH, &mut found);
            }
            if found.is_empty() {
                return Err(Error::NoProjectIn(given));
            }
            self.projects.extend(found);
        }
        let mut seen = BTreeSet::new();
        self.projects.retain(|p| seen.insert(p.clone()));
        Ok(self)
    }

    /// A design that the calling program has open itself, so that a lock on its file does not stop a change. A
    /// folder stands for every sheet in it. `unsaved` is the text of one with changes that are not in its file:
    /// what it uses counts, and what it uses cannot be renamed.
    #[must_use]
    pub fn with_open_design(mut self, path: impl AsRef<Path>, unsaved: Option<String>) -> Self {
        let path = self.path(path);
        if let Some(text) = unsaved {
            self.unsaved.insert(path.clone(), text.into());
        }
        self.open.insert(path);
        self
    }

    /// The folder of the project, without links.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The folders of all projects, the first one first.
    pub fn projects(&self) -> &[PathBuf] {
        &self.projects
    }

    /// No changes yet to the files of this project.
    pub fn changes(&self) -> ChangeSet<'f> {
        ChangeSet::new(self.files)
    }

    /// The files with the unsaved designs in place of their files.
    fn as_open(&self) -> ChangeSet<'f> {
        let mut out = self.changes();
        for (path, text) in &self.unsaved {
            out.write(path, text.clone());
        }
        out
    }

    /// A text with its variables filled in.
    fn fill(&self, text: &str, project: Option<&Path>) -> Option<String> {
        expand(text, |name| match name {
            "KIPRJMOD" => Some(project?.to_string_lossy().into_owned()),
            _ => self.places.variables.get(name).cloned(),
        })
    }

    fn is_stock(&self, path: &Path) -> bool {
        self.places.stock.iter().any(|s| path.starts_with(s))
    }

    /// Whether a design is one the caller has open.
    fn is_open(&self, path: &Path) -> bool {
        let mut open = self.open.iter();
        let is_sheet = ends_with(path, "kicad_sch");
        open.any(|o| {
            self.files.real(o) == path || (is_sheet && !is_design(o) && path.starts_with(o))
        })
    }

    /// Whether a file or folder at this place, which has no links, may be changed: not among those that
    /// KiCad came with, and far from the project only when asked.
    fn allowed(&self, path: &Path, options: EditOptions) -> Result<(), Error> {
        if self.is_stock(path) {
            return Err(Error::CameWithKicad(path.to_owned()));
        }
        let near = self.folder.parent().filter(|p| p.parent().is_some());
        let near = near.unwrap_or(&self.folder);
        let tables = [LibraryKind::Symbol, LibraryKind::Footprint];
        let mut tables = tables.iter().filter_map(|k| self.global_table(*k));
        if !options.outside
            && !path.starts_with(near)
            && !tables.any(|t| self.files.real(&t) == path)
        {
            return Err(Error::Outside {
                path: path.to_owned(),
                allowed: near.to_owned(),
            });
        }
        Ok(())
    }

    /// Changes made by the caller, such as those of a restored backup or of items put into a library, checked and
    /// ready as an edit of this module is: a change to a link goes to the file it leads to, and nothing may be
    /// KiCad's own, far from the project unless `options` allow it, read-only, or a design that another program
    /// has open.
    ///
    /// # Errors
    /// When one of these is so.
    pub fn ready(
        &self,
        changes: ChangeSet<'f>,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        if !is_full(&self.folder) {
            return Err(Error::NoProject);
        }
        let (changes, diagnostics) = changes.without_links()?;
        for folder in changes.all_folders() {
            self.allowed(folder, options)?;
        }
        for path in changes.paths() {
            self.allowed(path, options)?;
            if path.to_str().is_none() {
                return Err(Error::NameNotUtf8(path.clone()));
            }
            if self.files.is_read_only(path) {
                return Err(Error::ReadOnly(path.clone()));
            }
            if is_design(path)
                && !self.is_open(path)
                && let Some(lock) = self.lock_of(path)
            {
                return Err(Error::Locked {
                    path: path.clone(),
                    lock,
                });
            }
        }
        Ok(LibraryEdit {
            changes,
            files_with_uses: None,
            address: None,
            diagnostics,
        })
    }

    /// The file by which another program says that it has a design open.
    fn lock_of(&self, design: &Path) -> Option<PathBuf> {
        let name = design.file_name().unwrap_or_default().to_string_lossy();
        let own = design.with_file_name(format!("~{name}.lck"));
        if self.files.kind(&own).is_some() {
            return Some(own);
        }
        if design.starts_with(&self.folder) {
            return None;
        }
        // Another KiCad has the whole project open.
        let beside = self.files.list(design.parent()?).ok()?.into_iter();
        let mut beside = beside.map(|(path, _)| path);
        beside.find(|p| {
            p.to_string_lossy().ends_with(".kicad_pro.lck") && self.files.kind(p).is_some()
        })
    }

    /// [`Self::ready`] with what an operation has to say, and the rule for the global table.
    fn edit(
        &self,
        changes: ChangeSet<'f>,
        kind: LibraryKind,
        options: EditOptions,
        is_new: bool,
        mut notes: Notes,
    ) -> Result<LibraryEdit<'f>, Error> {
        let global = self.global_table(kind);
        if global.is_some_and(|g| changes.paths().any(|p| *p == g)) {
            if !options.global {
                return Err(Error::GlobalTable);
            }
            if !is_new {
                notes.add(Diagnostic::info(
                    "kicad.lib.other-projects",
                    "Other projects than those named may use the library: they were not searched.",
                ));
            }
        }
        let mut edit = self.ready(changes, options)?;
        edit.diagnostics.splice(0..0, notes.list());
        Ok(edit)
    }

    /// Makes an empty library at `path` and lists it in the project's table, or in the global one.
    ///
    /// # Errors
    /// When something is there already, the name is taken or cannot be one, and as [`Self::ready`].
    pub fn create_library(
        &self,
        kind: LibraryKind,
        name: &str,
        path: impl AsRef<Path>,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let path = self.library_path(kind, path.as_ref())?;
        good_name(name)?;
        let notes = self.hidden_by(kind, name, options)?;
        if self.is_taken(&path) {
            return Err(Error::Exists(path));
        }
        let mut changes = self.changes();
        if kind == LibraryKind::Symbol {
            let generator = quote("kicad-tools");
            changes.write(
                &path,
                format!(
                    "(kicad_symbol_lib\n\t(version {SYMBOL_VERSION})\n\t(generator {generator})\n)\n"
                ),
            );
        } else {
            changes.make_folder(&path);
        }
        self.listed(kind, name, &path, changes, options, notes)
    }

    /// Lists the library at `path` in the project's table, or in the global one.
    ///
    /// # Errors
    /// When no library is there, the name is taken or cannot be one, and as [`Self::ready`].
    pub fn add_library(
        &self,
        kind: LibraryKind,
        name: &str,
        path: impl AsRef<Path>,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let path = self.library_path(kind, path.as_ref())?;
        good_name(name)?;
        let notes = self.hidden_by(kind, name, options)?;
        if !self.is_library(kind, &path) {
            return Err(Error::NoLibrary(path));
        }
        self.listed(kind, name, &path, self.changes(), options, notes)
    }

    /// Whether something has this name, be it a link to nothing.
    fn is_taken(&self, path: &Path) -> bool {
        self.files.kind(path).is_some() || self.files.is_link(path)
    }

    /// Notes that a new library of the project hides a global one: the project's table comes first.
    fn hidden_by(
        &self,
        kind: LibraryKind,
        name: &str,
        options: EditOptions,
    ) -> Result<Notes, Error> {
        let mut notes = Notes::default();
        if options.global || !self.has_global(kind, name)? {
            return Ok(notes);
        }
        let hides = |r: &ResolvedRow, _: &str| r.row.name == name && r.global;
        let uses = self.all_uses(kind, &hides)?.grouped();
        notes.add(Diagnostic::warning(
            "kicad.lib.hides-global",
            format!(
                "The global table has a library {name} too, which this one hides in the project; {} places here use the name.",
                uses.len()
            ),
        ));
        Ok(notes)
    }

    /// Whether the global table lists a library of this name.
    ///
    /// # Errors
    /// When the table cannot be read.
    pub fn has_global(&self, kind: LibraryKind, name: &str) -> Result<bool, Error> {
        let mut rows = self.rows(None, kind)?.into_iter();
        Ok(rows.any(|r| !r.is_table && r.row.name == name))
    }

    fn listed(
        &self,
        kind: LibraryKind,
        name: &str,
        path: &Path,
        mut changes: ChangeSet<'f>,
        options: EditOptions,
        notes: Notes,
    ) -> Result<LibraryEdit<'f>, Error> {
        let table = if options.global {
            self.global_table(kind).ok_or(Error::NoGlobalTable)?
        } else {
            self.folder.join(kind.table_name())
        };
        let row = TableRow::new(name, Self::uri_of(path, options.global, &self.folder));
        let new = put_table_row(changes.text(&table)?.as_deref(), kind, &row);
        let new = new.map_err(|e| Error::library(table.display(), e))?;
        let new = new.ok_or_else(|| Error::NameTaken(name.to_owned()))?;
        changes.write(&table, new);
        let mut edit = self.edit(changes, kind, options, true, notes)?;
        edit.address = Some(row.uri);
        Ok(edit)
    }

    /// The row of a library, which has to be more than the name of a table.
    fn library_row(&self, kind: LibraryKind, name: &str) -> Result<ResolvedRow, Error> {
        let row = self.row(kind, name, &self.changes())?;
        if row.is_table {
            return Err(Error::IsTable(name.to_owned()));
        }
        Ok(row)
    }

    /// Changes the row of a table, or takes it out.
    fn change_row(
        changes: &mut ChangeSet<'f>,
        table: &Path,
        kind: LibraryKind,
        name: &str,
        after: Option<&TableRow>,
    ) -> Result<(), Error> {
        let text = changes.text(table)?.unwrap_or_default();
        let new = change_table_row(&text, kind, name, after);
        let new = new.map_err(|e| Error::library(table.display(), e))?;
        changes.write(table, new);
        Ok(())
    }

    /// Gives a library another name, with all that use it.
    ///
    /// # Errors
    /// When the new name is taken or cannot be one, a design with unsaved changes uses the library, and as
    /// [`Self::ready`].
    pub fn rename_library(
        &self,
        kind: LibraryKind,
        name: &str,
        new_name: &str,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        good_name(new_name)?;
        let old = self.library_row(kind, name)?;
        let mut changes = self.changes();
        let mut contexts = self.contexts(kind, &changes)?;
        // The table of one project says nothing to the others.
        contexts.retain(|c| c.rows.iter().any(|r| r.is_from(&old)));
        let mut all = contexts.iter().flat_map(|c| &c.rows);
        if all.any(|r| r.row.name == new_name) {
            return Err(Error::NameTaken(new_name.to_owned()));
        }
        self.refuse_unsaved(kind, &|r, _| r.is_from(&old))?;
        let mut notes = Notes::default();
        // Another name for the same library stays.
        let new_id = |r: &ResolvedRow, item: &str, _: &[ResolvedRow]| {
            r.is_from(&old).then(|| Some(format!("{new_name}:{item}")))
        };
        let count = self.follow(kind, &mut changes, &contexts, &new_id, &mut notes)?;
        let row = TableRow {
            name: new_name.to_owned(),
            ..old.row.clone()
        };
        Self::change_row(&mut changes, &old.table, kind, name, Some(&row))?;
        let mut edit = self.edit(changes, kind, options, false, notes)?;
        edit.files_with_uses = Some(count);
        Ok(edit)
    }

    /// Moves the file or folder of a library to `path`. The tables of all projects that list it follow.
    ///
    /// # Errors
    /// When something is there already, the library is empty, has a folder in it or is one with a file for each
    /// symbol, and as [`Self::ready`].
    pub fn move_library(
        &self,
        kind: LibraryKind,
        name: &str,
        path: impl AsRef<Path>,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let mut changes = self.changes();
        let from = self.library_row(kind, name)?.place(&changes)?;
        let to = self.library_path(kind, path.as_ref())?;
        if self.is_taken(&to) {
            return Err(Error::Exists(to));
        }
        self.whole(kind, &from)?;
        self.point_to(kind, None, &from, &to, &mut changes)?;
        let files = self.files_in(&from)?;
        if files.is_empty() {
            return Err(Error::Empty);
        }
        for file in files {
            let new = match file.strip_prefix(&from) {
                Ok(inside) if !inside.as_os_str().is_empty() => to.join(inside),
                _ => to.clone(),
            };
            let bytes = changes.bytes(&file)?.unwrap_or_default();
            changes.write(&new, bytes);
            changes.delete(&file);
        }
        self.edit(changes, kind, options, false, Notes::default())
    }

    /// Has the table name another place for a library, whose files stay where they are.
    ///
    /// # Errors
    /// When no library is at `path`, and as [`Self::ready`].
    pub fn set_library_path(
        &self,
        kind: LibraryKind,
        name: &str,
        path: impl AsRef<Path>,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let row = self.library_row(kind, name)?;
        let to = self.library_path(kind, path.as_ref())?;
        if !self.is_library(kind, &to) {
            return Err(Error::NoLibrary(to));
        }
        let from = row.path.clone().unwrap_or_default();
        let mut changes = self.changes();
        self.point_to(kind, Some(&row), &from, &to, &mut changes)?;
        self.edit(changes, kind, options, false, Notes::default())
    }

    /// Takes a library, or a table of libraries, out of the table that lists it. Its files stay.
    ///
    /// # Errors
    /// When designs still use it or that cannot be told, unless `options` ignore that, and as [`Self::ready`].
    pub fn remove_library(
        &self,
        kind: LibraryKind,
        name: &str,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let mut changes = self.changes();
        let row = self.row(kind, name, &changes)?;
        if !options.ignore_uses {
            if row.is_table {
                let rows = self.rows_in(Some(&self.folder), kind, &changes)?;
                let below = rows.into_iter().filter(|r| r.is_from(&row));
                let mut unread = below.filter_map(|r| Some((r.row.name, r.problem?)));
                if let Some((name, why)) = unread.next() {
                    return Err(Error::TableUnread { name, why });
                }
            }
            self.refuse_used(kind, &|r, _| r.is_from(&row))?;
        }
        Self::change_row(&mut changes, &row.table, kind, name, None)?;
        self.edit(changes, kind, options, false, Notes::default())
    }

    /// Deletes the files of a library and takes it out of all tables that list it.
    ///
    /// # Errors
    /// When designs still use it or that cannot be told, unless `options` ignore that, when it has a folder in it
    /// or is one with a file for each symbol, and as [`Self::ready`].
    pub fn delete_library(
        &self,
        kind: LibraryKind,
        name: &str,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let mut changes = self.changes();
        let row = self.library_row(kind, name)?;
        let path = row.place(&changes)?;
        self.whole(kind, &path)?;
        if !options.ignore_uses {
            self.refuse_used(kind, &|r, _| r.real == row.real || r.is_from(&row))?;
        }
        let mut tables = BTreeSet::from([(row.table.clone(), name.to_owned())]);
        for context in self.contexts(kind, &changes)? {
            let rows = context.rows.into_iter();
            let same = rows.filter(|r| !r.is_table && r.real == row.real);
            tables.extend(same.map(|r| (r.table, r.row.name)));
        }
        let files = self.files_in(&path)?;
        if files.is_empty() {
            changes.remove_folder(&path);
        }
        for file in files {
            changes.delete(&file);
        }
        for (table, name) in tables {
            Self::change_row(&mut changes, &table, kind, &name, None)?;
        }
        self.edit(changes, kind, options, false, Notes::default())
    }

    /// Refuses the folders in which KiCad keeps its own symbols, a file for each.
    fn whole(&self, kind: LibraryKind, library: &Path) -> Result<(), Error> {
        if kind == LibraryKind::Symbol && self.is_folder(library) {
            return Err(Error::FolderOfSymbols(library.to_owned()));
        }
        Ok(())
    }

    fn is_folder(&self, path: &Path) -> bool {
        self.files.kind(path) == Some(EntryKind::Folder)
    }

    /// The files of a library: itself, or those in its folder.
    fn files_in(&self, library: &Path) -> Result<Vec<PathBuf>, Error> {
        if self.files.kind(library) == Some(EntryKind::File) {
            return Ok(vec![library.to_owned()]);
        }
        let read = self.files.list(library);
        let read = read.map_err(|e| Error::io(library, e))?;
        let files: Vec<_> = read.into_iter().map(|(path, _)| path).collect();
        let is_file = |f: &&PathBuf| self.files.kind(f) == Some(EntryKind::File);
        match files.iter().find(|f| !is_file(f)) {
            Some(folder) => Err(Error::FolderInside(folder.clone())),
            None => Ok(files),
        }
    }

    /// Points the tables to another place: one row, or in every project those of the same library.
    fn point_to(
        &self,
        kind: LibraryKind,
        only: Option<&ResolvedRow>,
        from: &Path,
        to: &Path,
        changes: &mut ChangeSet<'f>,
    ) -> Result<(), Error> {
        let mut done = BTreeSet::new();
        let from = self.files.real(from);
        for context in self.contexts(kind, changes)? {
            let project = context.project.as_deref().unwrap_or(&self.folder);
            for row in context.rows {
                let wanted = match only {
                    Some(only) => row.is_from(only),
                    None => !row.is_table && row.real.as_ref() == Some(&from),
                };
                let name = &row.row.name;
                if wanted && done.insert((row.table.clone(), name.clone())) {
                    let after = TableRow {
                        uri: Self::uri_of(to, row.global, project),
                        ..row.row.clone()
                    };
                    Self::change_row(changes, &row.table, kind, name, Some(&after))?;
                }
            }
        }
        Ok(())
    }
}

/// Refuses a text that is no name for a library or an item.
fn good_name(name: &str) -> Result<&str, Error> {
    check_name(name).map_err(|_| Error::BadName(name.to_owned()))?;
    Ok(name)
}
