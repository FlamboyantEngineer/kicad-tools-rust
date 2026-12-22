//! Tools that change the library files and tables of the open project, and the designs that use them.

use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::library::{
    self, LibraryError, LibraryKind, Link, SymbolCopy, TableRow, change_table_row, put_table_row,
    relink, table_rows,
};
use crate::sexpr::{Node, parse, root_keyword, root_lists};
use crate::write::{SYMBOL_VERSION, quote};

use super::super::{ApiError, Client, Document, LibraryScope, LibraryType, Schematic, Sheet};
use super::files::{BACKUPS, Changes, backups, plain, restore};
use super::{Args, Effect, Entry, Toolbox, fits, invalid, is_board, library_id, page};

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
        description: "Bring back the files that manage_library or manage_library_items changed. Without backup, lists the backups. A restore is backed up too.",
        effect: Effect::Writes,
        properties: r#"
            "backup": {"type": "string", "description": "The backup such a tool gave."},
            "force": {"type": "boolean", "description": "Also when files changed since. Default false."},
            "outside": {"type": "boolean", "description": "Allow changes to files outside the folder that holds the project's folder. Default false."},
            "dry_run": {"type": "boolean", "description": "Report what would change, and change nothing. Default false."}"#,
        required: &[],
        run: |kicad, args| {
            let place = Place::of_project(kicad, args)?;
            let Some(backup) = args.text("backup")? else {
                return Ok(json!({ "backups": backups(&place.folder) }));
            };
            let force = args.flag("force")?.unwrap_or(false);
            let changes = restore(&place.folder, backup, force)?;
            let title = format!("restore {backup}");
            place.finish(args, changes, &title, json!({}), &Folders::default())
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

/// How deep tables may name other tables. KiCad's list of its own libraries is one deep.
const MAX_TABLE_DEPTH: usize = 8;

/// How many reasons and places an error or note names.
const NAMED: usize = 5;

/// The open project, the others a call names, and where KiCad keeps things. All folders are real
/// ones, without links, so that they can be compared.
pub(super) struct Place {
    documents: Vec<Document>,
    clients: Vec<Client>,
    folder: PathBuf,
    /// The folder of the open project as KiCad has it.
    given: PathBuf,
    /// The folders of all projects, the open one first.
    projects: Vec<PathBuf>,
    /// KiCad's own libraries.
    stock: Vec<PathBuf>,
    settings: PathBuf,
    variables: BTreeMap<String, String>,
    sheets: OnceCell<Vec<OpenSheet>>,
}

/// A sheet of an open schematic.
struct OpenSheet {
    /// Which of the open documents.
    document: usize,
    file: PathBuf,
    sheet: Sheet,
}

/// A row of a table: a library, or another table.
#[derive(Clone)]
struct Row {
    /// The table that holds the row.
    table: PathBuf,
    name: String,
    global: bool,
    /// The library's file or folder. `None` when the address has unknown variables.
    path: Option<PathBuf>,
    /// The same without links.
    real: Option<PathBuf>,
    /// The rows that lead to the table, each with the table that holds it.
    under: Vec<(PathBuf, String)>,
    is_table: bool,
    /// Why the table could not be read.
    unread: Option<String>,
}

impl Row {
    /// Whether it is that row, or comes from the table that row names.
    fn is_from(&self, other: &Self) -> bool {
        let same = |t: &Path, n: &str| t == other.table && n == other.name;
        if other.is_table {
            (self.is_table && same(&self.table, &self.name))
                || self.under.iter().any(|(t, n)| same(t, n))
        } else {
            !self.is_table && same(&self.table, &self.name)
        }
    }
}

/// The library a table lists by this name, or the table.
fn pick<'r>(rows: &'r [Row], name: &str) -> Result<&'r Row, ApiError> {
    let library = rows.iter().find(|r| !r.is_table && r.name == name);
    library
        .or_else(|| rows.iter().find(|r| r.name == name))
        .ok_or_else(|| {
            let mut why =
                format!("neither the project's nor the global table lists a library {name}");
            let unread = rows
                .iter()
                .filter_map(|r| Some((&r.name, r.unread.as_ref()?)));
            for (table, unread) in unread.take(NAMED) {
                why.extend(["; the table ", table, " could not be read: ", unread]);
            }
            invalid(why)
        })
}

/// The library's file or folder, which has to be there.
fn place_of(row: &Row, changes: &Changes) -> Result<PathBuf, ApiError> {
    let name = &row.name;
    if row.is_table {
        return Err(invalid(format!(
            "{name} is a table of libraries, not a library"
        )));
    }
    let path = row.path.clone();
    let path =
        path.ok_or_else(|| invalid(format!("the address of {name} has unknown variables")))?;
    if !changes.exists(&path) {
        return Err(invalid(format!("{} is missing", path.display())));
    }
    Ok(path)
}

/// A project with the libraries it knows, or the global table by itself, for the symbol libraries
/// it lists.
struct Context {
    project: Option<PathBuf>,
    rows: Vec<Row>,
}

/// Files that may name library items.
#[derive(Default, Clone)]
struct Files {
    paths: BTreeSet<PathBuf>,
    /// Sheets that could not be found.
    missed: BTreeSet<String>,
}

/// Something in a file that uses a library item.
struct Use {
    file: PathBuf,
    link: Link,
    /// Which of the projects; `None` for a library of the global table.
    project: Option<usize>,
    library: Option<PathBuf>,
}

/// The uses of a library or of its items.
#[derive(Default)]
struct Uses {
    all: Vec<Use>,
    /// What could not be searched, so that nothing is known about it.
    missed: BTreeSet<String>,
    /// Libraries and tables whose place is not known. The uses of another library may be hidden there.
    unclear: BTreeSet<String>,
}

/// The designs with changes that are not saved.
struct Open {
    /// Has them in place of their files.
    texts: Changes,
    unsaved: BTreeSet<PathBuf>,
}

/// Folders a call makes or leaves empty: a library without a footprint has no file to change.
#[derive(Default)]
struct Folders {
    made: Option<PathBuf>,
    gone: Option<PathBuf>,
}

/// Whether a row and an item of it are meant.
type Fits<'a> = &'a dyn Fn(&Row, &str) -> bool;

/// The new id of an item of a row in a project with these rows: `None` when it stays, and
/// `Some(None)` when it has to change and cannot.
type NewId<'a> = &'a dyn Fn(&Row, &str, &[Row]) -> Option<Option<String>>;

impl Place {
    pub(super) fn new(kicad: &Toolbox, args: &Args) -> Result<Self, ApiError> {
        let mut documents = kicad.find("DOCTYPE_PCB")?;
        documents.extend(kicad.find("DOCTYPE_SCHEMATIC")?);
        let folder = |d: &Document| {
            let given = d.folder();
            if given.is_absolute() {
                real(&plain(&given))
            } else {
                given
            }
        };
        let first = documents
            .first()
            .ok_or_else(|| ApiError::NotRunning("no board or schematic is open".into()))?;
        let folder_of_first = folder(first);
        if documents.iter().any(|d| folder(d) != folder_of_first) {
            return Err(invalid("projects in different folders are open; close one"));
        }
        let given = plain(&first.folder());
        let client = first.client();
        let paths: BTreeMap<_, _> = client.paths()?.into_iter().collect();
        let path = |kind: &str| paths.get(kind).cloned().unwrap_or_default();
        let settings = path("PATH_USER_SETTINGS");
        // KiCad names no folder for what its plugin manager installs. It is beside the templates.
        let installed = path("PATH_USER_TEMPLATES")
            .parent()
            .map(|p| p.join("3rdparty"));
        let installed = installed.filter(|p| p.is_dir()).unwrap_or_default();
        let mut variables = BTreeMap::new();
        for (suffix, folder) in [
            ("SYMBOL_DIR", path("PATH_STOCK_SYMBOLS")),
            ("FOOTPRINT_DIR", path("PATH_STOCK_FOOTPRINTS")),
            ("TEMPLATE_DIR", path("PATH_STOCK_TEMPLATES")),
            ("3RD_PARTY", installed),
        ] {
            if folder.as_os_str().is_empty() {
                continue;
            }
            for version in 6..=client.version()?.major {
                let folder = folder.to_string_lossy().into_owned();
                variables.insert(format!("KICAD{version}_{suffix}"), folder);
            }
        }
        let common = std::fs::read(settings.join("kicad_common.json")).unwrap_or_default();
        let common: Json = serde_json::from_slice(&common).unwrap_or_default();
        let own = common["environment"]["vars"].as_object().into_iter();
        variables.extend(
            own.flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))),
        );
        // One that is set outside KiCad goes before its settings.
        variables.extend(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );

        let mut out = Self {
            documents,
            clients: kicad.clients.clone(),
            projects: vec![folder_of_first.clone()],
            folder: folder_of_first,
            given,
            stock: ["SYMBOLS", "FOOTPRINTS", "TEMPLATES"]
                .map(|kind| path(&format!("PATH_STOCK_{kind}")))
                .into_iter()
                .filter(|p| p.is_absolute())
                .map(|p| real(&plain(&p)))
                .collect(),
            settings: if settings.is_absolute() {
                real(&plain(&settings))
            } else {
                settings
            },
            variables,
            sheets: OnceCell::new(),
        };
        for given in args.texts("projects")? {
            let given = real(&out.path(given));
            let mut found = BTreeSet::new();
            if given.extension().is_some_and(|e| e == "kicad_pro") && given.is_file() {
                found.extend(given.parent().map(Path::to_owned));
            } else {
                projects_in(&given, 4, &mut found);
            }
            if found.is_empty() {
                return Err(invalid(format!("no project in {}", given.display())));
            }
            out.projects.extend(found);
        }
        let mut seen = BTreeSet::new();
        out.projects.retain(|p| seen.insert(p.clone()));
        Ok(out)
    }

    /// For what works on the files of the project.
    fn of_project(kicad: &Toolbox, args: &Args) -> Result<Self, ApiError> {
        let place = Self::new(kicad, args)?;
        if !place.folder.is_absolute() {
            return Err(invalid(
                "the open design is in no project: save it in one first",
            ));
        }
        Ok(place)
    }

    /// A path from the project's folder, which KiCad and the caller may name by a link.
    fn path(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = plain(&self.folder.join(path));
        match path.strip_prefix(&self.given) {
            Ok(inside) if self.given.is_absolute() => plain(&self.folder.join(inside)),
            _ => path,
        }
    }

    fn table(&self, project: Option<&Path>, kind: LibraryKind) -> PathBuf {
        project.unwrap_or(&self.settings).join(kind.table_name())
    }

    /// A text with its variables filled in.
    fn fill(&self, text: &str, project: Option<&Path>) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once("${") {
            let (name, after) = after.split_once('}')?;
            out.push_str(before);
            if name == "KIPRJMOD" {
                out.push_str(&project?.to_string_lossy());
            } else {
                out.push_str(self.variables.get(name)?);
            }
            rest = after;
        }
        out.push_str(rest);
        Some(out)
    }

    /// The place a table's address names.
    fn expand(&self, uri: &str, project: Option<&Path>) -> Option<PathBuf> {
        let path = PathBuf::from(self.fill(uri, project)?);
        path.is_absolute().then(|| self.path(path))
    }

    /// The file of a sheet, which its parent names from its own folder.
    fn sheet_file(&self, name: &str, parent: &Path, project: &Path) -> Option<PathBuf> {
        let name = self.fill(&name.replace('\\', "/"), Some(project))?;
        Some(self.path(parent.join(name)))
    }

    /// The libraries a project knows; its own come first and hide global ones of the same name.
    /// Without a project, those of the global table.
    fn rows(
        &self,
        project: Option<&Path>,
        kind: LibraryKind,
        changes: &Changes,
    ) -> Result<Vec<Row>, ApiError> {
        let mut out = Vec::new();
        let tables = project.filter(|p| p.is_absolute()).map(Some);
        for of in tables.into_iter().chain([None]) {
            let table = self.table(of, kind);
            if !table.is_absolute() {
                continue;
            }
            let mut read = Tables {
                place: self,
                project,
                global: of.is_none(),
                kind,
                changes,
                seen: BTreeSet::new(),
                out: &mut out,
            };
            if let Some(text) = changes.text(&table)? {
                read.table(&table, &text, &[])
                    .map_err(|e| invalid(format!("{}: {e}", table.display())))?;
            }
        }
        Ok(out)
    }

    fn row(&self, kind: LibraryKind, name: &str, changes: &Changes) -> Result<Row, ApiError> {
        pick(&self.rows(Some(&self.folder), kind, changes)?, name).cloned()
    }

    /// The library's file or folder, which has to be there.
    pub(super) fn library(
        &self,
        kind: LibraryKind,
        name: &str,
        changes: &Changes,
    ) -> Result<PathBuf, ApiError> {
        place_of(&self.row(kind, name, changes)?, changes)
    }

    /// The sheets of the open schematics.
    fn open_sheets(&self) -> Result<&[OpenSheet], ApiError> {
        if let Some(known) = self.sheets.get() {
            return Ok(known);
        }
        let mut out = Vec::new();
        for (document, of) in self.documents.iter().enumerate() {
            if is_board(of) {
                continue;
            }
            let mut folders: Vec<PathBuf> = Vec::new();
            for sheet in Schematic::new(of).sheets()? {
                folders.truncate(sheet.depth);
                let parent = folders.last().unwrap_or(&self.folder);
                let file = self.sheet_file(&sheet.file, parent, &self.folder);
                let file = file.unwrap_or_else(|| self.path(parent.join(&sheet.file)));
                folders.push(file.parent().unwrap_or(&self.folder).to_owned());
                out.push(OpenSheet {
                    document,
                    file,
                    sheet,
                });
            }
        }
        Ok(self.sheets.get_or_init(|| out))
    }

    /// The design files of a project, wherever its sheets are, and its own symbol libraries.
    /// Without a project, the symbol libraries of the global table that are not KiCad's own.
    fn files(&self, project: Option<&Path>, changes: &Changes) -> Result<Files, ApiError> {
        let mut out = Files::default();
        if let Some(project) = project {
            designs_in(project, 8, true, &mut out.paths);
            let mut sheets: Vec<(PathBuf, PathBuf)> = Vec::new();
            for (file, _) in entries(project) {
                if file.extension().is_none_or(|e| e != "kicad_pro") {
                    continue;
                }
                let settings = std::fs::read(&file).unwrap_or_default();
                let settings: Json = serde_json::from_slice(&settings).unwrap_or_default();
                let roots = settings["schematic"]["top_level_sheets"].as_array();
                let names = roots
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["filename"].as_str());
                for name in names.filter(|n| !n.trim().is_empty()) {
                    let root = self.sheet_file(name.trim(), project, project);
                    sheets.extend(root.map(|r| (r, file.clone())));
                }
            }
            if project == self.folder {
                for open in self.open_sheets()? {
                    // One that is new has no file yet.
                    if open.file.is_file() || changes.exists(&open.file) {
                        out.paths.insert(open.file.clone());
                    }
                }
            }
            self.follow_sheets(project, changes, sheets, &mut out);
        }
        for row in self.rows(project, LibraryKind::Symbol, changes)? {
            let is_file = |p: &PathBuf| p.extension().is_some_and(|e| e == "kicad_sym");
            let own = row.global == project.is_none() && !row.is_table;
            let stock = row.real.as_ref().is_some_and(|p| self.is_stock(p));
            let path = row.path.filter(|p| own && !stock && is_file(p));
            out.paths
                .extend(path.filter(|p| !p.is_dir() && changes.exists(p)));
        }
        Ok(out)
    }

    /// Adds the sheets that the sheets found so far name. `named` are further ones with the file that
    /// names them.
    fn follow_sheets(
        &self,
        project: &Path,
        changes: &Changes,
        mut named: Vec<(PathBuf, PathBuf)>,
        out: &mut Files,
    ) {
        let is_sheet = |p: &PathBuf| p.extension().is_none_or(|e| e != "kicad_pcb");
        let mut todo: Vec<_> = out.paths.iter().filter(|p| is_sheet(p)).cloned().collect();
        let mut seen: BTreeSet<_> = out.paths.iter().map(|p| real(p)).collect();
        loop {
            for (file, by) in named.drain(..) {
                if out.paths.contains(&file) || !seen.insert(real(&file)) {
                    continue;
                }
                // Not a device or a folder, which could not be read to its end.
                if file.is_file() || (!file.exists() && changes.exists(&file)) {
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

    /// The uses that fit, in all projects and the global symbol libraries.
    fn uses(&self, kind: LibraryKind, changes: &Changes, fits: Fits) -> Result<Uses, ApiError> {
        let mut out = Uses::default();
        let mut known: BTreeMap<PathBuf, Vec<Link>> = BTreeMap::new();
        let shared = self.files(None, changes)?.paths;
        for (at, context) in self.contexts(kind, changes)?.into_iter().enumerate() {
            for row in &context.rows {
                if let Some(why) = &row.unread {
                    out.unclear.insert(format!("the table {}: {why}", row.name));
                } else if row.path.is_none() {
                    let name = &row.name;
                    out.unclear.insert(format!(
                        "the address of the library {name} in {} has unknown variables",
                        row.table.display()
                    ));
                }
            }
            let mut files = shared.clone();
            if let Some(project) = &context.project {
                let own = self.files(Some(project), changes)?;
                files.extend(own.paths);
                out.missed.extend(own.missed);
            }
            for file in files {
                if !known.contains_key(&file) {
                    let links = changes.text(&file).map_err(|e| e.to_string());
                    let links = links.and_then(|text| {
                        let links = links_of(&text.unwrap_or_default());
                        links.map_err(|e| format!("{}: {e}", file.display()))
                    });
                    let links = links.unwrap_or_else(|why| {
                        out.missed.insert(why);
                        Vec::new()
                    });
                    known.insert(file.clone(), links);
                }
                for link in &known[&file] {
                    let Some((nickname, item)) = link.id.split_once(':') else {
                        continue;
                    };
                    let mut rows = context.rows.iter().filter(|r| !r.is_table);
                    let row = rows.find(|r| r.name == nickname && link.kind == kind);
                    if let Some(row) = row.filter(|r| fits(r, item)) {
                        out.all.push(Use {
                            file: file.clone(),
                            link: link.clone(),
                            project: context
                                .project
                                .as_ref()
                                .filter(|_| !shared.contains(&file))
                                .map(|_| at),
                            library: row.real.clone(),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// The designs open in KiCad with their unsaved changes.
    fn open(&self) -> Result<Open, ApiError> {
        let mut texts = Changes::default();
        let mut unsaved = BTreeSet::new();
        for (at, document) in self.documents.iter().enumerate() {
            if document.is_modified()? == Some(false) {
                continue;
            }
            let mut add = |path: PathBuf, text: String| {
                texts.write(&path, text);
                unsaved.insert(path);
            };
            if is_board(document) {
                if let Some(path) = document.path() {
                    add(self.path(path), document.to_text()?);
                }
                continue;
            }
            let schematic = Schematic::new(document);
            let mut done = BTreeSet::new();
            for open in self.open_sheets()?.iter().filter(|s| s.document == at) {
                if done.insert(&open.file) {
                    add(open.file.clone(), schematic.on(&open.sheet).to_text()?);
                }
            }
        }
        Ok(Open { texts, unsaved })
    }

    /// The uses in the files and in the designs as they are open now.
    fn all_uses(&self, kind: LibraryKind, open: &Open, fits: Fits) -> Result<Uses, ApiError> {
        let mut out = self.uses(kind, &Changes::default(), fits)?;
        if !open.unsaved.is_empty() {
            let now = self.uses(kind, &open.texts, fits)?;
            out.all.extend(now.all);
            out.missed.extend(now.missed);
        }
        Ok(out)
    }

    /// Refuses to take away what designs use, or may use.
    fn refuse_used(&self, args: &Args, kind: LibraryKind, fits: Fits) -> Result<(), ApiError> {
        if args.flag("ignore_uses")? == Some(true) {
            return Ok(());
        }
        let uses = self.all_uses(kind, &self.open()?, fits)?;
        if !uses.all.is_empty() {
            let rows = rows_of(&uses.all, &self.folder);
            let some: Vec<_> = rows.iter().take(NAMED).map(Json::to_string).collect();
            return Err(invalid(format!(
                "it is still used in {} places, such as {}. ignore_uses goes on all the same",
                rows.len(),
                some.join(", ")
            )));
        }
        if !uses.missed.is_empty() {
            let some: Vec<_> = uses.missed.into_iter().take(NAMED).collect();
            return Err(invalid(format!(
                "cannot tell whether it is still used: {}. ignore_uses goes on all the same",
                some.join("; ")
            )));
        }
        Ok(())
    }

    /// Refuses what a design uses that has unsaved changes: its file would get the new name, and the
    /// open design keep the old one.
    fn refuse_unsaved(&self, kind: LibraryKind, fits: Fits) -> Result<(), ApiError> {
        let open = self.open()?;
        if open.unsaved.is_empty() {
            return Ok(());
        }
        let uses = self.uses(kind, &open.texts, fits)?;
        let mut uses = uses.all.iter();
        match uses.find(|u| open.unsaved.contains(&u.file)) {
            Some(of) => Err(invalid(format!(
                "{} uses {}, and the design has unsaved changes: save it first",
                of.file.display(),
                of.link.id
            ))),
            None => Ok(()),
        }
    }

    /// Gives the uses in all projects and in the global symbol libraries new ids. Returns the number
    /// of files changed, and notes on what keeps the old ids.
    fn follow(
        &self,
        kind: LibraryKind,
        changes: &mut Changes,
        contexts: &[Context],
        new: NewId,
    ) -> Result<(usize, BTreeSet<String>), ApiError> {
        let shared = self.files(None, changes)?.paths;
        let mut changed_files = BTreeSet::new();
        let mut notes = BTreeSet::new();
        // The last one is the global table, whose libraries are changed first.
        for context in contexts.iter().rev() {
            let rows = &context.rows;
            let left = Cell::new(false);
            let ask = |of: LibraryKind, id: &str| {
                let (nickname, item) = id.split_once(':').filter(|_| of == kind)?;
                let mut all = rows.iter().filter(|r| !r.is_table);
                let id = new(all.find(|r| r.name == nickname)?, item, rows)?;
                if id.is_none() {
                    left.set(true);
                }
                id
            };
            let own = match &context.project {
                Some(project) => {
                    let files = self.files(Some(project), changes)?;
                    notes.extend(files.missed);
                    files.paths
                }
                None => shared.clone(),
            };
            for file in own {
                left.set(false);
                let text = changes.text(&file)?.unwrap_or_default();
                let changed = match relink(&text, ask) {
                    Err(e) if context.project.is_none() => {
                        notes.insert(format!("{} was not searched: {e}", file.display()));
                        continue;
                    }
                    changed => changed.map_err(|e| invalid(format!("{}: {e}", file.display())))?,
                };
                let old = modules(changed.as_deref().unwrap_or(&text));
                if let Some(changed) = changed {
                    changes.write(&file, changed);
                    changed_files.insert(file.clone());
                }
                if left.get() {
                    notes.insert(format!(
                        "{} keeps the old name: its table does not list the new library",
                        file.display()
                    ));
                }
                if old.iter().any(|l| ask(l.kind, &l.id).is_some()) {
                    notes.insert(format!(
                        "{} keeps the old name: it is a board of KiCad 5",
                        file.display()
                    ));
                }
            }
            for file in shared.iter().filter(|_| context.project.is_some()) {
                left.set(false);
                let text = changes.text(file)?.unwrap_or_default();
                let mut links = links_of(&text).unwrap_or_default().into_iter();
                if links.any(|l| ask(l.kind, &l.id).is_some() || left.get()) {
                    notes.insert(format!(
                        "{} keeps the old name: the global table does not list the library",
                        file.display()
                    ));
                }
            }
        }
        Ok((changed_files.len(), notes))
    }

    /// The projects in their order, and then the global table.
    fn contexts(&self, kind: LibraryKind, changes: &Changes) -> Result<Vec<Context>, ApiError> {
        let projects = self.projects.iter().cloned().map(Some).chain([None]);
        projects
            .map(|project| {
                let rows = self.rows(project.as_deref(), kind, changes)?;
                Ok(Context { project, rows })
            })
            .collect()
    }

    fn is_stock(&self, path: &Path) -> bool {
        self.stock.iter().any(|s| path.starts_with(s))
    }

    /// Whether a file or folder at this place, which has no links, may be changed: not among those that
    /// KiCad came with, and far from the project only when asked.
    fn allowed(&self, args: &Args, path: &Path) -> Result<(), ApiError> {
        if self.is_stock(path) {
            return Err(invalid(format!(
                "{} came with KiCad and stays as it is: copy the item to a library of your own",
                path.display()
            )));
        }
        let near = self.folder.parent().filter(|p| p.parent().is_some());
        let near = near.unwrap_or(&self.folder);
        let tables = [LibraryKind::Symbol, LibraryKind::Footprint];
        let table = tables.iter().any(|k| real(&self.table(None, *k)) == path);
        if args.flag("outside")? != Some(true) && !table && !path.starts_with(near) {
            return Err(invalid(format!(
                "{} is outside {}: outside allows it",
                path.display(),
                near.display()
            )));
        }
        Ok(())
    }

    /// Whether these files may be changed: see [`Self::allowed`], and no file that is read-only and no
    /// design that is open elsewhere or has unsaved changes.
    fn check(&self, args: &Args, changes: &Changes) -> Result<Vec<&Document>, ApiError> {
        let mut touched = Vec::new();
        let sheets = if changes.paths().any(|p| is_design(p)) {
            self.open_sheets()?
        } else {
            &[]
        };
        let sheets: Vec<_> = sheets.iter().map(|s| (real(&s.file), s.document)).collect();
        for path in changes.paths() {
            self.allowed(args, path)?;
            if path.to_str().is_none() {
                return Err(invalid(format!(
                    "{} has to change, and its name is not UTF-8: rename it first",
                    path.display()
                )));
            }
            if std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly()) {
                return Err(invalid(format!(
                    "{} has to change, and it is read-only",
                    path.display()
                )));
            }
            if !is_design(path) {
                continue;
            }
            let is_board_file = path.extension().is_some_and(|e| e == "kicad_pcb");
            let mut open = self.documents.iter().enumerate();
            let open = open.find(|(at, d)| {
                let same = d.path().is_some_and(|p| real(&self.path(p)) == *path);
                // Any sheet in the folder may be part of the open schematic.
                let inside = !is_board_file && !is_board(d) && path.starts_with(&self.folder);
                same || inside || sheets.iter().any(|(p, of)| p == path && of == at)
            });
            if let Some((_, open)) = open {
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

    /// Makes the changes, has KiCad read them, and reports. `out` may have notes.
    fn finish(
        &self,
        args: &Args,
        changes: Changes,
        title: &str,
        mut out: Json,
        folders: &Folders,
    ) -> Result<Json, ApiError> {
        let (mut changes, more) = without_links(changes)?;
        let mut notes = out["notes"].take().as_array().cloned().unwrap_or_default();
        notes.extend(more.into_iter().map(Json::from));
        if let Some(made) = &folders.made {
            let made = real(made);
            self.allowed(args, &made)?;
            changes.folder(&made);
        }
        let gone = folders.gone.as_deref().map(real);
        if let Some(gone) = &gone {
            self.allowed(args, gone)?;
        }
        let open = self.check(args, &changes)?;
        out["files"] = changes.summary();
        if let (Some(gone), Some(files)) = (&gone, out["files"].as_array_mut()) {
            files.push(json!({ "file": shown(gone), "change": "deleted" }));
        }
        let applied = args.flag("dry_run")? != Some(true);
        out["applied"] = json!(applied);
        if applied {
            let touched: BTreeSet<_> = changes.paths().cloned().collect();
            out["backup"] = json!(changes.apply(&self.folder, title)?);
            if let Some(gone) = gone
                && let Err(e) = std::fs::remove_dir(&gone)
            {
                notes.push(json!(format!("{} is still there: {e}", gone.display())));
            }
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
            let rows = self.rows(Some(&self.folder), kind, &Changes::default());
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
                    let _ = client.reload_libraries(of, scope, &[&row.name]);
                }
            }
        }
    }
}

/// Reads a table with the tables it names.
struct Tables<'a> {
    place: &'a Place,
    project: Option<&'a Path>,
    global: bool,
    kind: LibraryKind,
    changes: &'a Changes,
    /// Each table counts once, so that tables that name each other come to an end.
    seen: BTreeSet<PathBuf>,
    out: &'a mut Vec<Row>,
}

impl Tables<'_> {
    fn table(
        &mut self,
        table: &Path,
        text: &str,
        under: &[(PathBuf, String)],
    ) -> Result<(), LibraryError> {
        self.seen.insert(real(table));
        let rows = table_rows(text, self.kind)?;
        let types: Vec<String> = root_lists(text)?
            .lists
            .iter()
            .filter(|(_, n)| n.is("lib"))
            .map(|(_, n)| n.value("type").unwrap_or_default().to_owned())
            .collect();
        for (row, kind) in rows.into_iter().zip(types) {
            let is_table = kind.eq_ignore_ascii_case("table");
            let mut all = self.out.iter().filter(|r| !r.is_table);
            if !is_table && all.any(|r| r.name == row.name) {
                continue;
            }
            let path = self.place.expand(&row.uri, self.project);
            let at = self.out.len();
            self.out.push(Row {
                table: table.to_owned(),
                name: row.name.clone(),
                global: self.global,
                real: path.as_deref().map(real),
                path: path.clone(),
                under: under.to_vec(),
                is_table,
                unread: None,
            });
            if is_table {
                let mut under = under.to_vec();
                under.push((table.to_owned(), row.name));
                self.out[at].unread = self.inner(path.as_deref(), &under).err();
            }
        }
        Ok(())
    }

    /// A table that a row names, or why it cannot be read.
    fn inner(&mut self, path: Option<&Path>, under: &[(PathBuf, String)]) -> Result<(), String> {
        let path = path.ok_or("its address has unknown variables")?;
        if self.seen.contains(&real(path)) {
            return Ok(());
        }
        if under.len() > MAX_TABLE_DEPTH {
            return Err(format!("tables name each other {MAX_TABLE_DEPTH} deep"));
        }
        let text = self.changes.text(path).map_err(|e| e.to_string())?;
        let text = text.ok_or_else(|| format!("{} is missing", path.display()))?;
        self.table(path, &text, under)
            .map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// A path without links, as far as it is there.
fn real(path: &Path) -> PathBuf {
    for up in path.ancestors() {
        let Ok(found) = up.canonicalize() else {
            continue;
        };
        // Windows gives a form that not every program reads.
        let found = match found.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
            Some(share) if share.starts_with("UNC\\") => format!(r"\\{}", &share[4..]).into(),
            Some(plain) => plain.into(),
            None => found,
        };
        return match path.strip_prefix(up) {
            Ok(rest) if !rest.as_os_str().is_empty() => found.join(rest),
            _ => found,
        };
    }
    path.to_owned()
}

/// The changes at the places that links lead to, so that a link stays one, with notes on links that
/// are removed themselves.
fn without_links(changes: Changes) -> Result<(Changes, Vec<String>), ApiError> {
    let mut out = Changes::default();
    let mut moved = false;
    let mut notes = Vec::new();
    let mut done: BTreeMap<PathBuf, Option<Vec<u8>>> = BTreeMap::new();
    for path in changes.paths() {
        let new = changes.bytes(path)?;
        let is_link = path.is_symlink();
        let to = if new.is_some() {
            if is_link && !path.exists() {
                return Err(invalid(format!("{} is a link to nothing", path.display())));
            }
            real(path)
        } else {
            if is_link {
                notes.push(format!(
                    "{} is a link: what it leads to stays",
                    path.display()
                ));
            }
            let folder = path.parent().map(real).unwrap_or_default();
            folder.join(path.file_name().unwrap_or_default())
        };
        match &new {
            Some(new) => out.write(&to, new.clone()),
            None => out.delete(&to),
        }
        if done.get(&to).is_some_and(|before| *before != new) {
            return Err(invalid(format!(
                "{} would change in two ways, by two names",
                to.display()
            )));
        }
        moved |= to != *path;
        done.insert(to, new);
    }
    // What was read is known to the first ones.
    Ok((if moved { out } else { changes }, notes))
}

/// A path for an answer. A name that is not UTF-8 is shown as well as it can be.
pub(super) fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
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

/// The names of the sheets below a `.kicad_sch`, with the places of their quoted texts. `None` when it
/// is no such file.
pub(super) fn sheet_names(text: &str) -> Option<Vec<(Range<usize>, String)>> {
    if root_keyword(text) != "kicad_sch" {
        return None;
    }
    let mut out = Vec::new();
    for (sheet, _) in root_lists(text)
        .ok()?
        .lists
        .iter()
        .filter(|(_, n)| n.is("sheet"))
    {
        for (field, node) in root_lists(&text[sheet.clone()]).ok()?.lists {
            let name = node.arg_str(0);
            if !node.is("property") || !matches!(name, Some("Sheetfile" | "Sheet file")) {
                continue;
            }
            let start = sheet.start + field.start;
            let atoms = root_lists(&text[start..sheet.start + field.end])
                .ok()?
                .atoms;
            if let (Some(file), Some((range, _))) = (node.arg_str(1), atoms.get(2)) {
                out.push((start + range.start..start + range.end, file.to_owned()));
            }
        }
    }
    Some(out)
}

/// The library items a file names.
fn links_of(text: &str) -> Result<Vec<Link>, LibraryError> {
    let mut out = library::links(text)?;
    out.extend(modules(text));
    Ok(out)
}

/// The footprints of a board of KiCad 5, which had another name for them.
fn modules(text: &str) -> Vec<Link> {
    if root_keyword(text) != "kicad_pcb" || !text.contains("(module") {
        return Vec::new();
    }
    let lists = root_lists(text).map(|r| r.lists).unwrap_or_default();
    let modules = lists.iter().filter(|(_, n)| n.is("module"));
    let link = |node: &Node| {
        let mut texts = node.children("fp_text");
        let reference = texts.find(|t| t.arg_str(0) == Some("reference"));
        let id = node.arg_str(0).filter(|id| id.contains(':'))?;
        Some(Link {
            kind: LibraryKind::Footprint,
            id: id.to_owned(),
            owner: reference
                .and_then(|r| r.arg_str(1))
                .unwrap_or_default()
                .into(),
        })
    };
    modules.filter_map(|(_, n)| link(n)).collect()
}

/// The entries of a folder that are not hidden, saved copies or links to folders.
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
            let there = !kind.is_symlink() || e.path().is_file();
            (!skip && there).then(|| (e.path(), kind.is_dir()))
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
            "file": shown(file.strip_prefix(folder).unwrap_or(file)),
            "id": id,
            "used_by": owners,
        })
    });
    rows.collect()
}

fn find_uses(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let kind = kind(args)?;
    let given = args.needs_text("library")?;
    let (library, item) = match given.split_once(':') {
        Some((library, item)) => (library, Some(item)),
        None => (given, None),
    };
    let open = place.open()?;
    let row = place.row(kind, library, &open.texts)?;
    let same = |r: &Row, i: &str| {
        let known = row.real.is_some() && r.real == row.real && !row.is_table;
        (known || r.is_from(&row)) && item.is_none_or(|item| item == i)
    };
    let uses = place.uses(kind, &open.texts, &same)?;
    let mut out = page(args, "uses", rows_of(&uses.all, &place.folder), 100)?;
    let projects: Vec<_> = place.projects.iter().map(|p| shown(p)).collect();
    out["projects"] = json!(projects);
    let missed: Vec<_> = uses.missed.into_iter().chain(uses.unclear).collect();
    if !missed.is_empty() {
        out["not_searched"] = json!(missed);
    }
    Ok(out)
}

pub(super) fn good_name(name: &str) -> Result<&str, ApiError> {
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

/// Whether something has this name, be it a link to nothing.
fn is_taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn manage_library(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let (kind, name) = (kind(args)?, args.needs_text("library")?);
    let action = args.needs_text("action")?;
    let global = match args.text("scope")? {
        Some("global") => true,
        Some("project") | None => false,
        _ => return Err(invalid("scope is project or global")),
    };
    let mut changes = Changes::default();
    let mut folders = Folders::default();
    let mut notes = BTreeSet::new();
    let path = || {
        let path = place.path(args.needs_text("path")?);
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
    // A row of a table can only be taken out.
    let row = |changes: &Changes| {
        let row = place.row(kind, name, changes)?;
        if row.is_table && action != "remove" {
            return Err(invalid(format!(
                "{name} is a table of libraries, not a library: it can only be removed"
            )));
        }
        Ok(row)
    };
    let mut out = json!({ "library": name });
    match action {
        "create" | "add" => {
            let path = path()?;
            good_name(name)?;
            // The project's table comes first, so a library of the same name is hidden.
            let hides = |r: &Row, _: &str| r.name == name && r.global;
            let mut rows = place.rows(None, kind, &changes)?.into_iter();
            if !global && rows.any(|r| !r.is_table && r.name == name) {
                let uses = place.all_uses(kind, &place.open()?, &hides)?;
                notes.insert(format!(
                    "The global table has a library {name} too, which this one hides in the project; {} places here use the name.",
                    rows_of(&uses.all, &place.folder).len()
                ));
            }
            if action == "add" {
                there(&path)?;
            } else if is_taken(&path) {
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
                folders.made = Some(path.clone());
            }
            let table = place.table((!global).then_some(place.folder.as_path()), kind);
            let row = TableRow {
                name: name.to_owned(),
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
            let old = row(&changes)?;
            let mut contexts = place.contexts(kind, &changes)?;
            // The table of one project says nothing to the others.
            contexts.retain(|c| c.rows.iter().any(|r| r.is_from(&old)));
            let mut all = contexts.iter().flat_map(|c| &c.rows);
            if all.any(|r| r.name == new_name) {
                return Err(invalid(format!("there is a library {new_name} already")));
            }
            place.refuse_unsaved(kind, &|r, _| r.is_from(&old))?;
            // Another name for the same library stays.
            let (count, left) = place.follow(kind, &mut changes, &contexts, &|r, item, _| {
                r.is_from(&old).then(|| Some(format!("{new_name}:{item}")))
            })?;
            notes.extend(left);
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
            let (from, to) = (place_of(&row(&changes)?, &changes)?, path()?);
            if is_taken(&to) {
                return Err(invalid(format!("{} exists already", to.display())));
            }
            whole(kind, &from)?;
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
            let row = row(&changes)?;
            let to = path()?;
            there(&to)?;
            let from = row.path.clone().unwrap_or_default();
            point_to(&place, kind, Some(&row), &from, &to, &mut changes)?;
        }
        "remove" => {
            let row = row(&changes)?;
            if row.is_table && args.flag("ignore_uses")? != Some(true) {
                let rows = place.rows(Some(&place.folder), kind, &changes)?;
                let mut below = rows.iter().filter(|r| r.is_from(&row));
                if let Some((unread, why)) = below.find_map(|r| Some((&r.name, r.unread.as_ref()?)))
                {
                    return Err(invalid(format!(
                        "cannot tell whether its libraries are still used: the table {unread} could not be read: {why}. ignore_uses goes on all the same"
                    )));
                }
            }
            place.refuse_used(args, kind, &|r, _| r.is_from(&row))?;
            let text = changes.text(&row.table)?.unwrap_or_default();
            changes.write(&row.table, change_table_row(&text, kind, name, None)?);
        }
        "delete" => {
            let row = row(&changes)?;
            let path = place_of(&row, &changes)?;
            whole(kind, &path)?;
            place.refuse_used(args, kind, &|r, _| r.real == row.real || r.is_from(&row))?;
            let mut tables = BTreeSet::from([(row.table.clone(), name.to_owned())]);
            for context in place.contexts(kind, &changes)? {
                let rows = context.rows.into_iter();
                let same = rows.filter(|r| !r.is_table && r.real == row.real);
                tables.extend(same.map(|r| (r.table, r.name)));
            }
            let files = files_of(&path)?;
            if files.is_empty() {
                folders.gone = Some(path);
            }
            for file in files {
                changes.delete(&file);
            }
            for (table, name) in tables {
                let text = changes.text(&table)?.unwrap_or_default();
                changes.write(&table, change_table_row(&text, kind, &name, None)?);
            }
        }
        _ => return Err(invalid(format!("there is no action {action}"))),
    }
    if changes.paths().any(|p| *p == place.table(None, kind)) {
        if !global {
            return Err(invalid(
                "this changes the global library table, which counts for all projects: scope global allows it",
            ));
        }
        if !["create", "add"].contains(&action) {
            notes.insert(
                "Other projects than those named may use the library: they were not searched."
                    .to_owned(),
            );
        }
    }
    out["notes"] = json!(notes);
    let title = format!("{action} {name}");
    place.finish(args, changes, &title, out, &folders)
}

/// Refuses the folders in which KiCad keeps its own symbols, a file for each.
fn whole(kind: LibraryKind, library: &Path) -> Result<(), ApiError> {
    if kind == LibraryKind::Symbol && library.is_dir() {
        return Err(only_files(library));
    }
    Ok(())
}

fn only_files(library: &Path) -> ApiError {
    invalid(format!(
        "{} is a folder; only .kicad_sym files can be changed",
        library.display()
    ))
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
    let from = real(from);
    for context in place.contexts(kind, changes)? {
        let project = context.project.as_deref().unwrap_or(&place.folder);
        for row in context.rows {
            let wanted = match only {
                Some(only) => row.is_from(only),
                None => !row.is_table && row.real.as_ref() == Some(&from),
            };
            if !wanted || !done.insert((row.table.clone(), row.name.clone())) {
                continue;
            }
            let text = changes.text(&row.table)?.unwrap_or_default();
            let after = TableRow {
                name: row.name.clone(),
                uri: address(to, row.global, project),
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
    to: Option<Target<'a>>,
}

/// Where an item goes.
struct Target<'a> {
    library: PathBuf,
    real: Option<PathBuf>,
    nickname: &'a str,
    name: &'a str,
}

fn manage_items(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let (kind, action) = (kind(args)?, args.needs_text("action")?);
    if !["copy", "move", "delete"].contains(&action) {
        return Err(invalid(format!("there is no action {action}")));
    }
    let mut changes = Changes::default();
    let items = args.objects("items")?;
    let known = place.rows(Some(&place.folder), kind, &changes)?;
    let mut steps = Vec::new();
    // The items by the library's place, or by its name when that is not known.
    let mut wanted: BTreeMap<(PathBuf, String), usize> = BTreeMap::new();
    let mut by_name = BTreeSet::new();
    for item in &items {
        if let Some(key) = item.0.keys().find(|k| !["id", "to"].contains(&k.as_str())) {
            return Err(invalid(format!("an item takes no argument {key}")));
        }
        let (library, name) = library_id(item.needs_text("id")?)?;
        let row = pick(&known, library)?;
        let from = (place_of(row, &changes)?, name);
        let to = if action == "delete" {
            None
        } else {
            let (nickname, name) = library_id(item.needs_text("to")?)?;
            let row = pick(&known, nickname)?;
            Some(Target {
                library: place_of(row, &changes)?,
                real: row.real.clone(),
                nickname,
                name: good_name(name)?,
            })
        };
        let real = row.real.clone().unwrap_or_default();
        wanted.entry((real, name.to_owned())).or_insert(steps.len());
        by_name.insert((library.to_owned(), name.to_owned()));
        steps.push(Step { from, to });
    }
    if steps.is_empty() {
        return Err(invalid("items is empty"));
    }
    let step_of = |library: Option<&PathBuf>, item: &str| {
        let key = (library?.clone(), item.to_owned());
        wanted.get(&key).copied()
    };
    let fits = |r: &Row, item: &str| {
        step_of(r.real.as_ref(), item).is_some()
            || (r.path.is_none() && by_name.contains(&(r.name.clone(), item.to_owned())))
    };
    let follow = args.flag("update_uses")?.unwrap_or(action == "move") && action != "delete";
    let mut uses = Uses::default();
    if action == "delete" {
        place.refuse_used(args, kind, &fits)?;
    } else if follow {
        place.refuse_unsaved(kind, &fits)?;
        uses = place.uses(kind, &changes, &fits)?;
    }
    match kind {
        LibraryKind::Symbol => symbols(&steps, action, &mut changes)?,
        LibraryKind::Footprint => footprints(&steps, action, &mut changes)?,
    }
    let mut out = json!({ "items": steps.len() });
    if follow {
        let mut contexts = place.contexts(kind, &changes)?;
        // A project that uses the item needs the other library as well.
        for of in &uses.all {
            let Some(at) = of.project else { continue };
            let item = of.link.id.split_once(':').map_or("", |(_, i)| i);
            let step = step_of(of.library.as_ref(), item).map(|s| &steps[s]);
            let Some(to) = step.and_then(|s| s.to.as_ref()) else {
                continue;
            };
            let context = &mut contexts[at];
            let Some(project) = &context.project else {
                continue;
            };
            let listed = |r: &Row| !r.is_table && r.real == to.real;
            if context.rows.iter().any(listed) {
                continue;
            }
            let table = place.table(Some(project), kind);
            let row = TableRow {
                name: to.nickname.to_owned(),
                uri: address(&to.library, false, project),
            };
            let clash = context.rows.iter().any(|r| r.name == to.nickname);
            let text = changes.text(&table)?;
            let new = put_table_row(text.as_deref(), kind, &row)?;
            let (Some(new), false) = (new, clash) else {
                return Err(invalid(format!(
                    "{} has another library named {}",
                    project.display(),
                    to.nickname
                )));
            };
            changes.write(&table, new);
            context.rows = place.rows(Some(project), kind, &changes)?;
        }
        let new_id = |r: &Row, item: &str, rows: &[Row]| {
            let step = step_of(r.real.as_ref(), item)?;
            let to = steps[step].to.as_ref()?;
            let mut rows = rows.iter().filter(|r| !r.is_table);
            let row = rows.find(|r| r.real == to.real);
            Some(row.map(|r| format!("{}:{}", r.name, to.name)))
        };
        let (count, mut notes) = place.follow(kind, &mut changes, &contexts, &new_id)?;
        out["files_with_uses"] = json!(count);
        notes.extend(uses.missed);
        out["notes"] = json!(notes);
    }
    let title = format!("{action} library items");
    place.finish(args, changes, &title, out, &Folders::default())
}

/// The library that has a symbol: the file, or in a folder of KiCad's own the symbol's file.
fn source(changes: &Changes, library: &Path, name: &str) -> Result<String, ApiError> {
    let file = if library.is_dir() {
        library.join(format!("{}.kicad_sym", good_name(name)?))
    } else {
        library.to_owned()
    };
    let text = changes.text(&file)?;
    text.ok_or_else(|| invalid(format!("{} is missing", file.display())))
}

/// The symbol a derived one is derived from.
fn bases(text: &str, library: &Path) -> Result<BTreeMap<String, String>, ApiError> {
    let root = parse(text).map_err(|e| invalid(format!("{}: {e}", library.display())))?;
    let symbols = root.children("symbol");
    Ok(symbols
        .filter_map(|s| Some((s.arg_str(0)?.to_owned(), s.value("extends")?.to_owned())))
        .collect())
}

fn symbols(steps: &[Step], action: &str, changes: &mut Changes) -> Result<(), ApiError> {
    // A symbol that others are derived from goes first where it is added, and last where it goes.
    let mut known: BTreeMap<&Path, BTreeMap<String, String>> = BTreeMap::new();
    let mut order = Vec::new();
    for step in steps {
        let library = step.from.0.as_path();
        let is_new = !known.contains_key(library);
        let known = known.entry(library).or_default();
        let mut deep = 0;
        let mut name = step.from.1.to_owned();
        if library.is_dir() {
            while deep < 100 && !known.contains_key(&name) {
                let Ok(text) = source(changes, library, &name) else {
                    break;
                };
                let Some(base) = bases(&text, library)?.remove(&name) else {
                    break;
                };
                known.insert(name, base.clone());
                name = base;
                deep += 1;
            }
            deep = 0;
            step.from.1.clone_into(&mut name);
        } else if is_new {
            *known = bases(&source(changes, library, &name)?, library)?;
        }
        while let Some(base) = known.get(&name).filter(|_| deep < 100) {
            deep += 1;
            name.clone_from(base);
        }
        order.push((deep, step));
    }
    order.sort_by_key(|(deep, _)| *deep);
    // The new names of what was added, by its old place and the library it is in now.
    let mut added: BTreeMap<(&Path, &str, &Path), &str> = BTreeMap::new();
    for (_, step) in &order {
        let Some(to) = &step.to else { continue };
        let ((from, name), target) = (&step.from, to.library.as_path());
        if target.is_dir() {
            return Err(only_files(target));
        }
        let mut text = source(changes, from, name)?;
        let failed = |e: LibraryError| invalid(format!("{name}: {e}"));
        let new = if action == "move" && from == target {
            library::rename_symbol(&text, name, to.name)
        } else {
            if let Some(base) = bases(&text, from)?.remove(*name) {
                match added.get(&(from.as_path(), base.as_str(), target)) {
                    Some(new) if *new != base => {
                        text = with_parent(&text, name, new).map_err(failed)?;
                    }
                    None if from != target => same_parent(changes, from, target, &base)?,
                    _ => {}
                }
            }
            added.insert((from, name, target), to.name);
            library::copy_symbol(&SymbolCopy {
                from: &text,
                name,
                into: Some(&source(changes, target, to.name)?),
                new_name: to.name,
            })
        };
        changes.write(target, new.map_err(failed)?);
    }
    for (_, step) in order.iter().rev() {
        let (from, name) = &step.from;
        if action == "copy" || step.to.as_ref().is_some_and(|to| to.library == *from) {
            continue;
        }
        if from.is_dir() {
            return Err(only_files(from));
        }
        let new = library::remove_symbol(&source(changes, from, name)?, name);
        changes.write(from, new.map_err(|e| invalid(format!("{name}: {e}")))?);
    }
    Ok(())
}

/// `text` with another symbol for `name` to be derived from.
fn with_parent(text: &str, name: &str, parent: &str) -> Result<String, LibraryError> {
    let missing = || LibraryError::Missing(name.to_owned());
    let mut symbols = root_lists(text)?.lists.into_iter();
    let symbol = symbols.rfind(|(_, n)| n.is("symbol") && n.arg_str(0) == Some(name));
    let (symbol, _) = symbol.ok_or_else(missing)?;
    let mut inner = root_lists(&text[symbol.clone()])?.lists.into_iter();
    let place = inner.find(|(_, n)| n.is("extends"));
    let (place, _) = place.ok_or_else(missing)?;
    Ok(format!(
        "{}(extends {}){}",
        &text[..symbol.start + place.start],
        quote(parent),
        &text[symbol.start + place.end..]
    ))
}

/// Refuses another symbol by the name of a parent: what is derived from it would become another part.
fn same_parent(changes: &Changes, from: &Path, to: &Path, name: &str) -> Result<(), ApiError> {
    let read = |library: &Path, name: &str| {
        let text = source(changes, library, name)?;
        let root = parse(&text).map_err(|e| invalid(format!("{}: {e}", library.display())))?;
        let found = root
            .children("symbol")
            .filter(|s| s.arg_str(0) == Some(name));
        Ok::<_, ApiError>(found.last().map(|s| {
            let mut out = String::new();
            write_plain(s, &mut out);
            (out, s.value("extends").map(str::to_owned))
        }))
    };
    let mut name = name.to_owned();
    for _ in 0..100 {
        // A parent that is not there is for the copy to report.
        let (Some((ours, base)), Some((theirs, _))) = (read(from, &name)?, read(to, &name)?) else {
            return Ok(());
        };
        if ours != theirs {
            return Err(invalid(format!(
                "{} has another symbol {name}, which it would be derived from: copy {name} as well in the same call, under a name of its own",
                to.display()
            )));
        }
        let Some(base) = base else { return Ok(()) };
        name = base;
    }
    Ok(())
}

fn footprints(steps: &[Step], action: &str, changes: &mut Changes) -> Result<(), ApiError> {
    let file = |library: &Path, name: &str| library.join(format!("{name}.kicad_mod"));
    for step in steps {
        let from = file(&step.from.0, good_name(step.from.1)?);
        let text = changes.text(&from)?;
        let text = text.ok_or_else(|| invalid(format!("{} is missing", from.display())))?;
        if let Some(target) = &step.to {
            let to = file(&target.library, target.name);
            if changes.exists(&to) {
                return Err(invalid(format!("{} exists already", to.display())));
            }
            let new = library::rename_footprint(&text, target.name);
            let new = new.map_err(|e| invalid(format!("{}: {e}", from.display())))?;
            changes.write(&to, new);
        }
        if action != "copy" {
            changes.delete(&from);
        }
    }
    Ok(())
}

/// What differs from one saving to the next.
fn is_of_saving(node: &Node) -> bool {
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

/// A list in one spelling, without what differs from one saving to the next.
fn write_plain(node: &Node, out: &mut String) {
    match node {
        Node::List(_) if is_of_saving(node) => {}
        Node::List(items) => {
            out.push('(');
            for item in items {
                write_plain(item, out);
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

/// The content of a footprint by what it is about.
fn content(text: &str) -> Result<BTreeMap<&'static str, Vec<String>>, ApiError> {
    let root = parse(text).map_err(|e| invalid(e.to_string()))?;
    let mut out: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for node in root.lists().filter(|n| !is_of_saving(n)) {
        let about = match node.head().unwrap_or_default() {
            "pad" => "pads",
            "model" => "models",
            "property" | "fp_text" | "descr" | "tags" => "texts",
            head if head.starts_with("fp_") => "drawing",
            "zone" => "zones",
            _ => "settings",
        };
        let mut text = String::new();
        write_plain(node, &mut text);
        out.entry(about).or_default().push(text);
    }
    for list in out.values_mut() {
        list.sort();
    }
    Ok(out)
}

fn compare(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let place = Place::of_project(kicad, args)?;
    let changes = Changes::default();
    let kind = LibraryKind::Footprint;
    let ours_at = place.library(kind, args.needs_text("library")?, &changes)?;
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
    // A library may lie in a repository of its own, with folders that are no footprints.
    let read = ours_at.read_dir();
    let read = read.map_err(|e| invalid(format!("{}: {e}", ours_at.display())))?;
    let mut files: Vec<_> = read.flatten().map(|e| e.path()).collect();
    files.retain(|f| f.is_file() && f.extension().is_some_and(|e| e == "kicad_mod"));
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
            Some(other) => match (content(&ours), content(&other)) {
                (Ok(a), Ok(b)) => {
                    let all: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                    let differ = all.into_iter().filter(|k| a.get(*k) != b.get(*k));
                    let differ: Vec<_> = differ.collect();
                    if differ.is_empty() {
                        "same"
                    } else {
                        row["differs"] = json!(differ);
                        "changed"
                    }
                }
                (a, b) => {
                    let (library, why) = match a {
                        Err(e) => (&ours_at, e),
                        Ok(_) => (&theirs, b.err().unwrap_or_else(|| invalid(""))),
                    };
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
