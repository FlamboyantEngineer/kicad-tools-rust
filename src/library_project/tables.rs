//! Where the libraries of a project really are: its own tables, the global ones, and the tables they name.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ecad_model::kicad::KicadPlaces;

use crate::json::Json;
use crate::library::{LibraryError, LibraryKind, TableRow, library_uri, table_rows};

use super::changes::ChangeSet;
use super::files::{EntryKind, plain};
use super::{LibraryProjectError as Error, LibraryWorkspace};

/// How deep tables may name other tables. KiCad's list of its own libraries is one deep.
const MAX_TABLE_DEPTH: usize = 8;

/// The folders of one KiCad. One that is empty is not known. [`Self::places`] makes the places from them;
/// `install::Environment::places` finds those of this computer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KicadFolders {
    /// The first number of the version, such as 10.
    pub version: u32,
    /// The user's settings for this version, with `kicad_common.json` and the global tables.
    pub settings: PathBuf,
    /// KiCad's symbols.
    pub symbols: PathBuf,
    /// KiCad's footprints.
    pub footprints: PathBuf,
    /// KiCad's templates.
    pub templates: PathBuf,
    /// What the plugin and content manager installed, `3rdparty`.
    pub packages: PathBuf,
}

impl KicadFolders {
    /// What the tables of this KiCad and of earlier ones can name. `common` is the text of
    /// `kicad_common.json` in its settings, where a user sets variables. Those of `environment` come first, as
    /// they do for KiCad; on a computer give it `std::env::vars()`.
    ///
    /// ```
    /// use kicad_tools::library_project::KicadFolders;
    ///
    /// let folders = KicadFolders {
    ///     version: 9,
    ///     symbols: "/usr/share/kicad/symbols".into(),
    ///     ..KicadFolders::default()
    /// };
    /// let common = r#"{"environment": {"vars": {"TEAM": "/work/team"}}}"#;
    /// let places = folders.places(Some(common), []);
    /// assert_eq!(places.variables["KICAD8_SYMBOL_DIR"], "/usr/share/kicad/symbols");
    /// assert_eq!(places.variables["TEAM"], "/work/team");
    /// ```
    pub fn places(
        &self,
        common: Option<&str>,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> KicadPlaces {
        let mut variables = BTreeMap::new();
        for (suffix, folder) in [
            ("SYMBOL_DIR", &self.symbols),
            ("FOOTPRINT_DIR", &self.footprints),
            ("TEMPLATE_DIR", &self.templates),
            ("3RD_PARTY", &self.packages),
        ] {
            if folder.as_os_str().is_empty() {
                continue;
            }
            for version in 6..=self.version {
                let folder = folder.to_string_lossy().into_owned();
                variables.insert(format!("KICAD{version}_{suffix}"), folder);
            }
        }
        let common = common.and_then(Json::parse);
        let own = common
            .as_ref()
            .and_then(|c| c.path(&["environment", "vars"]));
        let own = own.map(Json::members).unwrap_or_default().iter();
        variables.extend(own.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))));
        variables.extend(environment);
        let stock = [&self.symbols, &self.footprints, &self.templates];
        // Only the workspace knows whether a root without a drive names a place.
        KicadPlaces {
            used_settings: Some(self.settings.clone()).filter(|p| p.has_root()),
            stock: stock
                .into_iter()
                .filter(|p| p.has_root())
                .cloned()
                .collect(),
            variables,
            ..KicadPlaces::default()
        }
    }
}

/// A row of a table that counts for a project: a library, or another table.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedRow {
    /// The row as the table has it.
    pub row: TableRow,
    /// The table that holds the row.
    pub table: PathBuf,
    /// Whether it comes from the global table.
    pub global: bool,
    /// The library's file or folder, whether it is there or not. `None` when the address has unknown
    /// variables.
    pub path: Option<PathBuf>,
    /// The same without links, to compare places by.
    pub real: Option<PathBuf>,
    /// Whether the row names a table of libraries. The libraries of that one follow.
    pub is_table: bool,
    /// Why the table that the row names could not be read.
    pub problem: Option<String>,
    /// The rows that lead to the table, each with the table that holds it.
    under: Vec<(PathBuf, String)>,
}

impl ResolvedRow {
    /// Whether it is that row, or comes from the table that row names.
    pub(super) fn is_from(&self, other: &Self) -> bool {
        let same = |t: &Path, n: &str| t == other.table && n == other.row.name;
        if other.is_table {
            (self.is_table && same(&self.table, &self.row.name))
                || self.under.iter().any(|(t, n)| same(t, n))
        } else {
            !self.is_table && same(&self.table, &self.row.name)
        }
    }

    /// The library's file or folder, which has to be there.
    pub(super) fn place(&self, changes: &ChangeSet<'_>) -> Result<PathBuf, Error> {
        let name = &self.row.name;
        if self.is_table {
            return Err(Error::IsTable(name.clone()));
        }
        let path = self.path.clone();
        let path = path.ok_or_else(|| Error::UnknownPlace(name.clone()))?;
        if !changes.exists(&path) {
            return Err(Error::Missing(path));
        }
        Ok(path)
    }
}

/// The library a table lists by this name, or the table.
pub(super) fn pick<'r>(rows: &'r [ResolvedRow], name: &str) -> Result<&'r ResolvedRow, Error> {
    let library = rows.iter().find(|r| !r.is_table && r.row.name == name);
    library
        .or_else(|| rows.iter().find(|r| r.row.name == name))
        .ok_or_else(|| {
            let unread = rows.iter();
            let unread = unread.filter_map(|r| Some((r.row.name.clone(), r.problem.clone()?)));
            Error::NotListed {
                name: name.to_owned(),
                unread: unread.collect(),
            }
        })
}

/// Reads a table with the tables it names.
struct Tables<'a, 'f> {
    place: &'a LibraryWorkspace<'f>,
    project: Option<&'a Path>,
    global: bool,
    kind: LibraryKind,
    changes: &'a ChangeSet<'f>,
    /// Each table counts once, so that tables that name each other come to an end.
    seen: BTreeSet<PathBuf>,
    /// A newly enabled row replaces the disabled one at the same position.
    libraries: BTreeMap<String, usize>,
    out: Vec<ResolvedRow>,
}

impl Tables<'_, '_> {
    fn table(
        &mut self,
        table: &Path,
        text: &str,
        under: &[(PathBuf, String)],
    ) -> Result<(), LibraryError> {
        let files = self.place.files;
        self.seen.insert(files.real(table));
        let rows = table_rows(text, self.kind)?;
        for row in rows {
            let is_table = row.kind.eq_ignore_ascii_case("table");
            let at = self.out.len();
            let index = if is_table {
                at
            } else {
                *self.libraries.entry(row.name.clone()).or_insert(at)
            };
            if let Some(previous) = self.out.get(index)
                && (!previous.row.disabled || row.disabled)
            {
                continue;
            }
            let path = self.place.expand(&row.uri, self.project);
            let resolved = ResolvedRow {
                table: table.to_owned(),
                row,
                global: self.global,
                real: path.as_deref().map(|p| files.real(p)),
                path,
                under: under.to_vec(),
                is_table,
                problem: None,
            };
            if let Some(hidden) = self.out.get_mut(index) {
                *hidden = resolved;
                continue;
            }
            self.out.push(resolved);
            if is_table {
                let path = self.out[at].path.clone();
                let mut under_it = under.to_vec();
                under_it.push((table.to_owned(), self.out[at].row.name.clone()));
                let problem = self.inner(path.as_deref(), &under_it).err();
                if let Some(row) = self.out.get_mut(at) {
                    row.problem = problem;
                }
            }
        }
        Ok(())
    }

    /// A table that a row names, or why it cannot be read.
    fn inner(&mut self, path: Option<&Path>, under: &[(PathBuf, String)]) -> Result<(), String> {
        let path = path.ok_or("its address has unknown variables")?;
        if self.seen.contains(&self.place.files.real(path)) {
            return Ok(());
        }
        if under.len() > MAX_TABLE_DEPTH {
            return Err(format!("tables name each other {MAX_TABLE_DEPTH} deep"));
        }
        let text = self.changes.needs_text(path).map_err(|e| e.to_string())?;
        self.table(path, &text, under)
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

impl<'f> LibraryWorkspace<'f> {
    /// The libraries that the project in this folder knows, with the tables that are named in its tables. Its
    /// own come first and hide global ones of the same name, except by a row that is switched off. Without a project, those of the global table.
    ///
    /// # Errors
    /// When the table of the project or the global one cannot be read. What is wrong with a table that another
    /// one names is [`ResolvedRow::problem`].
    pub fn rows(
        &self,
        project: Option<&Path>,
        kind: LibraryKind,
    ) -> Result<Vec<ResolvedRow>, Error> {
        self.rows_in(project, kind, &self.changes())
    }

    pub(super) fn rows_in(
        &self,
        project: Option<&Path>,
        kind: LibraryKind,
        changes: &ChangeSet<'f>,
    ) -> Result<Vec<ResolvedRow>, Error> {
        let mut read = Tables {
            place: self,
            project,
            global: false,
            kind,
            changes,
            seen: BTreeSet::new(),
            libraries: BTreeMap::new(),
            out: Vec::new(),
        };
        let own = project
            .filter(|p| self.files.is_full(p))
            .map(|p| p.join(kind.table_name()));
        for (table, global) in own
            .map(|t| (t, false))
            .into_iter()
            .chain(self.global_table(kind).map(|t| (t, true)))
        {
            read.global = global;
            read.seen.clear();
            if let Some(text) = changes.text(&table)? {
                read.table(&table, &text, &[])
                    .map_err(|e| Error::library(table.display(), e))?;
            }
        }
        Ok(read.out)
    }

    /// The global table, when the places have one.
    pub(super) fn global_table(&self, kind: LibraryKind) -> Option<PathBuf> {
        let settings = self.places.used_settings.as_ref()?;
        Some(settings.join(kind.table_name()))
    }

    pub(super) fn row(
        &self,
        kind: LibraryKind,
        name: &str,
        changes: &ChangeSet<'f>,
    ) -> Result<ResolvedRow, Error> {
        pick(&self.rows_in(Some(&self.folder), kind, changes)?, name).cloned()
    }

    /// The file or folder of a library that the project knows by this name, which has to be there.
    ///
    /// # Errors
    /// When no table lists it, a variable of its address is not known, or nothing is at its place.
    pub fn library(&self, kind: LibraryKind, name: &str) -> Result<PathBuf, Error> {
        let changes = self.changes();
        self.row(kind, name, &changes)?.place(&changes)
    }

    /// The place a table's address names.
    fn expand(&self, uri: &str, project: Option<&Path>) -> Option<PathBuf> {
        let path = PathBuf::from(self.fill(uri, project)?);
        self.files.is_full(&path).then(|| self.path(path))
    }

    /// `path` as a table writes it, so that the project can move with its libraries.
    pub(super) fn uri_of(path: &Path, global: bool, project: &Path) -> String {
        let path = path.to_string_lossy();
        if global {
            path.replace('\\', "/")
        } else {
            library_uri(&project.to_string_lossy(), &path)
        }
    }

    /// Whether a library of this kind is at a place.
    pub(super) fn is_library(&self, kind: LibraryKind, path: &Path) -> bool {
        let wanted = match kind {
            LibraryKind::Symbol => EntryKind::File,
            LibraryKind::Footprint => EntryKind::Folder,
        };
        self.files.kind(path) == Some(wanted)
    }

    /// The path of a library to make or list, which has to end as one does.
    pub(super) fn library_path(&self, kind: LibraryKind, path: &Path) -> Result<PathBuf, Error> {
        let path = self.path(path);
        let wanted = kind.extension();
        if !super::files::ends_with(&path, wanted) {
            return Err(Error::WrongEnding { path, wanted });
        }
        Ok(path)
    }

    /// A path from the project's folder, which the caller may name by a link.
    pub fn path(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        let path = if self.files.is_full(path) {
            plain(path)
        } else {
            plain(&self.folder.join(path))
        };
        match path.strip_prefix(&self.given) {
            Ok(inside) if self.files.is_full(&self.given) => plain(&self.folder.join(inside)),
            _ => path,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-LIBPROJ-1.2
    #[cfg(windows)]
    #[test]
    fn a_root_without_a_drive_belongs_to_the_map_only() {
        use crate::library_project::{Disk, EditOptions};

        let folders = KicadFolders {
            settings: "/cfg".into(),
            ..KicadFolders::default()
        };
        let places = folders.places(None, []);
        let disk = LibraryWorkspace::new(&Disk, "/w/p", places.clone());
        let edit = disk.ready(disk.changes(), EditOptions::default());
        assert!(matches!(edit, Err(Error::NoProject)));
        assert_eq!(disk.global_table(LibraryKind::Footprint), None);
        assert_eq!(disk.expand("/parts.pretty", None), None);

        let files = BTreeMap::new();
        let map = LibraryWorkspace::new(&files, "C:/design", places);
        assert_eq!(
            map.global_table(LibraryKind::Footprint),
            Some(PathBuf::from("/cfg/fp-lib-table"))
        );
        assert_eq!(map.path("/w/p"), Path::new("/w/p"));
        assert_eq!(map.path("w/p"), Path::new("C:/design/w/p"));
    }

    #[test]
    fn a_table_address_moves_with_the_project() {
        let project = Path::new("/work/designs/board");
        let of = |path: &str| LibraryWorkspace::uri_of(Path::new(path), false, project);
        assert_eq!(
            of("/work/designs/board/lib/a.pretty"),
            "${KIPRJMOD}/lib/a.pretty"
        );
        assert_eq!(
            of("/work/designs/libs/a.pretty"),
            "${KIPRJMOD}/../libs/a.pretty"
        );
        assert_eq!(of("/elsewhere/a.pretty"), "/elsewhere/a.pretty");
        let path = Path::new("/work/designs/board/a.pretty");
        let global = LibraryWorkspace::uri_of(path, true, project);
        assert_eq!(global, "/work/designs/board/a.pretty");
    }
}
