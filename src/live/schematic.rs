//! The commands of an open schematic.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ops::Deref;
use std::path::PathBuf;

use ecad_model::Design;

use super::proto::Message;
use super::{ApiError, Document, vector};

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
        let reply = self.call(Message::new("schematic.commands.GetSchematicHierarchy"))?;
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
        let reply = self.call_long(command.with_all("types", types.to_vec()))?;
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
        let mut out = BTreeMap::new();
        let mut folders: Vec<PathBuf> = Vec::new();
        for sheet in self.sheets()? {
            // A sheet's file is named from its parent's folder.
            folders.truncate(sheet.depth);
            let base = folders.last().cloned().unwrap_or_default();
            let file = sheet.file.replace('\\', "/").replace("${KIPRJMOD}/", "");
            let file = PathBuf::from(file);
            let file = match file.strip_prefix(self.folder()) {
                Ok(inside) => inside.to_owned(),
                Err(_) => plain(&base.join(file)),
            };
            folders.push(file.parent().map(PathBuf::from).unwrap_or_default());
            if let Entry::Vacant(entry) = out.entry(file) {
                entry.insert(self.on(&sheet).to_text()?);
            }
        }
        Ok(out)
    }

    /// The schematic with its unsaved changes as this library reads it from files.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn design(&self) -> Result<Design, ApiError> {
        let files = self.files()?;
        let folder = self.folder();
        let name = format!("{}.kicad_sch", self.project_name());
        let read = |path: &str| {
            let path = path.replace('\\', "/");
            files.get(&plain(path.as_ref())).cloned().or_else(|| {
                // The project's settings are not part of the schematic. The board is left out.
                let wanted = !path.to_ascii_lowercase().ends_with(".kicad_pcb");
                let text = std::fs::read_to_string(folder.join(&path));
                text.ok().filter(|_| wanted)
            })
        };
        crate::read_project_with(&name, read).map_err(|e| ApiError::Invalid(e.to_string()))
    }

    /// Places a symbol of a library and returns it. `at` is in millimetres, `angle` 0, 90, 180 or 270.
    /// The library has to be loaded.
    ///
    /// # Errors
    /// For another angle, or as [`Client::call`](super::Client::call).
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
            .with("position", vector(at[0], at[1]))
            .with("orientation", orientation(angle)?)
            .with("unit.unit", i64::from(unit));
        if let Some(reference) = reference {
            command.set("reference", reference);
        }
        let reply = self.call(command)?;
        let item = reply.message("item").and_then(Message::unpack);
        item.ok_or_else(|| ApiError::Invalid("KiCad placed no symbol".into()))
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
            .with("settings", settings.clone());
        self.client().call_within(&command, super::document::LONG)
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

/// A path without `.` and `..`, as far as it can be told without the disk.
fn plain(path: &std::path::Path) -> PathBuf {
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
