//! Where projects use library items, and giving those places new ids.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use ecad_model::Diagnostic;

use crate::json::Json;
use crate::library::{LibraryKind, Link, links, relink};
use crate::sch::sheet_names;

use super::changes::ChangeSet;
use super::files::{EntryKind, LibraryFiles, ends_with, is_design};
use super::tables::ResolvedRow;
use super::{LibraryProjectError as Error, LibraryWorkspace};

/// How many folders deep designs are looked for in a project.
const MAX_DESIGN_DEPTH: usize = 8;

/// A library item that a file uses.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LibraryUse {
    /// The design or symbol library.
    pub file: PathBuf,
    /// The item's id as the file has it, such as `Device:R`.
    pub id: String,
    /// What uses it: references, or the names of symbols.
    pub used_by: Vec<String>,
}

impl fmt::Display for LibraryUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} in {}", self.id, self.file.display())?;
        match &self.used_by[..] {
            [] => Ok(()),
            by => write!(f, " ({})", by.join(", ")),
        }
    }
}

/// What [`LibraryWorkspace::uses`] found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct LibraryUses {
    /// The uses, by file and id.
    pub uses: Vec<LibraryUse>,
    /// What could not be searched or understood, in sentences. More uses may be there.
    pub not_searched: Vec<String>,
}

/// A project with the libraries it knows, or the global table by itself, for the symbol libraries
/// it lists.
pub(super) struct Context {
    pub(super) project: Option<PathBuf>,
    pub(super) rows: Vec<ResolvedRow>,
}

/// Files that may name library items.
#[derive(Default)]
struct Files {
    paths: BTreeSet<PathBuf>,
    /// Sheets that could not be found.
    missed: BTreeSet<String>,
}

/// Something in a file that uses a library item.
pub(super) struct Use {
    file: PathBuf,
    pub(super) link: Link,
    /// Which of the projects; `None` for a library of the global table.
    pub(super) project: Option<usize>,
    pub(super) library: Option<PathBuf>,
}

/// The uses of a library or of its items.
#[derive(Default)]
pub(super) struct Uses {
    pub(super) all: Vec<Use>,
    /// What could not be searched, so that nothing is known about it.
    pub(super) missed: BTreeSet<String>,
    /// Libraries and tables whose place is not known. The uses of another library may be hidden there.
    unclear: BTreeSet<String>,
}

impl Uses {
    pub(super) fn grouped(&self) -> Vec<LibraryUse> {
        let mut found: BTreeMap<(&Path, &str), BTreeSet<&str>> = BTreeMap::new();
        for of in &self.all {
            let owners = found.entry((&of.file, &of.link.id)).or_default();
            owners.insert(&of.link.owner);
        }
        let uses = found.into_iter().map(|((file, id), owners)| LibraryUse {
            file: file.to_owned(),
            id: id.to_owned(),
            used_by: owners.into_iter().map(str::to_owned).collect(),
        });
        uses.collect()
    }
}

/// Notes in the order of their texts, each once.
#[derive(Default)]
pub(super) struct Notes(BTreeMap<String, Diagnostic>);

impl Notes {
    pub(super) fn add(&mut self, note: Diagnostic) {
        self.0.insert(note.message.clone(), note);
    }

    pub(super) fn not_searched(&mut self, missed: impl IntoIterator<Item = String>) {
        for why in missed {
            self.add(Diagnostic::warning("kicad.lib.not-searched", why));
        }
    }

    pub(super) fn list(self) -> Vec<Diagnostic> {
        self.0.into_values().collect()
    }
}

/// Whether a row and an item of it are meant.
type Fits<'a> = &'a dyn Fn(&ResolvedRow, &str) -> bool;

/// The new id of an item of a row in a project with these rows: `None` when it stays, and
/// `Some(None)` when it has to change and cannot.
type NewId<'a> = &'a dyn Fn(&ResolvedRow, &str, &[ResolvedRow]) -> Option<Option<String>>;

/// The entries of a folder that are not hidden, saved copies or links to folders.
fn entries(files: &dyn LibraryFiles, folder: &Path) -> Vec<(PathBuf, bool)> {
    let all = files.list(folder).unwrap_or_default().into_iter();
    all.filter_map(|(path, kind)| {
        let name = path.file_name()?.to_string_lossy();
        let is_folder = kind == EntryKind::Folder;
        let skip = name.starts_with(['.', '~', '_']) || (is_folder && name.ends_with("-backups"));
        let there = kind != EntryKind::Link || files.kind(&path) == Some(EntryKind::File);
        (!skip && there).then_some((path, is_folder))
    })
    .collect()
}

fn has_project(entries: &[(PathBuf, bool)]) -> bool {
    entries.iter().any(|(p, _)| ends_with(p, "kicad_pro"))
}

pub(super) fn projects_in(
    files: &dyn LibraryFiles,
    folder: &Path,
    depth: usize,
    out: &mut BTreeSet<PathBuf>,
) {
    let entries = entries(files, folder);
    if has_project(&entries) {
        out.insert(folder.to_owned());
    }
    if depth > 0 {
        for (path, _) in entries.iter().filter(|(_, is_folder)| *is_folder) {
            projects_in(files, path, depth - 1, out);
        }
    }
}

/// The sheets and boards of a project. A folder with a project of its own is another one.
fn designs_in(
    files: &dyn LibraryFiles,
    folder: &Path,
    depth: usize,
    first: bool,
    out: &mut BTreeSet<PathBuf>,
) {
    if depth == 0 {
        return;
    }
    let entries = entries(files, folder);
    if !first && has_project(&entries) {
        return;
    }
    for (path, is_folder) in entries {
        if is_folder {
            designs_in(files, &path, depth - 1, false, out);
        } else if is_design(&path) {
            out.insert(path);
        }
    }
}

impl<'f> LibraryWorkspace<'f> {
    /// The file of a sheet, which its parent names from its own folder.
    ///
    /// `None` when the name has a variable that is not known.
    pub fn sheet_file(&self, name: &str, parent: &Path, project: &Path) -> Option<PathBuf> {
        let name = self.fill(&name.replace('\\', "/"), Some(project))?;
        Some(self.path(parent.join(name)))
    }

    /// The design files of a project, wherever its sheets are, and its own symbol libraries.
    /// Without a project, the symbol libraries of the global table that are not KiCad's own.
    fn files_of(&self, project: Option<&Path>, changes: &ChangeSet<'f>) -> Result<Files, Error> {
        let mut out = Files::default();
        if let Some(project) = project {
            designs_in(self.files, project, MAX_DESIGN_DEPTH, true, &mut out.paths);
            let mut sheets: Vec<(PathBuf, PathBuf)> = Vec::new();
            for (file, _) in entries(self.files, project) {
                if !ends_with(&file, "kicad_pro") {
                    continue;
                }
                // A project file that cannot be read names no sheets; the ones in the folder still count.
                let settings = self.files.read(&file).ok().flatten().unwrap_or_default();
                let settings = std::str::from_utf8(&settings).ok().and_then(Json::parse);
                let roots = settings.as_ref();
                let roots = roots.and_then(|s| s.path(&["schematic", "top_level_sheets"]));
                let roots = roots.map(Json::as_array).unwrap_or_default().iter();
                let names = roots.filter_map(|r| r.get("filename")?.as_str());
                for name in names.filter(|n| !n.trim().is_empty()) {
                    let root = self.sheet_file(name.trim(), project, project);
                    sheets.extend(root.map(|r| (r, file.clone())));
                }
            }
            if project == self.folder {
                for open in &self.open {
                    // One that is new has no file yet.
                    let there = self.files.kind(open) == Some(EntryKind::File);
                    let new = || self.files.kind(open).is_none() && changes.exists(open);
                    if is_design(open) && (there || new()) {
                        out.paths.insert(open.clone());
                    }
                }
            }
            self.follow_sheets(project, changes, sheets, &mut out);
        }
        for row in self.rows_in(project, LibraryKind::Symbol, changes)? {
            let own = row.global == project.is_none() && !row.is_table;
            let stock = row.real.as_ref().is_some_and(|p| self.is_stock(p));
            let path = row
                .path
                .filter(|p| own && !stock && ends_with(p, "kicad_sym"));
            let is_folder = |p: &PathBuf| self.files.kind(p) == Some(EntryKind::Folder);
            out.paths
                .extend(path.filter(|p| !is_folder(p) && changes.exists(p)));
        }
        Ok(out)
    }

    /// Adds the sheets that the sheets found so far name. `named` are further ones with the file that
    /// names them.
    fn follow_sheets(
        &self,
        project: &Path,
        changes: &ChangeSet<'f>,
        mut named: Vec<(PathBuf, PathBuf)>,
        out: &mut Files,
    ) {
        let is_sheet = |p: &&PathBuf| !ends_with(p, "kicad_pcb");
        let mut todo: Vec<_> = out.paths.iter().filter(is_sheet).cloned().collect();
        let mut seen: BTreeSet<_> = out.paths.iter().map(|p| self.files.real(p)).collect();
        loop {
            for (file, by) in named.drain(..) {
                if out.paths.contains(&file) || !seen.insert(self.files.real(&file)) {
                    continue;
                }
                // Not a device or a folder, which could not be read to its end.
                let there = match self.files.kind(&file) {
                    Some(kind) => kind == EntryKind::File,
                    None => changes.exists(&file),
                };
                if there {
                    out.paths.insert(file.clone());
                    todo.push(file);
                } else {
                    out.missed.insert(format!(
                        "{} names the sheet {}, which is missing",
                        by.display(),
                        file.display()
                    ));
                }
            }
            let Some(parent) = todo.pop() else { return };
            // The search says when a file cannot be read.
            let text = changes.text(&parent).ok().flatten().unwrap_or_default();
            let folder = parent.parent().unwrap_or(project);
            for (_, name) in sheet_names(&text).unwrap_or_default() {
                match self.sheet_file(&name, folder, project) {
                    _ if name.trim().is_empty() => {}
                    Some(file) => named.push((file, parent.clone())),
                    None => {
                        out.missed.insert(format!(
                            "{} names the sheet {name}, whose place has unknown variables",
                            parent.display()
                        ));
                    }
                }
            }
        }
    }

    /// The projects in their order, and then the global table.
    pub(super) fn contexts(
        &self,
        kind: LibraryKind,
        changes: &ChangeSet<'f>,
    ) -> Result<Vec<Context>, Error> {
        let projects = self.projects.iter().cloned().map(Some).chain([None]);
        projects
            .map(|project| {
                let rows = self.rows_in(project.as_deref(), kind, changes)?;
                Ok(Context { project, rows })
            })
            .collect()
    }

    /// The uses that fit, in all projects and the global symbol libraries.
    pub(super) fn uses_in(
        &self,
        kind: LibraryKind,
        changes: &ChangeSet<'f>,
        fits: Fits<'_>,
    ) -> Result<Uses, Error> {
        let mut out = Uses::default();
        let mut known: BTreeMap<PathBuf, Vec<Link>> = BTreeMap::new();
        let shared = self.files_of(None, changes)?.paths;
        for (at, context) in self.contexts(kind, changes)?.into_iter().enumerate() {
            for row in &context.rows {
                let name = &row.row.name;
                if let Some(why) = &row.problem {
                    out.unclear.insert(format!("the table {name}: {why}"));
                } else if row.path.is_none() {
                    out.unclear.insert(format!(
                        "the address of the library {name} in {} has unknown variables",
                        row.table.display()
                    ));
                }
            }
            let mut files = shared.clone();
            if let Some(project) = &context.project {
                let own = self.files_of(Some(project), changes)?;
                files.extend(own.paths);
                out.missed.extend(own.missed);
            }
            for file in files {
                let missed = &mut out.missed;
                let links = known.entry(file.clone()).or_insert_with(|| {
                    let text = changes.text(&file).map_err(|e| e.to_string());
                    let links = text.and_then(|text| {
                        let links = links(&text.unwrap_or_default());
                        links.map_err(|e| format!("{}: {e}", file.display()))
                    });
                    links.unwrap_or_else(|why| {
                        missed.insert(why);
                        Vec::new()
                    })
                });
                for link in links {
                    let Some((nickname, item)) = link.id.split_once(':') else {
                        continue;
                    };
                    let mut rows = context.rows.iter().filter(|r| !r.is_table);
                    let row = rows.find(|r| r.row.name == nickname && link.kind == kind);
                    if let Some(row) = row.filter(|r| fits(r, item)) {
                        let own = context.project.is_some() && !shared.contains(&file);
                        out.all.push(Use {
                            file: file.clone(),
                            link: link.clone(),
                            project: own.then_some(at),
                            library: row.real.clone(),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// Where a library, or one item of it, is used in the projects and in the global symbol libraries that are
    /// not KiCad's own: placed symbols, their footprint fields, footprints on boards, and the footprints of
    /// symbols in libraries. Designs with unsaved changes count as they are open.
    ///
    /// # Errors
    /// When no table lists the library or a table cannot be read.
    pub fn uses(
        &self,
        kind: LibraryKind,
        library: &str,
        item: Option<&str>,
    ) -> Result<LibraryUses, Error> {
        let open = self.as_open();
        let row = self.row(kind, library, &open)?;
        let same = |r: &ResolvedRow, i: &str| {
            let known = row.real.is_some() && r.real == row.real && !row.is_table;
            (known || r.is_from(&row)) && item.is_none_or(|item| item == i)
        };
        let uses = self.uses_in(kind, &open, &same)?;
        Ok(LibraryUses {
            uses: uses.grouped(),
            not_searched: uses.missed.into_iter().chain(uses.unclear).collect(),
        })
    }

    /// The uses in the files and in the designs as they are open now.
    pub(super) fn all_uses(&self, kind: LibraryKind, fits: Fits<'_>) -> Result<Uses, Error> {
        let mut out = self.uses_in(kind, &self.changes(), fits)?;
        if !self.unsaved.is_empty() {
            let now = self.uses_in(kind, &self.as_open(), fits)?;
            out.all.extend(now.all);
            out.missed.extend(now.missed);
        }
        Ok(out)
    }

    /// Refuses to take away what designs use, or may use.
    pub(super) fn refuse_used(&self, kind: LibraryKind, fits: Fits<'_>) -> Result<(), Error> {
        let uses = self.all_uses(kind, fits)?;
        if !uses.all.is_empty() {
            return Err(Error::StillUsed(uses.grouped()));
        }
        if !uses.missed.is_empty() {
            return Err(Error::MayBeUsed(uses.missed.into_iter().collect()));
        }
        Ok(())
    }

    /// Refuses what a design uses that has unsaved changes: its file would get the new name, and the
    /// open design keep the old one.
    pub(super) fn refuse_unsaved(&self, kind: LibraryKind, fits: Fits<'_>) -> Result<(), Error> {
        if self.unsaved.is_empty() {
            return Ok(());
        }
        let uses = self.uses_in(kind, &self.as_open(), fits)?;
        let mut uses = uses.all.into_iter();
        match uses.find(|u| self.unsaved.contains_key(&u.file)) {
            Some(of) => Err(Error::Unsaved {
                file: of.file,
                id: of.link.id,
            }),
            None => Ok(()),
        }
    }

    /// Gives the uses in all projects and in the global symbol libraries new ids. Returns the number
    /// of files changed, and adds notes on what keeps the old ids.
    pub(super) fn follow(
        &self,
        kind: LibraryKind,
        changes: &mut ChangeSet<'f>,
        contexts: &[Context],
        new: NewId<'_>,
        notes: &mut Notes,
    ) -> Result<usize, Error> {
        let mut keeps = |file: &Path, why: &str| {
            let why = format!("{} keeps the old name: {why}", file.display());
            let note = Diagnostic::warning("kicad.lib.old-name-kept", why);
            notes.add(note.in_file(file.to_string_lossy()));
        };
        let mut not_searched = BTreeSet::new();
        let shared = self.files_of(None, changes)?.paths;
        let mut changed_files = BTreeSet::new();
        // The last one is the global table, whose libraries are changed first.
        for context in contexts.iter().rev() {
            let rows = &context.rows;
            let left = Cell::new(false);
            let ask = |of: LibraryKind, id: &str| {
                let (nickname, item) = id.split_once(':').filter(|_| of == kind)?;
                let mut all = rows.iter().filter(|r| !r.is_table);
                let id = new(all.find(|r| r.row.name == nickname)?, item, rows)?;
                if id.is_none() {
                    left.set(true);
                }
                id
            };
            let own = match &context.project {
                Some(project) => {
                    let files = self.files_of(Some(project), changes)?;
                    not_searched.extend(files.missed);
                    files.paths
                }
                None => shared.clone(),
            };
            for file in own {
                left.set(false);
                let text = changes.text(&file)?.unwrap_or_default();
                let changed = match relink(&text, ask) {
                    Err(e) if context.project.is_none() => {
                        not_searched.insert(format!("{} was not searched: {e}", file.display()));
                        continue;
                    }
                    changed => changed.map_err(|e| Error::library(file.display(), e))?,
                };
                if let Some(changed) = changed {
                    changes.write(&file, changed);
                    changed_files.insert(file.clone());
                }
                if left.get() {
                    keeps(&file, "its table does not list the new library");
                }
            }
            for file in shared.iter().filter(|_| context.project.is_some()) {
                left.set(false);
                let text = changes.text(file)?.unwrap_or_default();
                let mut links = links(&text).unwrap_or_default().into_iter();
                if links.any(|l| ask(l.kind, &l.id).is_some() || left.get()) {
                    keeps(file, "the global table does not list the library");
                }
            }
        }
        notes.not_searched(not_searched);
        Ok(changed_files.len())
    }
}
