//! Tools that change the library files and tables of the open project, and the designs that use them. The work
//! on the files is [`crate::library_project`]; here are what is open in KiCad, the arguments and the answers.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::library::{LibraryError, LibraryKind, check_name};
use crate::library_project::{
    ChangeKind, ChangeSet, Disk, EditOptions, ItemMove, KicadFolders, KicadPlaces, LibraryEdit,
    LibraryProjectError, LibraryUse, LibraryWorkspace, compare_footprints, is_design,
};

use super::super::{ApiError, Client, Document, LibraryScope, LibraryType, Schematic, Sheet};
use super::files::{apply, backups, plain, restore, summary};
use super::{Args, Effect, Entry, Toolbox, fits, invalid, is_board, library_id, page};

pub(super) mod extract;

pub(super) const TOOLS: &[Entry] = &[
    Entry {
        name: "find_library_uses",
        description: "Where a library, or one item of it, is used: placed symbols, their footprint fields, footprints on boards, and the footprints that a project's own symbols come with. Looks through the files of the open project, with its unsaved changes, of further projects, and of the global symbol libraries that are not KiCad's own. not_searched names what could not be looked at.",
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
        description: "Change a library as a whole: create an empty one and list it; add an existing one to the table; rename it with all uses; move its file or folder; set_path points the table elsewhere; remove takes it out of the table; delete also deletes its files. Everything is backed up. A design that has to change must be saved, and KiCad opens it again. A changed table counts once the project is opened again. A row that names a whole table of libraries, as KiCad's own do, can only be removed.",
        effect: Effect::Writes,
        properties: r#"
            "action": {"enum": ["create", "add", "rename", "move", "set_path", "remove", "delete"]},
            "kind": {"enum": ["symbol", "footprint"]},
            "library": {"type": "string", "description": "Its name in the library table."},
            "new_name": {"type": "string", "description": "For rename."},
            "path": {"type": "string", "description": "A .kicad_sym file or .pretty folder, for create, add, move and set_path. From the project's folder; .. is allowed."},
            "scope": {"enum": ["project", "global"], "description": "The table for create and add. Default project. The other actions need global when the global table lists the library: it counts for all projects."},
            "projects": {"type": "array", "items": {"type": "string"}, "description": "Further projects whose tables and designs follow: .kicad_pro files, or folders to look for them in."},
            "ignore_uses": {"type": "boolean", "description": "Remove or delete a library that designs still use, or when that cannot be told. Default false."},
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
            "ignore_uses": {"type": "boolean", "description": "Delete items that designs still use, or when that cannot be told. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &["action", "kind", "items"],
        run: manage_items,
    },
    Entry {
        name: "restore_library_backup",
        description: "Bring back the files that manage_library, manage_library_items, extract_library_items or reuse_sheet changed. Without backup, lists the backups. A restore is backed up too.",
        effect: Effect::Writes,
        properties: r#"
            "backup": {"type": "string", "description": "The backup such a tool gave."},
            "force": {"type": "boolean", "description": "Also when files changed since, or lie outside the project's folder. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &[],
        run: restore_backup,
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

/// How many uses an error names.
const NAMED: usize = 5;

/// The error with the argument that allows what was refused.
impl From<LibraryProjectError> for ApiError {
    fn from(e: LibraryProjectError) -> Self {
        use LibraryProjectError as E;
        invalid(match &e {
            E::StillUsed(_) | E::MayBeUsed(_) | E::TableUnread { .. } => {
                format!("{e}. ignore_uses goes on all the same")
            }
            E::GlobalTable => format!("{e}: scope global allows it"),
            E::Outside { .. } => format!("{e}: outside allows it"),
            E::BackupOutside { .. } => {
                format!("{e}: outside brings back the old file there all the same")
            }
            E::ChangedSinceBackup(_) => {
                format!("{e}: force brings back the old file all the same")
            }
            _ => e.to_string(),
        })
    }
}

fn kind(args: &Args) -> Result<LibraryKind, ApiError> {
    match args.needs_text("kind")? {
        "symbol" => Ok(LibraryKind::Symbol),
        "footprint" => Ok(LibraryKind::Footprint),
        _ => Err(invalid("kind is symbol or footprint")),
    }
}

/// The open project with the others a call names, and the documents that are open in KiCad.
pub(super) struct Place {
    documents: Vec<Document>,
    clients: Vec<Client>,
    work: LibraryWorkspace<'static>,
    sheets: OnceCell<Vec<OpenSheet>>,
}

/// A sheet of an open schematic.
struct OpenSheet {
    /// Which of the open documents.
    document: usize,
    file: PathBuf,
    sheet: Sheet,
}

impl Place {
    pub(super) fn new(kicad: &Toolbox, args: &Args) -> Result<Self, ApiError> {
        let mut documents = kicad.find("DOCTYPE_PCB")?;
        documents.extend(kicad.find("DOCTYPE_SCHEMATIC")?);
        let first = documents
            .first()
            .ok_or_else(|| ApiError::NotRunning("no board or schematic is open".into()))?;
        let places = places(first.client())?;
        let of = |d: &Document| LibraryWorkspace::new(&Disk, d.folder(), places.clone());
        let work = of(first);
        if documents.iter().any(|d| of(d).folder() != work.folder()) {
            return Err(invalid("projects in different folders are open; close one"));
        }
        Ok(Self {
            work: work.with_projects(args.texts("projects")?)?,
            documents,
            clients: kicad.clients.clone(),
            sheets: OnceCell::new(),
        })
    }

    /// For what works on the files of the project.
    fn of_project(kicad: &Toolbox, args: &Args) -> Result<Self, ApiError> {
        let place = Self::new(kicad, args)?;
        if !place.work.folder().is_absolute() {
            return Err(invalid(
                "the open design is in no project: save it in one first",
            ));
        }
        Ok(place)
    }

    /// The library's file or folder, which has to be there.
    pub(super) fn library(&self, kind: LibraryKind, name: &str) -> Result<PathBuf, ApiError> {
        Ok(self.work.library(kind, name)?)
    }

    /// The sheets of the open schematics.
    fn open_sheets(&self) -> Result<&[OpenSheet], ApiError> {
        if let Some(known) = self.sheets.get() {
            return Ok(known);
        }
        let project = self.work.folder();
        let mut out = Vec::new();
        for (document, of) in self.documents.iter().enumerate() {
            if is_board(of) {
                continue;
            }
            let mut folders: Vec<PathBuf> = Vec::new();
            for sheet in Schematic::new(of).sheets()? {
                folders.truncate(sheet.depth);
                let parent = folders.last().map_or(project, PathBuf::as_path);
                let file = self.work.sheet_file(&sheet.file, parent, project);
                let file = file.unwrap_or_else(|| self.work.path(parent.join(&sheet.file)));
                folders.push(file.parent().unwrap_or(project).to_owned());
                out.push(OpenSheet {
                    document,
                    file,
                    sheet,
                });
            }
        }
        Ok(self.sheets.get_or_init(|| out))
    }

    /// Takes the open designs into account, with their unsaved changes.
    fn with_open(mut self) -> Result<Self, ApiError> {
        let mut open = Vec::new();
        for (at, document) in self.documents.iter().enumerate() {
            let is_saved = document.is_modified()? == Some(false);
            let text = |of: &Document| (!is_saved).then(|| of.to_text()).transpose();
            if is_board(document) {
                if let Some(path) = document.path() {
                    open.push((path, text(document)?));
                }
                continue;
            }
            // Any sheet in the folder may be part of the open schematic.
            open.push((self.work.folder().to_owned(), None));
            let schematic = Schematic::new(document);
            let mut done = BTreeSet::new();
            for sheet in self.open_sheets()?.iter().filter(|s| s.document == at) {
                if done.insert(&sheet.file) {
                    let text = text(&schematic.on(&sheet.sheet))?;
                    open.push((sheet.file.clone(), text));
                }
            }
        }
        for (path, text) in open {
            self.work = self.work.with_open_design(path, text);
        }
        Ok(self)
    }

    /// The error, with places as [`find_uses`] gives them.
    fn refused(&self, e: LibraryProjectError) -> ApiError {
        let LibraryProjectError::StillUsed(uses) = e else {
            return e.into();
        };
        let some = rows_of(uses.get(..NAMED).unwrap_or(&uses), self.work.folder());
        let some: Vec<_> = some.iter().map(Json::to_string).collect();
        invalid(format!(
            "it is still used in {} places, such as {}. ignore_uses goes on all the same",
            uses.len(),
            some.join(", ")
        ))
    }

    /// The open documents that have one of these files.
    fn touched(&self, changes: &ChangeSet<'_>) -> Result<Vec<&Document>, ApiError> {
        let mut touched: Vec<&Document> = Vec::new();
        let real = super::files::real;
        for path in changes.paths().filter(|p| is_design(p)) {
            let sheets = self.open_sheets()?;
            let mut open = self.documents.iter().enumerate();
            let open = open.find(|(at, d)| {
                let same = d.path().is_some_and(|p| real(&self.work.path(p)) == *path);
                let is_sheet = path.extension().is_none_or(|e| e != "kicad_pcb");
                let inside = is_sheet && !is_board(d) && path.starts_with(self.work.folder());
                let mut sheets = sheets.iter().filter(|s| s.document == *at);
                same || inside || sheets.any(|s| real(&s.file) == *path)
            });
            let Some((_, open)) = open else { continue };
            if open.is_modified()? != Some(false) {
                return Err(invalid(format!(
                    "{} has to change, and the design has unsaved changes: save it first",
                    path.display()
                )));
            }
            if !touched.iter().any(|d| d.spec() == open.spec()) {
                touched.push(open);
            }
        }
        Ok(touched)
    }

    /// Makes the changes, has KiCad read them, and reports. `out` may have notes, which come first.
    fn finish(
        &self,
        args: &Args,
        edit: LibraryEdit<'static>,
        title: &str,
        mut out: Json,
    ) -> Result<Json, ApiError> {
        let mut notes = out["notes"].take().as_array().cloned().unwrap_or_default();
        notes.extend(edit.notes.into_iter().map(|n| json!(n.message)));
        let changes = edit.changes;
        let open = self.touched(&changes)?;
        out["files"] = summary(&changes);
        let applied = args.flag("dry_run")? != Some(true);
        out["applied"] = json!(applied);
        if applied {
            let touched: BTreeSet<_> = changes.paths().cloned().collect();
            out["backup"] = json!(apply(changes, self.work.folder(), title)?);
            if touched.iter().any(|p| {
                p.file_name()
                    .is_some_and(|n| n == "sym-lib-table" || n == "fp-lib-table")
            }) {
                notes.push(json!(
                    "Open the project again in KiCad: it reads the library tables only then."
                ));
            }
            for document in open {
                if let Err(e) = document.revert() {
                    notes.push(json!(format!(
                        "{} changed on disk, and KiCad did not open it again: {e}",
                        document.path().unwrap_or_default().display()
                    )));
                }
            }
            self.reload(&touched);
        }
        if let Some(out) = out.as_object_mut() {
            out.remove("notes");
            if !notes.is_empty() {
                out.insert("notes".into(), json!(notes));
            }
        }
        Ok(out)
    }

    /// Has KiCad read the libraries again whose files changed. One it does not list yet stays out.
    fn reload(&self, touched: &BTreeSet<PathBuf>) {
        for (kind, of) in [
            (LibraryKind::Symbol, LibraryType::Symbol),
            (LibraryKind::Footprint, LibraryType::Footprint),
        ] {
            let rows = self.work.rows(Some(self.work.folder()), kind);
            for row in rows.unwrap_or_default() {
                let Some(path) = row.real.as_ref().filter(|_| !row.is_table) else {
                    continue;
                };
                if !touched.iter().any(|t| t.starts_with(path)) {
                    continue;
                }
                let scope = if row.global {
                    LibraryScope::Global
                } else {
                    LibraryScope::Project
                };
                for client in &self.clients {
                    // The files are written either way; only what the editor shows is old.
                    let _ = client.reload_libraries(of, scope, &[&row.row.name]);
                }
            }
        }
    }
}

/// Where the running KiCad keeps things.
fn places(client: &Client) -> Result<KicadPlaces, ApiError> {
    let paths: BTreeMap<_, _> = client.paths()?.into_iter().collect();
    let path = |kind: &str| paths.get(kind).cloned().unwrap_or_default();
    // KiCad names no folder for what its plugin manager installs. It is beside the templates.
    let installed = path("PATH_USER_TEMPLATES")
        .parent()
        .map(|p| p.join("3rdparty"));
    let folders = KicadFolders {
        version: client.version()?.major,
        settings: path("PATH_USER_SETTINGS"),
        symbols: path("PATH_STOCK_SYMBOLS"),
        footprints: path("PATH_STOCK_FOOTPRINTS"),
        templates: path("PATH_STOCK_TEMPLATES"),
        packages: installed.filter(|p| p.is_dir()).unwrap_or_default(),
    };
    // Without the file no variables are set in it.
    let common = std::fs::read_to_string(folders.settings.join("kicad_common.json")).ok();
    let environment = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    Ok(KicadPlaces::of(&folders, common.as_deref(), environment))
}

/// A path for an answer. A name that is not UTF-8 is shown as well as it can be.
pub(super) fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn rows_of(uses: &[LibraryUse], folder: &Path) -> Vec<Json> {
    let rows = uses.iter().map(|of| {
        let file = of.file.strip_prefix(folder).unwrap_or(&of.file);
        json!({
            "file": shown(file).replace(MAIN_SEPARATOR, "/"),
            "id": of.id,
            "used_by": of.used_by,
        })
    });
    rows.collect()
}

fn find_uses(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?.with_open()?;
    let kind = kind(args)?;
    let given = args.needs_text("library")?;
    let (library, item) = match given.split_once(':') {
        Some((library, item)) => (library, Some(item)),
        None => (given, None),
    };
    let found = place.work.uses(kind, library, item)?;
    let rows = rows_of(&found.uses, place.work.folder());
    let mut out = page(args, "uses", rows, 100)?;
    let projects: Vec<_> = place.work.projects().iter().map(|p| shown(p)).collect();
    out["projects"] = json!(projects);
    if !found.not_searched.is_empty() {
        out["not_searched"] = json!(found.not_searched);
    }
    Ok(out)
}

pub(super) fn good_name(name: &str) -> Result<&str, ApiError> {
    check_name(name)
        .map_err(|_| invalid(format!("{name:?} is no name for a library or an item")))?;
    Ok(name)
}

fn options(args: &Args, global: bool) -> Result<EditOptions, ApiError> {
    Ok(EditOptions {
        global,
        outside: args.flag("outside")?.unwrap_or(false),
        ignore_uses: args.flag("ignore_uses")?.unwrap_or(false),
    })
}

fn manage_library(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut place = Place::of_project(kicad, args)?;
    let (kind, name) = (kind(args)?, args.needs_text("library")?);
    let action = args.needs_text("action")?;
    let global = match args.text("scope")? {
        Some("global") => true,
        Some("project") | None => false,
        _ => return Err(invalid("scope is project or global")),
    };
    let options = options(args, global)?;
    let looks_for_uses = match action {
        "rename" => true,
        "remove" | "delete" => !options.ignore_uses,
        "create" | "add" => !global && place.work.has_global(kind, name)?,
        _ => false,
    };
    if looks_for_uses {
        place = place.with_open()?;
    }
    let work = &place.work;
    let only_removed = |e: LibraryProjectError| match e {
        LibraryProjectError::IsTable(_) => invalid(format!("{e}: it can only be removed")),
        e => place.refused(e),
    };
    let path = || args.needs_text("path");
    let edit = match action {
        "create" => work.create_library(kind, name, path()?, options),
        "add" => work.add_library(kind, name, path()?, options),
        "rename" => work.rename_library(kind, name, args.needs_text("new_name")?, options),
        "move" => work.move_library(kind, name, path()?, options),
        "set_path" => work.set_library_path(kind, name, path()?, options),
        "remove" => work.remove_library(kind, name, options),
        "delete" => work.delete_library(kind, name, options),
        _ => return Err(invalid(format!("there is no action {action}"))),
    };
    let edit = edit.map_err(only_removed)?;
    let mut out = json!({ "library": name });
    if let Some(address) = &edit.address {
        out["address"] = json!(address);
    }
    if let Some(count) = edit.files_with_uses {
        out["files_with_uses"] = json!(count);
    }
    let summary = edit.changes.summary().into_iter();
    let mut gone = summary.filter(|(_, change)| *change == ChangeKind::Deleted);
    // Only a library without files is deleted as a folder.
    let folder = gone
        .next()
        .filter(|(path, _)| action == "delete" && path.is_dir());
    let folder = folder.map(|(path, _)| path.to_owned());
    let mut out = place.finish(args, edit, &format!("{action} {name}"), out)?;
    if let Some(folder) = folder.filter(|f| out["applied"] == true && f.exists()) {
        let why = format!("{} is still there: it is not empty", folder.display());
        let mut notes = out["notes"].as_array().cloned().unwrap_or_default();
        notes.push(json!(why));
        out["notes"] = json!(notes);
    }
    Ok(out)
}

fn manage_items(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut place = Place::of_project(kicad, args)?;
    let (kind, action) = (kind(args)?, args.needs_text("action")?);
    if !["copy", "move", "delete"].contains(&action) {
        return Err(invalid(format!("there is no action {action}")));
    }
    let items = args.objects("items")?;
    let (mut gone, mut moves) = (Vec::new(), Vec::new());
    for item in &items {
        if let Some(key) = item.0.keys().find(|k| !["id", "to"].contains(&k.as_str())) {
            return Err(invalid(format!("an item takes no argument {key}")));
        }
        let (library, name) = library_id(item.needs_text("id")?)?;
        if action == "delete" {
            gone.push((library, name));
            continue;
        }
        let (to_library, to_name) = library_id(item.needs_text("to")?)?;
        moves.push(ItemMove {
            library: library.to_owned(),
            name: name.to_owned(),
            to_library: to_library.to_owned(),
            to_name: to_name.to_owned(),
        });
    }
    let options = options(args, false)?;
    let follow = args.flag("update_uses")?.unwrap_or(action == "move");
    if (action == "delete" && !options.ignore_uses) || (action != "delete" && follow) {
        place = place.with_open()?;
    }
    let work = &place.work;
    let edit = match action {
        "delete" => work.delete_items(kind, &gone, options),
        "copy" => work.copy_items(kind, &moves, follow, options),
        _ => work.move_items(kind, &moves, follow, options),
    };
    let edit = edit.map_err(|e| place.refused(e))?;
    let mut out = json!({ "items": items.len() });
    if let Some(count) = edit.files_with_uses {
        out["files_with_uses"] = json!(count);
    }
    place.finish(args, edit, &format!("{action} library items"), out)
}

fn restore_backup(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let mut place = Place::of_project(kicad, args)?;
    let Some(backup) = args.text("backup")? else {
        return Ok(json!({ "backups": backups(place.work.folder()) }));
    };
    let force = args.flag("force")?.unwrap_or(false);
    let options = options(args, false)?;
    let changes = restore(place.work.folder(), backup, force, options.outside)?;
    if changes.paths().any(|p| is_design(p)) {
        place = place.with_open()?;
    }
    let edit = place.work.ready(changes, options)?;
    place.finish(args, edit, &format!("restore {backup}"), json!({}))
}

fn compare(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let kind = LibraryKind::Footprint;
    let ours_at = place.library(kind, args.needs_text("library")?)?;
    let with = args.needs_text("with")?;
    let theirs = match place.library(kind, with) {
        Ok(path) => path,
        Err(e) => {
            let path = plain(&place.work.folder().join(with));
            if !path.is_dir() {
                return Err(e);
            }
            path
        }
    };
    let query = args.text("query")?;
    // A library may lie in a repository of its own, with folders that are no footprints.
    let read = ours_at.read_dir();
    let read = read.map_err(|e| invalid(format!("{}: {e}", ours_at.display())))?;
    let mut files: Vec<_> = read.flatten().map(|e| e.path()).collect();
    files.retain(|f| f.is_file() && f.extension().is_some_and(|e| e == "kicad_mod"));
    files.sort();
    let changes = ChangeSet::new(&Disk);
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
            Some(other) => match compare_footprints(&ours, &other) {
                Ok(difference) if difference.is_none() => "same",
                Ok(difference) => {
                    row["differs"] = json!(difference.parts());
                    "changed"
                }
                Err(why) => {
                    let ours_is_bad = compare_footprints(&ours, &ours).is_err();
                    let library = if ours_is_bad { &ours_at } else { &theirs };
                    let file = library.join(file.file_name().unwrap_or_default());
                    row["error"] = json!(format!("{}: {why}", file.display()));
                    "unreadable"
                }
            },
        };
        row["result"] = json!(result);
        *counts.entry(result).or_default() += 1;
        rows.push(row);
    }
    let mut out = page(args, "footprints", rows, 100)?;
    out["counts"] = json!(counts);
    out["with"] = json!(shown(&theirs));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-TOOLS-7.1
    #[test]
    fn a_use_names_its_file_from_the_project_with_slashes() {
        let files = BTreeMap::from([
            (
                PathBuf::from("/project/sub/one.kicad_pcb"),
                b"(kicad_pcb (footprint \"parts:R\" (property \"Reference\" \"R1\")))".to_vec(),
            ),
            (
                PathBuf::from("/project/fp-lib-table"),
                b"(fp_lib_table (lib (name \"parts\")(uri \"/parts.pretty\")))".to_vec(),
            ),
        ]);
        let work = LibraryWorkspace::new(&files, "/project", KicadPlaces::default());
        let uses = work.uses(LibraryKind::Footprint, "parts", None).unwrap();
        let row = json!({"file": "sub/one.kicad_pcb", "id": "parts:R", "used_by": ["R1"]});
        assert_eq!(rows_of(&uses.uses, work.folder()), [row]);
    }
}
