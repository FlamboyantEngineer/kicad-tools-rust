//! Which designs there are among many files, and opening one of them.

use std::collections::{BTreeMap, BTreeSet};

use ecad_model::files::{FoundDesign, FoundKind, Loaded, PathList, SourceFiles, Tracked};
use ecad_model::{Design, SourceFormat};

use crate::files::{FileKind, file_name, is_backup, stem};
use crate::{
    Error, ReadBoard, ReadOptions, library, project_files, read_any_with, read_bytes, sch,
};

/// Finds the designs and libraries of KiCad in a folder, an archive or an upload. `paths` are all its files, with `/`
/// between folders; what is not KiCad's is passed over, so other readers can look through the same list.
/// [`open_design`] opens what was found.
///
/// - A project has its board and all its sheets.
/// - A board or a root sheet without a project file has the files that belong to it. A sheet that another one
///   places is part of that design.
/// - A `.pretty` folder is one library, and so is a `.kicad_sym`.
/// - A `.kicad_mod` in any other folder is a document.
///
/// Projects come first, then the rest, each in the order of their paths. What KiCad keeps for itself
/// ([`is_backup`]) is left out. `files` is asked for projects and sheets only. One that cannot be read
/// counts as empty here, and opening it tells why.
///
/// # Examples
///
/// ```
/// use ecad_model::files::{Folder, FoundKind};
/// use kicad_tools::{DesignOptions, find_designs, open_design};
///
/// let mut folder = Folder::new("docs/samples");
/// let found = find_designs(&folder.paths()?, &mut folder);
/// let names: Vec<_> = found.iter().map(|d| (d.name.as_str(), d.kind)).collect();
/// assert_eq!(names, [
///     ("sensor-module", FoundKind::Project),
///     ("parts.kicad_sym", FoundKind::Library),
///     ("parts.pretty", FoundKind::Library),
/// ]);
/// let project = open_design(&found[0], &mut folder, &DesignOptions::default())?;
/// assert!(project.design.board.is_some() && project.design.schematic.is_some());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn find_designs<P: AsRef<str>>(paths: &[P], files: &mut dyn SourceFiles) -> Vec<FoundDesign> {
    // Both are asked of one source, so the projects are read first.
    let mut projects = BTreeMap::new();
    for path in paths.iter().map(AsRef::as_ref) {
        if FileKind::of(path) == Some(FileKind::Project)
            && !is_backup(path)
            && let Ok(Some(bytes)) = files.read(path)
        {
            projects.insert(path, bytes.into_owned());
        }
    }
    let sheets_in = |path: &str| match files.read(path) {
        Ok(bytes) => bytes.map(|bytes| sch::sheet_files(&String::from_utf8_lossy(&bytes))),
        Err(_) => Some(Vec::new()),
    };
    find_designs_with(paths, |path| projects.remove(path), sheets_in)
}

/// [`find_designs`] for a program that looks again after each change and keeps what it knows of the files.
///
/// `project` gives the content of a `.kicad_pro`. `sheets_in` gives what [`sheet_files`](sch::sheet_files) gives for the
/// sheet at a path, or `None` when it is not there. Both are asked for paths as `paths` spells them.
pub fn find_designs_with<
    P: AsRef<str>,
    B: AsRef<[u8]>,
    N: AsRef<str>,
    L: IntoIterator<Item = N>,
>(
    paths: &[P],
    mut project: impl FnMut(&str) -> Option<B>,
    mut sheets_in: impl FnMut(&str) -> Option<L>,
) -> Vec<FoundDesign> {
    let known: BTreeSet<(&str, FileKind)> = paths
        .iter()
        .map(AsRef::as_ref)
        .filter(|path| !is_backup(path))
        .filter_map(|path| Some((path, FileKind::of(path)?)))
        .collect();
    let of_kind = |wanted: FileKind| {
        let known = known.iter().filter(move |(_, kind)| *kind == wanted);
        known.map(|(path, _)| *path)
    };
    let mut paths_by_name = None;
    let mut files_of = |path: &str, project: Option<&[u8]>| {
        let list = paths_by_name.get_or_insert_with(|| PathList::new(paths));
        // Projects and boards are considered before loose sheets. A board beside
        // a remaining sheet already belongs to a different design.
        let board = |board: &str| {
            FileKind::of(path) != Some(FileKind::Schematic) && list.find(board).is_some()
        };
        let sheets = |sheet: &str| sheets_in(list.find(sheet)?);
        let found = project_files(path, project, board, sheets);
        let mut seen = BTreeSet::new();
        let files = found.board.into_iter().chain(found.sheets);
        let files = files.filter_map(|file| list.find(&file));
        files.filter(|file| seen.insert(*file)).collect::<Vec<_>>()
    };

    let mut out = Vec::new();
    let mut covered = BTreeSet::new();
    for path in of_kind(FileKind::Project) {
        let content = project(path);
        let files = files_of(path, content.as_ref().map(AsRef::as_ref));
        covered.extend(files.iter().copied());
        out.push(found(FoundKind::Project, path, stem(path), &files));
    }

    let mut roots: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in of_kind(FileKind::Board).chain(of_kind(FileKind::Schematic)) {
        if covered.contains(path) {
            continue;
        }
        let mut files = files_of(path, None);
        if !files.contains(&path) {
            files.push(path);
        }
        // An earlier sheet can turn out to be below this one.
        for file in &files {
            roots.remove(file);
        }
        covered.extend(files.iter().copied());
        roots.insert(path, files);
    }
    for (path, files) in roots {
        out.push(found(
            FoundKind::WithoutProject,
            path,
            file_name(path),
            &files,
        ));
    }

    let mut folders: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in of_kind(FileKind::Footprint) {
        match footprint_folder(path) {
            Some(folder) => folders.entry(folder).or_default().push(path),
            None => out.push(found(FoundKind::Document, path, file_name(path), &[path])),
        }
    }
    for (path, files) in folders {
        out.push(found(FoundKind::Library, path, file_name(path), &files));
    }
    for path in of_kind(FileKind::SymbolLibrary) {
        out.push(found(FoundKind::Library, path, file_name(path), &[path]));
    }
    out.sort_by(|a, b| {
        let key = |d: &FoundDesign| d.kind != FoundKind::Project;
        (key(a), &a.path).cmp(&(key(b), &b.path))
    });
    out
}

/// The `.pretty` folder that the footprint at `path` is in.
fn footprint_folder(path: &str) -> Option<&str> {
    let (folder, _) = path.rsplit_once('/')?;
    let (_, ending) = file_name(folder).rsplit_once('.')?;
    ending.eq_ignore_ascii_case("pretty").then_some(folder)
}

fn found(kind: FoundKind, path: &str, name: &str, files: &[&str]) -> FoundDesign {
    FoundDesign {
        format: SourceFormat::KiCad,
        kind,
        path: path.to_owned(),
        name: name.to_owned(),
        files: files.iter().map(|&file| file.to_owned()).collect(),
    }
}

/// How much [`open_design`] reads. By default everything is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignOptions {
    /// How boards and footprints are read, including each footprint of a library.
    pub read: ReadOptions,
    /// Whether the board is read when there is a schematic too. Without it, a project is quick to list: its board, often
    /// the largest file by far, is not asked for.
    pub board: bool,
}

impl Default for DesignOptions {
    fn default() -> Self {
        Self {
            read: ReadOptions::default(),
            board: true,
        }
    }
}

/// Opens a design or library that [`find_designs`] found, with the reader for it.
///
/// `files` is asked for the paths that it was found by, and for files beside them that a project can have.
/// [`Loaded`], the diagnostics and the sheets name their files by these paths too. A footprint of a
/// folder that cannot be read is a diagnostic.
///
/// # Errors
///
/// When the file is not there, cannot be read or is not KiCad's; for a project as
/// [`read_project_from`](crate::read_project_from).
///
/// # Examples
///
/// ```
/// use ecad_model::files::Folder;
/// use kicad_tools::{DesignOptions, find_designs, open_design};
///
/// let mut folder = Folder::new("docs");
/// let found = find_designs(&folder.paths()?, &mut folder);
/// // For a list of the sheets.
/// let options = DesignOptions { board: false, ..DesignOptions::default() };
/// let project = open_design(&found[0], &mut folder, &options)?;
/// assert!(project.design.board.is_none());
/// let sheets = project.design.schematic.unwrap().sheets;
/// assert_eq!(sheets[0].file_name, "samples/sensor-module.kicad_sch");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn open_design(
    found: &FoundDesign,
    files: &mut dyn SourceFiles,
    options: &DesignOptions,
) -> Result<Loaded, Error> {
    let path = found.path.as_str();
    let kind = FileKind::of(path);
    if kind == Some(FileKind::Schematic) {
        // A project of the same name can list other roots. Opening it would
        // silently substitute its hierarchy for the one selected.
        return found.load_project(files, |files| sch::read_from(path, files));
    }
    if let Some(FileKind::Project | FileKind::Board) = kind {
        let board = if options.board {
            ReadBoard::Always
        } else {
            ReadBoard::WithoutSchematic
        };
        return found.load_project(files, |files| {
            crate::read_project_dyn(path, board, &options.read, files)
        });
    }
    let mut files = Tracked::new(files);
    if kind.is_none() && found.kind == FoundKind::Library {
        let mut design = Design::new(SourceFormat::KiCad, &found.name);
        // Keep file access errors after the diagnostics of the footprints themselves.
        let mut unreadable = Vec::new();
        for file in &found.files {
            match files.read(file) {
                Ok(Some(bytes)) => {
                    library::add_footprint_file(&mut design, file, &bytes, &options.read);
                }
                Ok(None) => {}
                Err(why) => unreadable.push(library::unreadable_footprint(file, &why)),
            }
        }
        design.diagnostics.append(&mut unreadable);
        return Ok(files.loaded(design));
    }
    let failed = |error| Error::Io(path.to_owned(), error);
    let bytes = files.read(path).map_err(failed)?;
    let bytes = bytes.ok_or_else(|| failed(std::io::ErrorKind::NotFound.into()))?;
    let design = read_bytes(path, &bytes, |text| {
        read_any_with(file_name(path), text, &options.read)
    })?;
    Ok(files.loaded(design))
}
