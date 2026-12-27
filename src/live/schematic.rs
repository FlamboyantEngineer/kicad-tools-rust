//! The commands of an open schematic.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;
use std::path::{Path, PathBuf};

use ecad_model::Design;

use super::document::checked_vector;
use super::proto::Message;
use super::{ApiError, Document};
use crate::sch::resolve_path;

/// An open schematic: all its sheets, or one after [`Schematic::on`]. Its items, undo steps, selection
/// and exports are those of [`Document`].
#[derive(Debug, Clone)]
pub struct Schematic(Document);

impl Deref for Schematic {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.0
    }
}

/// One sheet of the hierarchy. A sheet file used twice is there twice.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    /// The identifiers from the root down, joined as `/a/b`.
    pub path: String,
    /// The sheet's name.
    pub name: String,
    /// The names from the root down, `/` for the root and `/Power/` below it.
    pub names: String,
    /// The sheet's file, as its parent names it.
    pub file: String,
    /// The page number.
    pub page: String,
    /// Its place in the hierarchy; 0 for a root sheet.
    pub depth: usize,
    spec: Message,
}

/// The text form of a `common.types.SheetPath`.
pub(super) fn path_text(path: &Message) -> String {
    let mut out = String::new();
    for id in path.messages("path") {
        out.push('/');
        out.push_str(id.text("value"));
    }
    out
}

impl Schematic {
    /// Treats a document as a schematic, all its sheets.
    pub fn new(document: &Document) -> Self {
        // KiCad's window may have one sheet open and name it here.
        let mut spec = document.spec().clone();
        spec.clear("sheet_path");
        Self(Document::new(document.client().clone(), spec))
    }

    /// The same schematic with item commands limited to one sheet. New items go to that sheet.
    #[must_use]
    pub fn on(&self, sheet: &Sheet) -> Self {
        let spec = self.spec().clone().with("sheet_path", sheet.spec.clone());
        Self(Document::new(self.client().clone(), spec))
    }

    /// Every sheet, parents before children.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn sheets(&self) -> Result<Vec<Sheet>, ApiError> {
        fn add(sheet: &Message, depth: usize, out: &mut Vec<Sheet>) {
            let spec = sheet.message("path").cloned();
            let spec = spec.unwrap_or_else(|| Message::new("common.types.SheetPath"));
            out.push(Sheet {
                path: path_text(&spec),
                name: sheet.text("name").into(),
                names: spec.text("path_human_readable").into(),
                file: sheet.text("filename").into(),
                page: sheet.text("page_number").into(),
                depth,
                spec,
            });
            for child in sheet.messages("children") {
                add(child, depth + 1, out);
            }
        }
        let command = Message::new("schematic.commands.GetSchematicHierarchy");
        let reply = self.call_for(command, &["top_level_sheets.children.path.path"])?;
        let mut out = Vec::new();
        for sheet in reply.messages("top_level_sheets") {
            add(sheet, 0, &mut out);
        }
        Ok(out)
    }

    /// The nets: a name with the identifiers of its items by sheet path. `types` limits the items, for
    /// example to `KOT_SCH_PIN`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn nets(&self, types: &[&str]) -> Result<Vec<Net>, ApiError> {
        let command = Message::new("schematic.commands.GetSchematicNetlist");
        let command = command.try_with_all("types", types)?;
        let fields = [
            "nets.name",
            "nets.sheets.path.path",
            "nets.sheets.items.value",
        ];
        let reply = self.call_long_for(command, &fields)?;
        Ok(reply
            .messages("nets")
            .map(|net| Net {
                name: net.text("name").into(),
                items: net
                    .messages("sheets")
                    .map(|s| {
                        let path = s.message("path").map(path_text).unwrap_or_default();
                        let ids = s.messages("items").map(|i| i.text("value").to_owned());
                        (path, ids.collect())
                    })
                    .collect(),
            })
            .collect())
    }

    /// The files of all sheets with their unsaved changes: the path from the project's folder and the
    /// text in KiCad's format.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn files(&self) -> Result<BTreeMap<PathBuf, String>, ApiError> {
        Ok(self.named_files()?.0)
    }

    /// [`Schematic::files`], and for the name under which this library's reader asks for each sheet
    /// its path there. The reader does not know the project's folder, so the two can differ.
    fn named_files(&self) -> Result<Files, ApiError> {
        let project = self.folder();
        let mut out = BTreeMap::new();
        let mut names = HashMap::new();
        // The folders of the sheets above, for us and for the reader.
        let mut above: Vec<(PathBuf, String)> = Vec::new();
        for sheet in self.sheets()? {
            above.truncate(sheet.depth);
            let (folder, asked) = above.last().cloned().unwrap_or_default();
            let file = sheet_file(&project, &folder, &sheet.file);
            let asked = resolve_path("", &asked, &sheet.file);
            above.push((
                file.parent().map(PathBuf::from).unwrap_or_default(),
                asked.rsplit_once('/').map_or("", |(f, _)| f).to_owned(),
            ));
            names.insert(asked, file.clone());
            if let Entry::Vacant(entry) = out.entry(file) {
                entry.insert(self.on(&sheet).to_text()?);
            }
        }
        Ok((out, names))
    }

    /// The schematic with its unsaved changes as this library reads it from files.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn design(&self) -> Result<Design, ApiError> {
        let (files, names) = self.named_files()?;
        let folder = self.folder();
        let name = format!("{}.kicad_sch", self.project_name());
        let read = |path: &str| {
            let is = |extension: &str| path.to_ascii_lowercase().ends_with(extension);
            if is(".kicad_sch") {
                // Never from disk: the file there lacks the unsaved changes, and nobody would know. The
                // reader reports a sheet that is not found.
                let sheet = names.get(path).and_then(|file| files.get(file));
                let sheet = sheet.or_else(|| files.get(&sheet_file(&folder, "".as_ref(), path)));
                return sheet.cloned();
            }
            // The project's settings are not part of the schematic. The board is left out.
            let text = std::fs::read_to_string(folder.join(path.replace('\\', "/")));
            text.ok().filter(|_| !is(".kicad_pcb"))
        };
        crate::read_project_with(&name, read).map_err(|e| ApiError::UnexpectedAnswer(e.to_string()))
    }

    /// Places a symbol of a library and returns it. `at` is in millimetres, `angle` 0, 90, 180 or 270.
    /// The library has to be loaded.
    ///
    /// # Errors
    /// For another angle or a place that is none, or as [`Client::call`](super::Client::call).
    pub fn place(
        &self,
        library: &str,
        name: &str,
        at: [f64; 2],
        angle: u16,
        unit: u32,
        reference: Option<&str>,
    ) -> Result<Message, ApiError> {
        let mut command = Message::new("schematic.commands.PlaceSymbolFromLibrary")
            .with("lib_id.library_nickname", library)
            .with("lib_id.entry_name", name)
            .with("position", checked_vector(at)?)
            .with("orientation", orientation(angle)?)
            .with("unit.unit", i64::from(unit));
        if let Some(reference) = reference {
            command.set("reference", reference);
        }
        let reply = self.call_for(command, &["item"])?;
        let item = reply.message("item").and_then(Message::unpack);
        item.ok_or_else(|| ApiError::UnexpectedAnswer("KiCad placed no symbol".into()))
    }

    /// Changes the schematic to match the board's references, values and other properties, as Update
    /// Schematic from PCB does. `settings` is a `common.commands.BackAnnotationSettings`; the answer is
    /// a `common.commands.BackAnnotationResponse`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn update_from_board(
        &self,
        board: &super::Board,
        settings: &Message,
    ) -> Result<Message, ApiError> {
        let command = Message::new("common.commands.UpdateSchematicFromBoard")
            .with("board", board.spec().clone())
            .with("schematic", self.spec().clone())
            .try_with("settings", settings.clone())?;
        let fields = ["error_count", "warning_count", "change_count", "report"];
        self.client().call_long_for(&command, &fields)
    }
}

/// A net of the schematic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Net {
    /// Its name.
    pub name: String,
    /// The identifiers of its items by sheet path.
    pub items: Vec<(String, Vec<String>)>,
}

/// KiCad's name of a quarter turn.
pub(super) fn orientation(angle: u16) -> Result<&'static str, ApiError> {
    match angle % 360 {
        0 => Ok("SSO_0"),
        90 => Ok("SSO_90"),
        180 => Ok("SSO_180"),
        270 => Ok("SSO_270"),
        _ => Err(ApiError::Invalid(
            "a symbol turns by 0, 90, 180 or 270 degrees".into(),
        )),
    }
}

/// The text of each sheet file, and the file for each name the reader asks for.
type Files = (BTreeMap<PathBuf, String>, HashMap<String, PathBuf>);

/// Where the file is that a sheet in `folder` names `name`: a path from the project's folder, unless
/// it is elsewhere. `${KIPRJMOD}` is the project's folder, wherever it is used.
fn sheet_file(project: &Path, folder: &Path, name: &str) -> PathBuf {
    let name = name.replace('\\', "/");
    let file = match name.rsplit_once("${KIPRJMOD}/") {
        Some((_, rest)) => plain(rest.as_ref()),
        None => plain(&folder.join(&name)),
    };
    let inside = file.strip_prefix(plain(project)).map(Path::to_owned);
    inside.unwrap_or(file)
}

/// A path without `.` and `..`, as far as it can be told without the disk.
pub(super) fn plain(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}
