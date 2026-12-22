//! Tools that change the library files and tables of the open project, and the designs that use them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::library::{
    self, LibraryError, LibraryKind, Link, SymbolCopy, TableRow, change_table_row, put_table_row,
    relink, table_rows,
};
use crate::sexpr::{Node, parse};
use crate::write::{SYMBOL_VERSION, quote};

use super::super::{ApiError, Client, Document, LibraryScope, LibraryType, Schematic};
use super::files::{BACKUPS, Changes, backups, plain, restore};
use super::{Args, Effect, Entry, Toolbox, fits, invalid, is_board, library_id, page};

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "find_library_uses",
        description: "Where a library, or one item of it, is used: placed symbols, their footprint fields, footprints on boards, and the footprints that a project's own symbols come with. Looks through the files of the open project, with its unsaved changes, and of further projects.",
        effect: Effect::Reads,
        properties: r#"
            "kind": {"enum": ["symbol", "footprint"]},
            "library": {"type": "string", "description": "A library's name, or an item such as Device:R."},
            "projects": {"type": "array", "items": {"type": "string"}, "description": "Further .kicad_pro files, or folders to look for them in. From the open project's folder; .. is allowed."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &["kind", "library"],
        run: find_uses,
    },
    Entry {
        name: "manage_library",
        description: "Change a library as a whole: create an empty one and list it; add an existing one to the table; rename it with all uses; move its file or folder; set_path points the table elsewhere; remove takes it out of the table; delete also deletes its files. Everything is backed up. A design that has to change must be saved, and KiCad opens it again. A changed table counts once the project is opened again.",
        effect: Effect::Writes,
        properties: r#"
            "action": {"enum": ["create", "add", "rename", "move", "set_path", "remove", "delete"]},
            "kind": {"enum": ["symbol", "footprint"]},
            "library": {"type": "string", "description": "Its name in the library table."},
            "new_name": {"type": "string", "description": "For rename."},
            "path": {"type": "string", "description": "A .kicad_sym file or .pretty folder, for create, add, move and set_path. From the project's folder; .. is allowed."},
            "scope": {"enum": ["project", "global"], "description": "The table for create and add. Default project."},
            "projects": {"type": "array", "items": {"type": "string"}, "description": "Further projects whose tables and designs follow: .kicad_pro files, or folders to look for them in."},
            "ignore_uses": {"type": "boolean", "description": "Remove or delete a library that designs still use. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &["action", "kind", "library"],
        run: manage_library,
    },
    Entry {
        name: "manage_library_items",
        description: "Copy, move, rename or delete symbols or footprints in libraries. Move to another name renames. The designs that use a moved item follow; a copy leaves them unless update_uses. Everything is backed up. A design that has to change must be saved, and KiCad opens it again.",
        effect: Effect::Writes,
        properties: r#"
            "action": {"enum": ["copy", "move", "delete"]},
            "kind": {"enum": ["symbol", "footprint"]},
            "items": {"type": "array", "items": {"type": "object", "properties": {
                "id": {"type": "string", "description": "Such as Device:R."},
                "to": {"type": "string", "description": "The new id, for copy and move. Its library has to be in the table."}
            }, "required": ["id"]}},
            "update_uses": {"type": "boolean", "description": "Give the designs the new ids. Default true for move, false for copy."},
            "projects": {"type": "array", "items": {"type": "string"}, "description": "Further projects whose designs follow: .kicad_pro files, or folders to look for them in."},
            "ignore_uses": {"type": "boolean", "description": "Delete items that designs still use. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &["action", "kind", "items"],
        run: manage_items,
    },
    Entry {
        name: "restore_library_backup",
        description: "Bring back the files that manage_library or manage_library_items changed. Without backup, lists the backups. A restore is backed up too.",
        effect: Effect::Writes,
        properties: r#"
            "backup": {"type": "string", "description": "The backup such a tool gave."},
            "force": {"type": "boolean", "description": "Also when files changed since. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &[],
        run: |kicad, args| {
            let place = Place::new(kicad, args)?;
            let Some(backup) = args.text("backup")? else {
                return Ok(json!({ "backups": backups(&place.folder) }));
            };
            let force = args.flag("force")?.unwrap_or(false);
            let changes = restore(&place.folder, backup, force)?;
            place.finish(args, changes, &format!("restore {backup}"), json!({}))
        },
    },
    Entry {
        name: "compare_footprints",
        description: "Compare the footprints of one library with those of the same names in another, such as KiCad's own: identical files, the same content, what differs (pads, drawing, texts, models, settings), or missing there.",
        effect: Effect::Reads,
        properties: r#"
            "library": {"type": "string"},
            "with": {"type": "string", "description": "The other library's name in the table, or the path of a .pretty folder."},
            "query": {"type": "string", "description": "Part of a footprint's name, or a pattern with * and ?."},
            "offset": {"type": "integer"},
            "limit": {"type": "integer", "description": "Default 100."}"#,
        required: &["library", "with"],
        run: compare,
    },
];

impl From<LibraryError> for ApiError {
    fn from(e: LibraryError) -> Self {
        Self::Invalid(e.to_string())
    }
}

fn kind(args: &Args) -> Result<LibraryKind, ApiError> {
    match args.needs_text("kind")? {
        "symbol" => Ok(LibraryKind::Symbol),
        "footprint" => Ok(LibraryKind::Footprint),
        _ => Err(invalid("kind is symbol or footprint")),
    }
}

/// The open project, the others a call names, and where KiCad keeps things.
pub(super) struct Place {
    documents: Vec<Document>,
    clients: Vec<Client>,
    folder: PathBuf,
    /// The folders of all projects, the open one first.
    projects: Vec<PathBuf>,
    /// KiCad's own libraries.
    stock: Vec<PathBuf>,
    settings: PathBuf,
    variables: BTreeMap<String, String>,
}

/// A library in a table.
struct Row {
    table: PathBuf,
    name: String,
    global: bool,
    /// The library's file or folder. `None` when the address has unknown variables.
    path: Option<PathBuf>,
}

/// Something in a file that uses a library item.
struct Use {
    file: PathBuf,
    link: Link,
}

impl Place {
    pub(super) fn new(kicad: &Toolbox, args: &Args) -> Result<Self, ApiError> {
        let mut documents = kicad.find("DOCTYPE_PCB")?;
        documents.extend(kicad.find("DOCTYPE_SCHEMATIC")?);
        let folder = |d: &Document| plain(&d.folder());
        let first = documents
            .first()
            .ok_or_else(|| ApiError::NotRunning("no board or schematic is open".into()))?;
        let folder_of_first = folder(first);
        if documents.iter().any(|d| folder(d) != folder_of_first) {
            return Err(invalid("projects in different folders are open; close one"));
        }
        let client = first.client();
        let paths: BTreeMap<_, _> = client.paths()?.into_iter().collect();
        let path = |kind: &str| paths.get(kind).cloned().unwrap_or_default();
        let settings = path("PATH_USER_SETTINGS");
        let mut variables = BTreeMap::new();
        for (suffix, kind) in [
            ("SYMBOL_DIR", "PATH_STOCK_SYMBOLS"),
            ("FOOTPRINT_DIR", "PATH_STOCK_FOOTPRINTS"),
        ] {
            for version in 6..=client.version()?.major {
                let stock = path(kind).to_string_lossy().into_owned();
                variables.insert(format!("KICAD{version}_{suffix}"), stock);
            }
        }
        variables.extend(std::env::vars().filter(|(k, _)| k.starts_with("KICAD")));
        let common = std::fs::read(settings.join("kicad_common.json")).unwrap_or_default();
        let common: Json = serde_json::from_slice(&common).unwrap_or_default();
        let own = common["environment"]["vars"].as_object().into_iter();
        variables.extend(
            own.flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))),
        );

        let mut projects = vec![folder_of_first.clone()];
        for given in args.texts("projects")? {
            let given = plain(&folder_of_first.join(given));
            let mut found = BTreeSet::new();
            if given.extension().is_some_and(|e| e == "kicad_pro") && given.is_file() {
                found.extend(given.parent().map(Path::to_owned));
            } else {
                projects_in(&given, 4, &mut found);
            }
            if found.is_empty() {
                return Err(invalid(format!("no project in {}", given.display())));
            }
            projects.extend(found);
        }
        let mut seen = BTreeSet::new();
        projects.retain(|p| seen.insert(p.clone()));
        let stock = ["PATH_STOCK_SYMBOLS", "PATH_STOCK_FOOTPRINTS"].map(|kind| plain(&path(kind)));
        Ok(Self {
            documents,
            clients: kicad.clients.clone(),
            folder: folder_of_first,
            projects,
            stock: stock.into(),
            settings,
            variables,
        })
    }

    fn table(&self, project: Option<&Path>, kind: LibraryKind) -> PathBuf {
        project.unwrap_or(&self.settings).join(kind.table_name())
    }

    /// A path with its variables filled in.
    fn expand(&self, uri: &str, project: &Path) -> Option<PathBuf> {
        let mut out = String::new();
        let mut rest = uri;
        while let Some((before, after)) = rest.split_once("${") {
            let (name, after) = after.split_once('}')?;
            out.push_str(before);
            if name == "KIPRJMOD" {
                out.push_str(&project.to_string_lossy());
            } else {
                out.push_str(self.variables.get(name)?);
            }
            rest = after;
        }
        out.push_str(rest);
        let path = PathBuf::from(out);
        path.is_absolute().then(|| plain(&path))
    }

    /// The libraries a project knows; its own come first and hide global ones of the same name.
    fn rows(
        &self,
        project: &Path,
        kind: LibraryKind,
        changes: &Changes,
    ) -> Result<Vec<Row>, ApiError> {
        let mut out: Vec<Row> = Vec::new();
        for of in [Some(project), None] {
            let table = self.table(of, kind);
            let Some(text) = changes.text(&table)? else {
                continue;
            };
            let rows = table_rows(&text, kind)
                .map_err(|e| invalid(format!("{}: {e}", table.display())))?;
            for row in rows {
                if !out.iter().any(|r| r.name == row.name) {
                    out.push(Row {
                        path: self.expand(&row.uri, project),
                        name: row.name,
                        global: of.is_none(),
                        table: table.clone(),
                    });
                }
            }
        }
        Ok(out)
    }

    fn row(&self, kind: LibraryKind, name: &str, changes: &Changes) -> Result<Row, ApiError> {
        let mut rows = self.rows(&self.folder, kind, changes)?.into_iter();
        rows.find(|r| r.name == name).ok_or_else(|| {
            invalid(format!(
                "neither the project's nor the global table lists a library {name}"
            ))
        })
    }

    /// The library's file or folder, which has to be there.
    pub(super) fn library(
        &self,
        kind: LibraryKind,
        name: &str,
        changes: &Changes,
    ) -> Result<PathBuf, ApiError> {
        let path = self.row(kind, name, changes)?.path;
        let path =
            path.ok_or_else(|| invalid(format!("the address of {name} has unknown variables")))?;
        if !changes.exists(&path) {
            return Err(invalid(format!("{} is missing", path.display())));
        }
        Ok(path)
    }

    /// The design files of a project, and its own symbol libraries.
    fn files(&self, project: &Path, changes: &Changes) -> Result<BTreeSet<PathBuf>, ApiError> {
        let mut out = BTreeSet::new();
        designs_in(project, 8, true, &mut out);
        for row in self.rows(project, LibraryKind::Symbol, changes)? {
            let is_file = |p: &PathBuf| p.extension().is_some_and(|e| e == "kicad_sym");
            out.extend(
                row.path
                    .filter(|p| !row.global && is_file(p) && changes.exists(p)),
            );
        }
        Ok(out)
    }

    /// The uses of a library, or of one item, by file.
    fn uses(
        &self,
        kind: LibraryKind,
        library: &Path,
        item: Option<&str>,
        changes: &Changes,
    ) -> Result<Vec<Use>, ApiError> {
        let mut out = Vec::new();
        for project in &self.projects {
            let rows = self.rows(project, kind, changes)?;
            for file in self.files(project, changes)? {
                let text = changes.text(&file)?.unwrap_or_default();
                let links = library::links(&text)
                    .map_err(|e| invalid(format!("{}: {e}", file.display())))?;
                out.extend(links.into_iter().filter_map(|link| {
                    let (nickname, name) = link.id.split_once(':')?;
                    let row = rows.iter().find(|r| r.name == nickname)?;
                    let fits = link.kind == kind
                        && row.path.as_deref() == Some(library)
                        && item.is_none_or(|i| i == name);
                    fits.then(|| Use {
                        file: file.clone(),
                        link: link.clone(),
                    })
                }));
            }
        }
        Ok(out)
    }

    /// Puts the designs open in KiCad, with their unsaved changes, in place of their files.
    fn with_open(&self, changes: &mut Changes) -> Result<(), ApiError> {
        for document in &self.documents {
            if document.is_modified()? == Some(false) {
                continue;
            }
            if is_board(document) {
                if let Some(path) = document.path() {
                    changes.write(&plain(&path), document.to_text()?);
                }
            } else {
                for (path, text) in Schematic::new(document).files()? {
                    changes.write(&plain(&self.folder.join(path)), text);
                }
            }
        }
        Ok(())
    }

    /// Gives the uses in all projects new ids. `new` gets the path of the library and the item, and
    /// returns the path and item that take its place.
    fn follow(
        &self,
        kind: LibraryKind,
        changes: &mut Changes,
        rows: &[(PathBuf, Vec<Row>)],
        new: &dyn Fn(&Path, &str, &Path) -> Option<String>,
    ) -> Result<usize, ApiError> {
        let mut count = 0;
        for (project, rows) in rows {
            for file in self.files(project, changes)? {
                let text = changes.text(&file)?.unwrap_or_default();
                let find = |of: LibraryKind, id: &str| {
                    let (nickname, name) = id.split_once(':').filter(|_| of == kind)?;
                    let row = rows.iter().find(|r| r.name == nickname)?;
                    new(row.path.as_deref()?, name, project)
                };
                let changed =
                    relink(&text, find).map_err(|e| invalid(format!("{}: {e}", file.display())))?;
                if let Some(changed) = changed {
                    count += 1;
                    changes.write(&file, changed);
                }
            }
        }
        Ok(count)
    }

    fn all_rows(
        &self,
        kind: LibraryKind,
        changes: &Changes,
    ) -> Result<Vec<(PathBuf, Vec<Row>)>, ApiError> {
        let rows = |p: &PathBuf| Ok((p.clone(), self.rows(p, kind, changes)?));
        self.projects.iter().map(rows).collect()
    }

    /// Whether these files may be changed: not those that KiCad came with, far from the project
    /// only when asked, and no design that is open elsewhere or has unsaved changes.
    fn check(&self, args: &Args, changes: &Changes) -> Result<Vec<&Document>, ApiError> {
        let near = self.folder.parent().filter(|p| p.parent().is_some());
        let near = near.unwrap_or(&self.folder);
        let outside = args.flag("outside")?.unwrap_or(false);
        let mut touched = Vec::new();
        for path in changes.paths() {
            if self
                .stock
                .iter()
                .any(|s| s.is_absolute() && path.starts_with(s))
            {
                return Err(invalid(format!(
                    "{} came with KiCad and stays as it is: copy the item to a library of your own",
                    path.display()
                )));
            }
            let table = path.parent() == Some(&self.settings);
            if !outside && !table && !path.starts_with(near) {
                return Err(invalid(format!(
                    "{} is outside {}: outside allows it",
                    path.display(),
                    near.display()
                )));
            }
            if !is_design(path) {
                continue;
            }
            let is_board_file = path.extension().is_some_and(|e| e == "kicad_pcb");
            let open = self.documents.iter().find(|d| {
                let same = d.path().is_some_and(|p| plain(&p) == *path);
                // Any sheet may be part of the open schematic.
                same || (!is_board_file && !is_board(d) && path.starts_with(&self.folder))
            });
            if let Some(open) = open {
                if open.is_modified()? != Some(false) {
                    return Err(invalid(format!(
                        "{} has to change, and the design has unsaved changes: save it first",
                        path.display()
                    )));
                }
                if !touched.iter().any(|d: &&Document| d.spec() == open.spec()) {
                    touched.push(open);
                }
                continue;
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let mut locks = vec![path.with_file_name(format!("~{name}.lck"))];
            if !path.starts_with(&self.folder) {
                // Another KiCad has the whole project open.
                let folder = path.parent().into_iter().flat_map(Path::read_dir).flatten();
                locks.extend(
                    folder
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.to_string_lossy().ends_with(".kicad_pro.lck")),
                );
            }
            if let Some(lock) = locks.iter().find(|l| l.exists()) {
                return Err(invalid(format!(
                    "{} is open in an editor ({}): close it first",
                    path.display(),
                    lock.display()
                )));
            }
        }
        Ok(touched)
    }

    /// Makes the changes, has KiCad read them, and reports.
    fn finish(
        &self,
        args: &Args,
        changes: Changes,
        title: &str,
        mut out: Json,
    ) -> Result<Json, ApiError> {
        let open = self.check(args, &changes)?;
        out["files"] = changes.summary();
        if args.flag("dry_run")? == Some(true) {
            out["applied"] = json!(false);
            return Ok(out);
        }
        let touched: BTreeSet<_> = changes.paths().cloned().collect();
        out["backup"] = json!(changes.apply(&self.folder, title)?);
        out["applied"] = json!(true);
        let mut notes = Vec::new();
        if touched.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == "sym-lib-table" || n == "fp-lib-table")
        }) {
            notes.push(
                "Open the project again in KiCad: it reads the library tables only then."
                    .to_owned(),
            );
        }
        for document in open {
            if let Err(e) = document.revert() {
                notes.push(format!(
                    "{} changed on disk, and KiCad did not open it again: {e}",
                    document.path().unwrap_or_default().display()
                ));
            }
        }
        self.reload(&touched);
        if !notes.is_empty() {
            out["notes"] = json!(notes);
        }
        Ok(out)
    }

    /// Has KiCad read the libraries again whose files changed. One it does not list yet stays out.
    fn reload(&self, touched: &BTreeSet<PathBuf>) {
        for (kind, of) in [
            (LibraryKind::Symbol, LibraryType::Symbol),
            (LibraryKind::Footprint, LibraryType::Footprint),
        ] {
            let rows = self.rows(&self.folder, kind, &Changes::default());
            for row in rows.unwrap_or_default() {
                let Some(path) = &row.path else { continue };
                if !touched.iter().any(|t| t.starts_with(path)) {
                    continue;
                }
                let scope = if row.global {
                    LibraryScope::Global
                } else {
                    LibraryScope::Project
                };
                for client in &self.clients {
                    let _ = client.reload_libraries(of, scope, &[&row.name]);
                }
            }
        }
    }
}

/// `path` as a table writes it, so that the project can move with its libraries.
fn address(path: &Path, global: bool, project: &Path) -> String {
    let text = |p: &Path| p.to_string_lossy().replace('\\', "/");
    if !global {
        for (up, base) in project.ancestors().take(3).enumerate() {
            // Everything is below the root of the file system.
            if base.parent().is_none() {
                break;
            }
            if let Ok(inside) = path.strip_prefix(base) {
                return format!("${{KIPRJMOD}}/{}{}", "../".repeat(up), text(inside));
            }
        }
    }
    text(path)
}

fn is_design(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e == "kicad_sch" || e == "kicad_pcb")
}

/// The entries of a folder that are not hidden, saved copies or links.
fn entries(folder: &Path) -> impl Iterator<Item = (PathBuf, bool)> {
    folder
        .read_dir()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let kind = e.file_type().ok()?;
            let skip = name.starts_with(['.', '~', '_'])
                || name == BACKUPS
                || (kind.is_dir() && name.ends_with("-backups"));
            (!skip && !kind.is_symlink()).then(|| (e.path(), kind.is_dir()))
        })
}

fn has_project(folder: &Path) -> bool {
    entries(folder).any(|(p, _)| p.extension().is_some_and(|e| e == "kicad_pro"))
}

fn projects_in(folder: &Path, depth: usize, out: &mut BTreeSet<PathBuf>) {
    if has_project(folder) {
        out.insert(folder.to_owned());
    }
    if depth > 0 {
        for (path, _) in entries(folder).filter(|(_, is_folder)| *is_folder) {
            projects_in(&path, depth - 1, out);
        }
    }
}

/// The sheets and boards of a project. A folder with a project of its own is another one.
fn designs_in(folder: &Path, depth: usize, first: bool, out: &mut BTreeSet<PathBuf>) {
    if depth == 0 || (!first && has_project(folder)) {
        return;
    }
    for (path, is_folder) in entries(folder) {
        if is_folder {
            designs_in(&path, depth - 1, false, out);
        } else if is_design(&path) {
            out.insert(path);
        }
    }
}

fn rows_of(uses: &[Use], folder: &Path) -> Vec<Json> {
    let mut found: BTreeMap<(&Path, &str), BTreeSet<&str>> = BTreeMap::new();
    for of in uses {
        let owners = found.entry((&of.file, &of.link.id)).or_default();
        owners.insert(&of.link.owner);
    }
    let rows = found.into_iter().map(|((file, id), owners)| {
        json!({
            "file": file.strip_prefix(folder).unwrap_or(file).to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"),
            "id": id,
            "used_by": owners,
        })
    });
    rows.collect()
}

fn find_uses(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::new(kicad, args)?;
    let kind = kind(args)?;
    let given = args.needs_text("library")?;
    let (library, item) = match given.split_once(':') {
        Some((library, item)) => (library, Some(item)),
        None => (given, None),
    };
    let mut open = Changes::default();
    place.with_open(&mut open)?;
    let path = place.row(kind, library, &open)?.path;
    let path = path.ok_or_else(|| invalid("the address of the library has unknown variables"))?;
    let uses = place.uses(kind, &path, item, &open)?;
    let mut out = page(args, "uses", rows_of(&uses, &place.folder), 100)?;
    out["projects"] = json!(place.projects);
    Ok(out)
}

/// Refuses to take away what designs use.
fn unused(args: &Args, uses: &[Use], folder: &Path) -> Result<(), ApiError> {
    if uses.is_empty() || args.flag("ignore_uses")? == Some(true) {
        return Ok(());
    }
    let rows = rows_of(uses, folder);
    let some: Vec<_> = rows.iter().take(5).map(Json::to_string).collect();
    Err(invalid(format!(
        "it is still used in {} places, such as {}. ignore_uses goes on all the same",
        rows.len(),
        some.join(", ")
    )))
}

fn good_name(name: &str) -> Result<&str, ApiError> {
    if name.trim().is_empty()
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.contains(char::is_control)
    {
        return Err(invalid(format!(
            "{name:?} is no name for a library or an item"
        )));
    }
    Ok(name)
}

/// The files of a library: itself, or those in its folder.
fn files_of(library: &Path) -> Result<Vec<PathBuf>, ApiError> {
    if library.is_file() {
        return Ok(vec![library.to_owned()]);
    }
    let read = library.read_dir();
    let read = read.map_err(|e| invalid(format!("{}: {e}", library.display())))?;
    let files: Vec<_> = read.flatten().map(|e| e.path()).collect();
    match files.iter().find(|f| !f.is_file()) {
        Some(folder) => Err(invalid(format!(
            "{} is a folder in the library",
            folder.display()
        ))),
        None => Ok(files),
    }
}

fn manage_library(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::new(kicad, args)?;
    let (kind, name) = (kind(args)?, args.needs_text("library")?);
    let action = args.needs_text("action")?;
    let mut changes = Changes::default();
    let path = || {
        let path = plain(&place.folder.join(args.needs_text("path")?));
        let wanted = match kind {
            LibraryKind::Symbol => "kicad_sym",
            LibraryKind::Footprint => "pretty",
        };
        if path.extension().is_none_or(|e| e != wanted) {
            return Err(invalid(format!("{} is not a .{wanted}", path.display())));
        }
        Ok(path)
    };
    let there = |path: &Path| {
        let right = match kind {
            LibraryKind::Symbol => path.is_file(),
            LibraryKind::Footprint => path.is_dir(),
        };
        if right {
            return Ok(());
        }
        Err(invalid(format!("there is no library {}", path.display())))
    };
    let mut out = json!({ "library": name });
    match action {
        "create" | "add" => {
            let path = path()?;
            if action == "add" {
                there(&path)?;
            } else if path.exists() {
                return Err(invalid(format!("{} exists already", path.display())));
            } else if kind == LibraryKind::Symbol {
                changes.write(
                    &path,
                    format!(
                        "(kicad_symbol_lib\n\t(version {SYMBOL_VERSION})\n\t(generator {})\n)\n",
                        quote("kicad-tools")
                    ),
                );
            } else {
                changes.folder(&path);
            }
            let global = match args.text("scope")?.unwrap_or("project") {
                "global" => true,
                "project" => false,
                _ => return Err(invalid("scope is project or global")),
            };
            let table = place.table((!global).then_some(place.folder.as_path()), kind);
            let row = TableRow {
                name: good_name(name)?.to_owned(),
                uri: address(&path, global, &place.folder),
            };
            let new = put_table_row(changes.text(&table)?.as_deref(), kind, &row);
            let new = new?;
            changes.write(
                &table,
                new.ok_or_else(|| invalid(format!("the table lists a library {name} already")))?,
            );
            out["address"] = json!(row.uri);
        }
        "rename" => {
            let new_name = good_name(args.needs_text("new_name")?)?;
            let old = place.row(kind, name, &changes)?;
            let mut rows = place.all_rows(kind, &changes)?;
            // The table of one project says nothing to the others.
            let here = |rows: &[Row]| rows.iter().any(|r| r.name == name && r.table == old.table);
            rows.retain(|(_, rows)| here(rows));
            if rows.iter().flat_map(|(_, r)| r).any(|r| r.name == new_name) {
                return Err(invalid(format!("there is a library {new_name} already")));
            }
            let library = old.path.clone();
            let library = library.ok_or_else(|| invalid("its address has unknown variables"))?;
            // Another name for the same library stays.
            for (_, rows) in &mut rows {
                rows.retain(|r| r.name == name);
            }
            let count = place.follow(kind, &mut changes, &rows, &|path, item, _| {
                (path == library).then(|| format!("{new_name}:{item}"))
            })?;
            let text = changes.text(&old.table)?.unwrap_or_default();
            let uri = table_rows(&text, kind)?.into_iter();
            let uri = uri.filter(|r| r.name == name).map(|r| r.uri).next();
            let row = TableRow {
                name: new_name.to_owned(),
                uri: uri.unwrap_or_default(),
            };
            let table = change_table_row(&text, kind, name, Some(&row))?;
            changes.write(&old.table, table);
            out["files_with_uses"] = json!(count);
        }
        "move" => {
            let (from, to) = (place.library(kind, name, &changes)?, path()?);
            if to.exists() {
                return Err(invalid(format!("{} exists already", to.display())));
            }
            point_to(&place, kind, None, &from, &to, &mut changes)?;
            let files = files_of(&from)?;
            if files.is_empty() {
                return Err(invalid("the library is empty: create one at the new place"));
            }
            for file in files {
                let inside = file.strip_prefix(&from).unwrap_or(&file);
                let new = if inside.as_os_str().is_empty() || inside == file {
                    to.clone()
                } else {
                    to.join(inside)
                };
                let bytes = changes.bytes(&file)?.unwrap_or_default();
                changes.write(&new, bytes);
                changes.delete(&file);
            }
        }
        "set_path" => {
            let to = path()?;
            there(&to)?;
            let row = place.row(kind, name, &changes)?;
            let from = row.path.clone().unwrap_or_default();
            point_to(&place, kind, Some(&row), &from, &to, &mut changes)?;
        }
        "remove" | "delete" => {
            let row = place.row(kind, name, &changes)?;
            if let Some(path) = &row.path {
                let mut uses = place.uses(kind, path, None, &changes)?;
                if action == "remove" {
                    uses.retain(|u| u.link.id.split_once(':').is_some_and(|(n, _)| n == name));
                }
                unused(args, &uses, &place.folder)?;
            }
            let mut tables = BTreeSet::from([(row.table.clone(), name.to_owned())]);
            if action == "delete" {
                let path = place.library(kind, name, &changes)?;
                for (_, rows) in place.all_rows(kind, &changes)? {
                    let same = rows.into_iter().filter(|r| r.path.as_ref() == Some(&path));
                    tables.extend(same.map(|r| (r.table, r.name)));
                }
                for file in files_of(&path)? {
                    changes.delete(&file);
                }
            }
            for (table, name) in tables {
                let text = changes.text(&table)?.unwrap_or_default();
                changes.write(&table, change_table_row(&text, kind, &name, None)?);
            }
        }
        _ => return Err(invalid(format!("there is no action {action}"))),
    }
    place.finish(args, changes, &format!("{action} {name}"), out)
}

/// Points the tables to another place: one row, or in every project those of the same library.
fn point_to(
    place: &Place,
    kind: LibraryKind,
    only: Option<&Row>,
    from: &Path,
    to: &Path,
    changes: &mut Changes,
) -> Result<(), ApiError> {
    let mut done = BTreeSet::new();
    for (project, rows) in place.all_rows(kind, changes)? {
        for row in rows {
            let wanted = match only {
                Some(only) => only.name == row.name && only.table == row.table,
                None => row.path.as_deref() == Some(from),
            };
            if !wanted || !done.insert((row.table.clone(), row.name.clone())) {
                continue;
            }
            let text = changes.text(&row.table)?.unwrap_or_default();
            let after = TableRow {
                name: row.name.clone(),
                uri: address(to, row.global, &project),
            };
            let new = change_table_row(&text, kind, &row.name, Some(&after))?;
            changes.write(&row.table, new);
        }
    }
    Ok(())
}

/// One item and where it goes.
struct Step<'a> {
    from: (PathBuf, &'a str),
    to: Option<(PathBuf, &'a str, &'a str)>,
}

fn manage_items(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::new(kicad, args)?;
    let (kind, action) = (kind(args)?, args.needs_text("action")?);
    if !["copy", "move", "delete"].contains(&action) {
        return Err(invalid(format!("there is no action {action}")));
    }
    let mut changes = Changes::default();
    let items = args.objects("items")?;
    let mut steps = Vec::new();
    for item in &items {
        let (library, name) = library_id(item.needs_text("id")?)?;
        let from = (place.library(kind, library, &changes)?, name);
        let to = if action == "delete" {
            None
        } else {
            let (library, name) = library_id(item.needs_text("to")?)?;
            let path = place.library(kind, library, &changes)?;
            Some((path, library, good_name(name)?))
        };
        steps.push(Step { from, to });
    }
    if steps.is_empty() {
        return Err(invalid("items is empty"));
    }
    if action == "delete" {
        let mut uses = Vec::new();
        for step in &steps {
            uses.extend(place.uses(kind, &step.from.0, Some(step.from.1), &changes)?);
        }
        unused(args, &uses, &place.folder)?;
    }
    match kind {
        LibraryKind::Symbol => symbols(&mut steps, action, &mut changes)?,
        LibraryKind::Footprint => footprints(&steps, action, &mut changes)?,
    }
    let mut out = json!({ "items": steps.len() });
    let follow = args.flag("update_uses")?.unwrap_or(action == "move");
    if follow && action != "delete" {
        let mut rows = place.all_rows(kind, &changes)?;
        // A project that uses the item needs the other library as well.
        for step in &steps {
            let Some((library, nickname, _)) = &step.to else {
                continue;
            };
            for (project, rows) in &mut rows {
                if rows.iter().any(|r| r.path.as_ref() == Some(library)) {
                    continue;
                }
                let alone = Place {
                    documents: Vec::new(),
                    clients: Vec::new(),
                    folder: project.clone(),
                    projects: vec![project.clone()],
                    stock: Vec::new(),
                    settings: place.settings.clone(),
                    variables: place.variables.clone(),
                };
                if alone
                    .uses(kind, &step.from.0, Some(step.from.1), &changes)?
                    .is_empty()
                {
                    continue;
                }
                let table = place.table(Some(project), kind);
                let row = TableRow {
                    name: (*nickname).to_owned(),
                    uri: address(library, false, project),
                };
                let clash = rows.iter().any(|r| r.name == *nickname);
                let text = changes.text(&table)?;
                let new = put_table_row(text.as_deref(), kind, &row)?;
                let (Some(new), false) = (new, clash) else {
                    return Err(invalid(format!(
                        "{} has another library named {nickname}",
                        project.display()
                    )));
                };
                changes.write(&table, new);
                *rows = place.rows(project, kind, &changes)?;
            }
        }
        let count = place.follow(kind, &mut changes, &rows, &|path, item, project| {
            let mut all = steps.iter();
            let step = all.find(|s| s.from.0 == path && s.from.1 == item)?;
            let (library, _, name) = step.to.as_ref()?;
            let (_, rows) = rows.iter().find(|(p, _)| p == project)?;
            let row = rows.iter().find(|r| r.path.as_ref() == Some(library))?;
            Some(format!("{}:{name}", row.name))
        })?;
        out["files_with_uses"] = json!(count);
    }
    place.finish(args, changes, &format!("{action} library items"), out)
}

fn symbols(steps: &mut [Step], action: &str, changes: &mut Changes) -> Result<(), ApiError> {
    let text = |changes: &Changes, path: &Path| {
        let text = changes.text(path)?;
        text.ok_or_else(|| {
            invalid(format!(
                "{} is a folder; only .kicad_sym files can be changed",
                path.display()
            ))
        })
    };
    // A symbol that others are derived from goes first where it is added, and last where it goes.
    let mut depth = BTreeMap::new();
    for step in steps.iter() {
        let text = text(changes, &step.from.0)?;
        let mut extends = BTreeMap::new();
        for symbol in parse(&text)
            .map_err(|e| invalid(e.to_string()))?
            .children("symbol")
        {
            if let (Some(name), Some(base)) = (symbol.arg_str(0), symbol.value("extends")) {
                extends.insert(name.to_owned(), base.to_owned());
            }
        }
        let mut deep = 0;
        let mut name = step.from.1;
        while let Some(base) = extends.get(name).filter(|_| deep < 100) {
            deep += 1;
            name = base;
        }
        depth.insert((step.from.0.clone(), step.from.1.to_owned()), deep);
    }
    steps.sort_by_key(|s| depth[&(s.from.0.clone(), s.from.1.to_owned())]);
    for step in steps.iter() {
        let Some((to, _, new_name)) = &step.to else {
            continue;
        };
        let (from, name) = &step.from;
        let source = text(changes, from)?;
        let new = if action == "move" && from == to {
            library::rename_symbol(&source, name, new_name)
        } else {
            library::copy_symbol(&SymbolCopy {
                from: &source,
                name,
                into: Some(&text(changes, to)?),
                new_name,
            })
        };
        let new = new.map_err(|e| invalid(format!("{name}: {e}")))?;
        changes.write(to, new);
    }
    for step in steps.iter().rev() {
        let (from, name) = &step.from;
        if action == "copy" || step.to.as_ref().is_some_and(|(to, ..)| to == from) {
            continue;
        }
        let new = library::remove_symbol(&text(changes, from)?, name);
        changes.write(from, new.map_err(|e| invalid(format!("{name}: {e}")))?);
    }
    Ok(())
}

fn footprints(steps: &[Step], action: &str, changes: &mut Changes) -> Result<(), ApiError> {
    let file = |library: &Path, name: &str| library.join(format!("{name}.kicad_mod"));
    for step in steps {
        let from = file(&step.from.0, good_name(step.from.1)?);
        let text = changes.text(&from)?;
        let text = text.ok_or_else(|| invalid(format!("{} is missing", from.display())))?;
        if let Some((library, _, name)) = &step.to {
            let to = file(library, name);
            if changes.exists(&to) {
                return Err(invalid(format!("{} exists already", to.display())));
            }
            let new = library::rename_footprint(&text, name);
            changes.write(&to, new?);
        }
        if action != "copy" {
            changes.delete(&from);
        }
    }
    Ok(())
}

/// The content of a footprint by what it is about, without what differs from one saving to the next.
fn content(text: &str) -> Result<BTreeMap<&'static str, Vec<String>>, ApiError> {
    fn write(node: &Node, out: &mut String) {
        match node {
            Node::List(_) if skipped(node) => {}
            Node::List(items) => {
                out.push('(');
                for item in items {
                    write(item, out);
                }
                out.push(')');
            }
            Node::Atom(_) if node.as_f64().is_some() => {
                *out += &(node.as_f64().unwrap_or_default().to_string() + " ");
            }
            Node::Atom(a) => out.extend([*a, " "]),
            Node::Str(s) => out.extend([&quote(s), " "]),
        }
    }
    fn skipped(node: &Node) -> bool {
        const SKIPPED: [&str; 6] = [
            "uuid",
            "tstamp",
            "tedit",
            "version",
            "generator",
            "generator_version",
        ];
        node.head().is_some_and(|h| SKIPPED.contains(&h))
    }
    let root = parse(text).map_err(|e| invalid(e.to_string()))?;
    let mut out: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for node in root.lists().filter(|n| !skipped(n)) {
        let about = match node.head().unwrap_or_default() {
            "pad" => "pads",
            "model" => "models",
            "property" | "fp_text" | "descr" | "tags" => "texts",
            head if head.starts_with("fp_") => "drawing",
            "zone" => "zones",
            _ => "settings",
        };
        let mut text = String::new();
        write(node, &mut text);
        out.entry(about).or_default().push(text);
    }
    for list in out.values_mut() {
        list.sort();
    }
    Ok(out)
}

fn compare(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::new(kicad, args)?;
    let changes = Changes::default();
    let kind = LibraryKind::Footprint;
    let ours = place.library(kind, args.needs_text("library")?, &changes)?;
    let with = args.needs_text("with")?;
    let theirs = match place.library(kind, with, &changes) {
        Ok(path) => path,
        Err(e) => {
            let path = plain(&place.folder.join(with));
            if !path.is_dir() {
                return Err(e);
            }
            path
        }
    };
    let query = args.text("query")?;
    let mut files = files_of(&ours)?;
    files.retain(|f| f.extension().is_some_and(|e| e == "kicad_mod"));
    files.sort();
    let mut rows = Vec::new();
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for file in files {
        let name = file.file_stem().unwrap_or_default().to_string_lossy();
        if query.is_some_and(|q| !fits(q, &name)) {
            continue;
        }
        let ours = changes.text(&file)?.unwrap_or_default();
        let other = changes.text(&theirs.join(file.file_name().unwrap_or_default()))?;
        let mut row = json!({ "footprint": name });
        let result = match other {
            None => "missing",
            Some(other) if other == ours => "identical",
            Some(other) => {
                let (a, b) = (content(&ours)?, content(&other)?);
                let all: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                let differ: Vec<_> = all.into_iter().filter(|k| a.get(*k) != b.get(*k)).collect();
                if differ.is_empty() {
                    "same"
                } else {
                    row["differs"] = json!(differ);
                    "changed"
                }
            }
        };
        row["result"] = json!(result);
        *counts.entry(result).or_default() += 1;
        rows.push(row);
    }
    let mut out = page(args, "footprints", rows, 100)?;
    out["counts"] = json!(counts);
    out["with"] = json!(theirs);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_unix_report_the_same_relative_file() {
        let root = Path::new("project");
        let usage = Use {
            file: root.join("sub").join("one.kicad_pcb"),
            link: Link {
                kind: LibraryKind::Footprint,
                id: "parts:R".into(),
                owner: "R1".into(),
            },
        };
        assert_eq!(rows_of(&[usage], root)[0]["file"], "sub/one.kicad_pcb");
    }

    #[test]
    fn a_table_address_moves_with_the_project() {
        let project = Path::new("/work/designs/board");
        let of = |path: &str| address(Path::new(path), false, project);
        assert_eq!(
            of("/work/designs/board/lib/a.pretty"),
            "${KIPRJMOD}/lib/a.pretty"
        );
        assert_eq!(
            of("/work/designs/libs/a.pretty"),
            "${KIPRJMOD}/../libs/a.pretty"
        );
        assert_eq!(of("/elsewhere/a.pretty"), "/elsewhere/a.pretty");
        let global = address(Path::new("/work/designs/board/a.pretty"), true, project);
        assert_eq!(global, "/work/designs/board/a.pretty");
    }

    #[test]
    fn comparing_ignores_ids_and_spelling() {
        let content = |text| content(text).unwrap();
        let a = "(footprint \"A\" (version 1) (uuid \"1\") (pad \"1\" smd rect (at 1.0 0)) (pad \"2\" smd rect (at 2 0)) (fp_line (start 0 0)))";
        let same = "(footprint A (generator x) (pad \"2\" smd rect (at 2 0.00) (tstamp 3))\n(pad \"1\" smd rect (at 1 0))(fp_line (start 0 0)))";
        assert_eq!(content(a), content(same));
        let other = content("(footprint A (pad \"1\" smd rect (at 1 0)) (fp_line (start 0 0)))");
        assert_eq!(content(a)["drawing"], other["drawing"]);
        assert_ne!(content(a)["pads"], other["pads"]);
    }

    #[test]
    fn names_that_are_no_file_names_are_refused() {
        assert!(good_name("R_0603 1.6x0.8").is_ok());
        for bad in ["", " ", "a/b", "a:b", "..\\x", "a\n"] {
            assert!(good_name(bad).is_err(), "{bad:?}");
        }
    }
}
