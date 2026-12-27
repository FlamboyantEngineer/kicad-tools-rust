//! What boards and schematics have in common: items, undo steps, the selection, saving and exports.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::client::{deadline, is_over};
use super::proto::{Message, Value};
use super::{ApiError, Board, Client, DocumentKind, Project, Schematic};
use crate::paths::without_prefix;

/// What [`Document::found`] reads.
pub(super) const FOUND: &[&str] = &["status", "items"];

/// Millimetres as KiCad's nanometres. What is no number gives 0, and what is beyond the range of
/// the result its end; [`Board::move_footprints`](super::Board::move_footprints) and the other
/// commands that take millimetres refuse both.
pub fn nm(mm: f64) -> i64 {
    (mm * 1e6).round() as i64
}

/// KiCad's nanometres as millimetres.
pub fn to_mm(nm: i64) -> f64 {
    nm as f64 / 1e6
}

/// KiCad's board and this library's readers end here, in millimetres from the origin.
const REACH: f64 = 2_147.483_637;

/// [`nm`] for a coordinate from outside.
pub(super) fn checked_nm(mm: f64) -> Result<i64, ApiError> {
    if mm.abs() <= REACH {
        return Ok(nm(mm));
    }
    Err(ApiError::Invalid(format!(
        "{mm} mm is no place in a document: it reaches from -{REACH} to {REACH} mm"
    )))
}

/// [`vector`] for a place from outside.
pub(super) fn checked_vector([x, y]: [f64; 2]) -> Result<Message, ApiError> {
    Ok(Message::new("common.types.Vector2")
        .with("x_nm", checked_nm(x)?)
        .with("y_nm", checked_nm(y)?))
}

/// An angle in degrees from outside.
pub(super) fn checked_angle(degrees: f64) -> Result<f64, ApiError> {
    if degrees.is_finite() {
        return Ok(degrees);
    }
    Err(ApiError::Invalid(format!("{degrees} is no angle")))
}

/// A path as KiCad needs it: relative ones start at this program's folder, not at KiCad's.
pub(super) fn full(path: &Path) -> Result<String, ApiError> {
    let full = std::path::absolute(path).map_err(|e| ApiError::Invalid(e.to_string()))?;
    let text = full.to_str().map(|text| without_prefix(text).into_owned());
    text.ok_or_else(|| ApiError::Invalid(format!("{} is not valid Unicode", full.display())))
}

/// An identifier to compare: KiCad takes them in capitals too and answers in small letters.
pub(super) fn same_id(id: &str) -> String {
    id.to_ascii_lowercase()
}

/// A position or size in millimetres as a `common.types.Vector2`; [`nm`] says what becomes of numbers
/// that are none.
pub fn vector(x: f64, y: f64) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", nm(x))
        .with("y_nm", nm(y))
}

/// A `common.types.KIID`.
pub fn id(value: &str) -> Message {
    Message::new("common.types.KIID").with("value", value)
}

/// The identifier of an item. Fields and charts keep it in a part of theirs.
pub fn item_id(item: &Message) -> &str {
    match item.kind() {
        "Field" => item.text("text.id.value"),
        "DrillChart" | "StackupTable" => item.text("table.id.value"),
        _ if item.has_field("id") => item
            .message("id")
            .filter(|m| m.has_field("value"))
            .map_or("", |m| m.text("value")),
        _ => "",
    }
}

/// The documents that are open.
impl Client {
    /// The open documents of a type such as `DOCTYPE_PCB`; none when this KiCad has no editor for it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn documents(&self, kind: &str) -> Result<Vec<Document>, ApiError> {
        let command = Message::new("common.commands.GetOpenDocuments").try_with("type", kind)?;
        match self.call_for(&command, &["documents.type"]) {
            Ok(reply) => Ok(reply
                .messages("documents")
                .map(|d| Document::new(self.clone(), d.clone()))
                .collect()),
            Err(e) if e.is_unsupported() => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The open board.
    ///
    /// # Errors
    /// When none is open, or as [`Client::call`].
    pub fn board(&self) -> Result<Board, ApiError> {
        let mut found = self.documents("DOCTYPE_PCB")?;
        if found.is_empty() {
            return Err(ApiError::NoDocument(DocumentKind::Board));
        }
        Ok(Board::new(found.swap_remove(0)))
    }

    /// The open schematic, all its sheets.
    ///
    /// # Errors
    /// When none is open, or as [`Client::call`].
    pub fn schematic(&self) -> Result<Schematic, ApiError> {
        let mut found = self.documents("DOCTYPE_SCHEMATIC")?;
        if found.is_empty() {
            return Err(ApiError::NoDocument(DocumentKind::Schematic));
        }
        Ok(Schematic::new(&found.swap_remove(0)))
    }

    /// Opens a file of type `kind`, such as `DOCTYPE_SCHEMATIC`. Only a KiCad without a window
    /// ([`Server`](super::Server)) can.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn open_document(&self, path: &Path, kind: &str) -> Result<Document, ApiError> {
        self.document_command("OpenDocument", path, kind)
    }

    /// Makes a document, with its project if there is none, in memory until it is saved. Only a
    /// KiCad without a window can.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn create_document(&self, path: &Path, kind: &str) -> Result<Document, ApiError> {
        self.document_command("CreateDocument", path, kind)
    }

    fn document_command(&self, name: &str, path: &Path, kind: &str) -> Result<Document, ApiError> {
        let command = Message::new(&format!("common.commands.{name}"))
            .try_with("type", kind)?
            .with("path", full(path)?);
        let reply = self.call_long_for(&command, &["document.type"])?;
        let spec = reply.message("document").cloned();
        let spec =
            spec.ok_or_else(|| ApiError::UnexpectedAnswer("KiCad opened no document".into()))?;
        Ok(Document::new(self.clone(), spec))
    }
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReport {
    /// The files.
    pub files: Vec<PathBuf>,
    /// KiCad's warning, or empty.
    pub warning: String,
}

/// An open document. [`Board`](super::Board) and [`Schematic`](super::Schematic) add their own
/// commands.
#[derive(Debug, Clone)]
pub struct Document {
    client: Client,
    spec: Message,
}

impl Document {
    /// The document `spec` (`common.types.DocumentSpecifier`) names.
    pub fn new(client: Client, spec: Message) -> Self {
        Self { client, spec }
    }

    /// The connection.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// How KiCad names the document.
    pub fn spec(&self) -> &Message {
        &self.spec
    }

    /// The project's folder.
    pub fn folder(&self) -> PathBuf {
        self.spec.text("project.path").into()
    }

    /// The project's name.
    pub fn project_name(&self) -> &str {
        self.spec.text("project.name")
    }

    /// The document's file. A library item has none, nor has a schematic without a project.
    pub fn path(&self) -> Option<PathBuf> {
        let (name, extension) = match self.spec.enumeration("type").as_str() {
            "DOCTYPE_PCB" => (self.spec.text("board_filename"), ""),
            "DOCTYPE_SCHEMATIC" => (self.project_name(), ".kicad_sch"),
            "DOCTYPE_PROJECT" => (self.project_name(), ".kicad_pro"),
            _ => return None,
        };
        (!name.is_empty()).then(|| self.folder().join(format!("{name}{extension}")))
    }

    /// The settings of the document's project.
    pub fn project(&self) -> Project {
        Project::new(self.client.clone(), self.spec.clone())
    }

    /// Fills the field of `command` that names the document and sends it.
    ///
    /// # Errors
    /// As [`Client::call`]. When the command has no such field, [`ApiError::Invalid`].
    pub fn call(&self, command: Message) -> Result<Message, ApiError> {
        self.client.call(&self.address(command)?)
    }

    /// [`Document::call`] for an answer of which `fields` are read.
    pub(super) fn call_for(&self, command: Message, fields: &[&str]) -> Result<Message, ApiError> {
        self.client.call_for(&self.address(command)?, fields)
    }

    /// [`Document::call_for`] for what may take long.
    pub(super) fn call_long_for(
        &self,
        command: Message,
        fields: &[&str],
    ) -> Result<Message, ApiError> {
        self.client.call_long_for(&self.address(command)?, fields)
    }

    fn address(&self, command: Message) -> Result<Message, ApiError> {
        let path = ["document", "board", "header"]
            .into_iter()
            .find(|f| command.has_field(f))
            .ok_or_else(|| ApiError::Invalid(format!("{} names no document", command.name())))?;
        let path = if path == "header" {
            "header.document"
        } else {
            path
        };
        Ok(command.with(path, self.spec.clone()))
    }

    fn command(name: &str) -> Message {
        Message::new(&format!("common.commands.{name}"))
    }

    fn with_ids(command: Message, field: &str, ids: &[&str]) -> Message {
        command.with_all(field, ids.iter().map(|i| id(i)))
    }

    /// The items an answer holds in `field`, unpacked. Types this version does not know stay packed.
    pub(super) fn unpacked(reply: &Message, field: &str) -> Vec<Message> {
        reply
            .messages(field)
            .map(|any| any.unpack().unwrap_or_else(|| any.clone()))
            .collect()
    }

    pub(super) fn found(reply: &Message) -> Result<Vec<Message>, ApiError> {
        let status = reply.enumeration("status");
        if status == "IRS_OK" || status == "IRS_UNKNOWN" {
            return Ok(Self::unpacked(reply, "items"));
        }
        Err(ApiError::Refused {
            status,
            message: "the items could not be read".into(),
        })
    }

    // ---- Items ----

    /// The items of the given types, such as `KOT_PCB_TRACE`. No type means every type.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn items(&self, types: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetItems").try_with_all("types", types)?;
        Self::found(&self.call_for(command, FOUND)?)
    }

    /// The items with these identifiers.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn items_by_id(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("GetItemsById"), "items", ids);
        Self::found(&self.call_for(command, FOUND)?)
    }

    /// Adds items and returns them as KiCad stored them.
    ///
    /// # Errors
    /// [`ApiError::Rejected`] when KiCad refuses one; the others are there unless the call is inside
    /// [`Document::commit`].
    pub fn create(&self, items: &[Message]) -> Result<Vec<Message>, ApiError> {
        self.create_in(items, None)
    }

    /// [`Document::create`] inside a container, such as a footprint.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn create_in(
        &self,
        items: &[Message],
        container: Option<&str>,
    ) -> Result<Vec<Message>, ApiError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut command = Self::command("CreateItems").with_all("items", items.to_vec());
        if let Some(container) = container {
            command.set("container", id(container));
        }
        self.accepted(command, "created_items", Some(items.len()))
    }

    /// Changes items, matched by identifier, to what is given, and returns them as KiCad stored them.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn update(&self, items: &[Message]) -> Result<Vec<Message>, ApiError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let command = Self::command("UpdateItems").with_all("items", items.to_vec());
        self.accepted(command, "updated_items", Some(items.len()))
    }

    /// Sends a command and checks the status of every item in `field` of the answer, which has to be
    /// `expected` ones if that is known.
    pub(super) fn accepted(
        &self,
        command: Message,
        field: &str,
        expected: Option<usize>,
    ) -> Result<Vec<Message>, ApiError> {
        let status = format!("{field}.status.code");
        let item = format!("{field}.item");
        let reply = self.call_for(command, &["status", &status, &item])?;
        let expected = expected.unwrap_or_else(|| reply.messages(field).count());
        let status = reply.enumeration("status");
        if status != "IRS_OK" {
            return Err(ApiError::Refused {
                status,
                message: "the items were not taken".into(),
            });
        }
        let mut out = Vec::new();
        for (index, result) in reply.messages(field).enumerate() {
            let status = result.enumeration("status.code");
            if status != "ISC_OK" {
                return Err(ApiError::Rejected {
                    index,
                    status,
                    message: result.text("status.error_message").into(),
                });
            }
            out.extend(Self::unpacked(result, "item"));
        }
        if out.len() == expected {
            Ok(out)
        } else {
            Err(ApiError::Rejected {
                index: out.len(),
                status: "ISC_UNKNOWN".into(),
                message: format!("KiCad answered for {} of {expected} items", out.len()),
            })
        }
    }

    /// Deletes items.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn delete(&self, ids: &[&str]) -> Result<(), ApiError> {
        if ids.is_empty() {
            return Ok(());
        }
        let command = Self::with_ids(Self::command("DeleteItems"), "item_ids", ids);
        let fields = ["deleted_items.status", "deleted_items.id.value"];
        let reply = self.call_for(command, &fields)?;
        let mut done = Vec::new();
        for (index, result) in reply.messages("deleted_items").enumerate() {
            let status = result.enumeration("status");
            if status != "IDS_OK" {
                return Err(ApiError::Rejected {
                    index,
                    status,
                    message: result.text("id.value").into(),
                });
            }
            done.push(same_id(result.text("id.value")));
        }
        match ids.iter().position(|i| !done.contains(&same_id(i))) {
            None => Ok(()),
            Some(index) => Err(ApiError::Rejected {
                index,
                status: "IDS_UNKNOWN".into(),
                message: format!("KiCad did not say that it deleted {}", ids[index]),
            }),
        }
    }

    /// Makes the changes in `change` one step of KiCad's undo named `title`. An error or a panic drops
    /// them all. KiCad's window shows them at the end.
    ///
    /// KiCad allows one open step for each [`Client`] and its clones, so only one thread can be here.
    ///
    /// # Errors
    /// The error of `change`, or KiCad's. When the last command itself gets no answer
    /// ([`ApiError::is_uncertain`]), the step may be there. [`ApiError::StepOpen`] when KiCad did not
    /// confirm that it dropped the step.
    pub fn commit<T>(
        &self,
        title: &str,
        change: impl FnOnce(&Self) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        /// Drops the step when `change` panics: KiCad would keep it open and refuse the next one.
        struct Open<'a> {
            document: &'a Document,
            step: Option<Message>,
            title: &'a str,
            pending: bool,
        }
        impl Open<'_> {
            fn end(&mut self, action: &str) -> Result<(), ApiError> {
                self.pending = false;
                let mut command = Document::command("EndCommit")
                    .with("action", action)
                    .with("message", self.title);
                if let Some(step) = &self.step {
                    command.set("id", step.clone());
                }
                self.document.call(command).map(drop)
            }

            /// Drops the step because of `cause`, and returns what to tell the caller.
            fn cancel(&mut self, cause: ApiError) -> ApiError {
                match self.end("CMA_DROP") {
                    Ok(()) => cause,
                    Err(drop) => ApiError::StepOpen {
                        cause: Box::new(cause),
                        drop: Box::new(drop),
                    },
                }
            }
        }
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                if self.pending {
                    // A value that is being dropped has nobody to report to.
                    let _ = self.end("CMA_DROP");
                }
            }
        }

        let mut open = Open {
            document: self,
            step: None,
            title,
            pending: false,
        };
        match self.call_for(Self::command("BeginCommit"), &["id.value"]) {
            Ok(reply) => open.step = reply.message("id").cloned(),
            // KiCad opens the step once it gets to the command, or has opened it.
            Err(e @ (ApiError::NoAnswer(_) | ApiError::UnexpectedAnswer(_))) => {
                return Err(match open.cancel(e) {
                    // There is no step to drop.
                    ApiError::StepOpen { cause, drop }
                        if matches!(*drop, ApiError::Refused { .. }) && !drop.is_busy() =>
                    {
                        *cause
                    }
                    e => e,
                });
            }
            Err(e) => return Err(e),
        }
        open.pending = true;
        let done = match change(self) {
            Ok(done) => done,
            Err(e) => return Err(open.cancel(e)),
        };
        match open.end("CMA_COMMIT") {
            Ok(()) => Ok(done),
            Err(e) if e.is_uncertain() => Err(e),
            // An open step would swallow later changes.
            Err(e) => Err(open.cancel(e)),
        }
    }

    /// Adds what `text` holds in KiCad's file format, as pasting does, and returns the new items.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn paste(&self, text: &str) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("ParseAndCreateItemsFromString").with("contents", text);
        self.accepted(command, "created_items", None)
    }

    /// The boxes around items as `[left, top, right, bottom]` in millimetres, by identifier. Items KiCad
    /// has no box for are left out. `with_text` counts the texts of a footprint.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn bounds(
        &self,
        ids: &[&str],
        with_text: bool,
    ) -> Result<Vec<(String, [f64; 4])>, ApiError> {
        let mode = if with_text {
            "BBM_ITEM_AND_CHILD_TEXT"
        } else {
            "BBM_ITEM_ONLY"
        };
        let command = Self::command("GetBoundingBox").with("mode", mode);
        let fields = ["items.value", "boxes.position.x_nm", "boxes.size.x_nm"];
        let reply = self.call_for(Self::with_ids(command, "items", ids), &fields)?;
        Ok(reply
            .messages("items")
            .zip(reply.messages("boxes"))
            .map(|(item, b)| {
                let (x, y) = (b.int("position.x_nm"), b.int("position.y_nm"));
                let (w, h) = (b.int("size.x_nm"), b.int("size.y_nm"));
                let edges = [x, y, x.saturating_add(w), y.saturating_add(h)].map(to_mm);
                (item.text("value").to_owned(), edges)
            })
            .collect())
    }

    /// Whether a point in millimetres hits an item.
    ///
    /// # Errors
    /// For a point that is none, or as [`Client::call`].
    pub fn hit(&self, item: &str, x: f64, y: f64, tolerance: f64) -> Result<bool, ApiError> {
        let command = Self::command("HitTest")
            .with("id", id(item))
            .with("position", checked_vector([x, y])?)
            .with("tolerance", checked_nm(tolerance)?);
        Ok(self.call_for(command, &["result"])?.enumeration("result") == "HTR_HIT")
    }

    // ---- Selection ----

    /// The selected items, of the given types if any are named.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn selection(&self, types: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetSelection").try_with_all("types", types)?;
        Ok(Self::unpacked(
            &self.call_for(command, &["items"])?,
            "items",
        ))
    }

    /// Selects items beside those selected, and returns the selection.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn select(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("AddToSelection"), "items", ids);
        Ok(Self::unpacked(
            &self.call_for(command, &["items"])?,
            "items",
        ))
    }

    /// Takes items out of the selection, and returns the rest.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn deselect(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("RemoveFromSelection"), "items", ids);
        Ok(Self::unpacked(
            &self.call_for(command, &["items"])?,
            "items",
        ))
    }

    /// Selects nothing.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn clear_selection(&self) -> Result<(), ApiError> {
        self.call(Self::command("ClearSelection")).map(drop)
    }

    /// Shows items in the editor.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn focus(&self, ids: &[&str]) -> Result<(), ApiError> {
        self.call(Self::with_ids(Self::command("FocusOnItems"), "items", ids))
            .map(drop)
    }

    // ---- File ----

    /// The document with its unsaved changes, in KiCad's file format. A schematic gives the sheet it is
    /// bound to.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn to_text(&self) -> Result<String, ApiError> {
        let command = Self::command("SaveDocumentToString");
        let reply = self.call_long_for(command, &["contents"])?;
        Ok(reply.text("contents").to_owned())
    }

    /// Whether there are unsaved changes. `None` when KiCad does not tell.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn is_modified(&self) -> Result<Option<bool>, ApiError> {
        let command = Self::command("GetDocumentModifiedState");
        let reply = self.call_for(command, &["state"])?;
        Ok(match reply.enumeration("state").as_str() {
            "DMS_MODIFIED" => Some(true),
            "DMS_UNMODIFIED" => Some(false),
            _ => None,
        })
    }

    /// Saves the document.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn save(&self) -> Result<(), ApiError> {
        self.call_long_for(Self::command("SaveDocument"), &[])
            .map(drop)
    }

    /// Saves a copy; the open document keeps its name and its unsaved changes.
    ///
    /// # Errors
    /// When the file exists and `overwrite` is off, or as [`Client::call`].
    pub fn save_copy(
        &self,
        path: &Path,
        overwrite: bool,
        with_project: bool,
    ) -> Result<(), ApiError> {
        let command = Self::command("SaveCopyOfDocument")
            .with("path", full(path)?)
            .with("options.overwrite", overwrite)
            .with("options.include_project", with_project);
        self.call_long_for(command, &[]).map(drop)
    }

    /// Loads the file again. Unsaved changes and the undo history are gone.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn revert(&self) -> Result<(), ApiError> {
        self.call_long_for(Self::command("RevertDocument"), &[])
            .map(drop)
    }

    /// Closes the document. Only a KiCad without a window can.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn close(&self) -> Result<(), ApiError> {
        self.call(Self::command("CloseDocument")).map(drop)
    }

    // ---- Page ----

    /// The title block, a `common.types.TitleBlockInfo`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn title_block(&self) -> Result<Message, ApiError> {
        self.call_for(Self::command("GetTitleBlockInfo"), &["title"])
    }

    /// Changes the title block.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_title_block(&self, title_block: &Message) -> Result<(), ApiError> {
        let command = Self::command("SetTitleBlockInfo");
        self.call(command.try_with("title_block", title_block.clone())?)
            .map(drop)
    }

    /// The page, a `common.types.PageSettings`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn page(&self) -> Result<Message, ApiError> {
        self.call_for(Self::command("GetPageSettings"), &["page_size"])
    }

    /// Changes the page and returns it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_page(&self, page: &Message) -> Result<Message, ApiError> {
        let command = Self::command("SetPageSettings");
        self.call(command.try_with("page_settings", page.clone())?)
    }

    // ---- Variants ----

    /// The design variants with their descriptions.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn variants(&self) -> Result<Vec<(String, String)>, ApiError> {
        let fields = ["variants.name", "variants.description"];
        let reply = self.call_for(Self::command("GetVariants"), &fields)?;
        Ok(reply
            .messages("variants")
            .map(|v| (v.text("name").to_owned(), v.text("description").to_owned()))
            .collect())
    }

    /// Adds a variant.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn add_variant(&self, name: &str, description: &str) -> Result<(), ApiError> {
        let command = Self::command("AddVariant").with("name", name);
        self.call(command.with("description", description))
            .map(drop)
    }

    /// Deletes a variant.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn delete_variant(&self, name: &str) -> Result<(), ApiError> {
        self.call(Self::command("DeleteVariant").with("name", name))
            .map(drop)
    }

    /// Renames a variant.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn rename_variant(&self, old: &str, new: &str) -> Result<(), ApiError> {
        let command = Self::command("RenameVariant").with("old_name", old);
        self.call(command.with("new_name", new)).map(drop)
    }

    /// Describes a variant.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn describe_variant(&self, name: &str, description: &str) -> Result<(), ApiError> {
        let command = Self::command("SetVariantDescription").with("name", name);
        self.call(command.with("description", description))
            .map(drop)
    }

    /// Copies a variant.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn copy_variant(&self, from: &str, to: &str) -> Result<(), ApiError> {
        let command = Self::command("CopyVariant").with("old_name", from);
        self.call(command.with("new_name", to)).map(drop)
    }

    /// The variant the editor shows; `None` for the base design.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn current_variant(&self) -> Result<Option<String>, ApiError> {
        let reply = self.call_for(Self::command("GetCurrentVariant"), &["name"])?;
        Ok(reply.has("name").then(|| reply.text("name").to_owned()))
    }

    /// Shows a variant, or the base design.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn show_variant(&self, name: Option<&str>) -> Result<(), ApiError> {
        let mut command = Self::command("SetCurrentVariant");
        if let Some(name) = name {
            command.set("name", name);
        }
        self.call(command).map(drop)
    }

    // ---- Exports ----

    /// Has this KiCad run an export. `job` is a command such as `board.jobs.RunBoardJobExportGerbers` or
    /// `schematic.jobs.RunSchematicJobExportPdf` with its options; [`export::Kind::job`](super::export::Kind::job) gives
    /// ones that work. `output` is the file or folder.
    ///
    /// A KiCad with a window exports what is open. One without a window, such as a [`Server`](super::Server), exports the design
    /// as it was when it was opened: use [`Document::export_current`] unless nothing has changed since.
    ///
    /// # Errors
    /// When KiCad reports an error, or as [`Client::call`].
    pub fn export(&self, job: Message, output: &Path) -> Result<JobReport, ApiError> {
        if !job.has_field("job_settings") {
            return Err(ApiError::Invalid(format!("{} is no export", job.name())));
        }
        let job = job
            .with("job_settings.document", self.spec.clone())
            .with("job_settings.output_path", full(output)?);
        let fields = ["status", "message", "output_path"];
        let reply = self.client.call_long_for(&job, &fields)?;
        let status = reply.enumeration("status");
        let message = reply.text("message").to_owned();
        if status == "JS_ERROR" {
            return Err(ApiError::Refused { status, message });
        }
        Ok(JobReport {
            files: reply
                .texts("output_path")
                .iter()
                .map(PathBuf::from)
                .collect(),
            warning: if status == "JS_WARNING" {
                message
            } else {
                String::new()
            },
        })
    }

    /// Starts a task of KiCad and waits for it. Returns the token its result is asked for with.
    pub(super) fn task(&self, start: Message) -> Result<Message, ApiError> {
        let end = deadline(self.client.options().long_timeout);
        let reply = self.call_long_for(start, &["token.value"])?;
        let token = reply.message("token").cloned();
        let token =
            token.ok_or_else(|| ApiError::UnexpectedAnswer("KiCad started no task".into()))?;
        let ask = Message::new("common.tasks.GetTaskStatus").with("token", token.clone());
        let mut pause = Duration::from_millis(20);
        loop {
            let reply = (self.client).call_long_for(&ask, &["state", "error_message"])?;
            let state = reply.enumeration("state");
            match state.as_str() {
                "TS_COMPLETED" => return Ok(token),
                "TS_RUNNING" if !is_over(end) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(500));
                }
                "TS_RUNNING" => return Err(ApiError::NoAnswer("the task goes on".into())),
                _ => {
                    return Err(ApiError::Refused {
                        status: state,
                        message: reply.text("error_message").into(),
                    });
                }
            }
        }
    }

    /// Changes items by JSON, for programs that edit any property: `changes` has one object per change,
    /// with its item's `id` as text and the members to change as in [`Message::merge_json`]. Several
    /// changes of one item add up. Use inside [`Document::commit`].
    ///
    /// Returns each changed item once, in the order in which `changes` names them first.
    ///
    /// # Errors
    /// When an item is not there or a member does not fit, before anything is sent; or as
    /// [`Document::update`].
    pub fn patch(&self, changes: &[(&str, serde_json::Value)]) -> Result<Vec<Message>, ApiError> {
        self.update(&self.patched(changes)?)
    }

    /// The items as [`Document::patch`] would send them.
    ///
    /// # Errors
    /// As [`Document::patch`].
    pub fn patched(&self, changes: &[(&str, serde_json::Value)]) -> Result<Vec<Message>, ApiError> {
        // KiCad keeps only the last version of an item, so each goes out once with all its changes.
        let mut places = HashMap::new();
        let mut ids = Vec::new();
        for (id, _) in changes {
            if let Entry::Vacant(place) = places.entry(same_id(id)) {
                place.insert(ids.len());
                ids.push(*id);
            }
        }
        let mut out = vec![None; ids.len()];
        for item in self.items_by_id(&ids)? {
            if let Some(place) = places.get(&same_id(item_id(&item))) {
                out[*place].get_or_insert(item);
            }
        }
        for (id, change) in changes {
            let item = places.get(&same_id(id)).and_then(|p| out[*p].as_mut());
            let item = item.ok_or_else(|| ApiError::not_found("item", *id))?;
            item.merge_json(change)
                .map_err(|e| ApiError::Invalid(e.to_string()))?;
            if same_id(item_id(item)) != same_id(id) {
                return Err(ApiError::Invalid(format!("{id} cannot get another id")));
            }
        }
        Ok(out.into_iter().flatten().collect())
    }

    /// The document's text variables replaced in `texts`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn expand(&self, texts: &[&str]) -> Result<Vec<String>, ApiError> {
        let command = Self::command("ExpandTextVariables").with_all("text", texts.to_vec());
        let reply = self.call_for(command, &["text"])?;
        Ok(reply.texts("text").into_iter().map(str::to_owned).collect())
    }

    /// A short description for logs and agents.
    #[cfg(feature = "live-tools")]
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "type": self.spec.enumeration("type"),
            "project": self.project_name(),
            "path": self.path().map(|p| p.to_string_lossy().into_owned()),
        })
    }
}

/// Lets `Vec<&str>` fill an enumeration or text list.
impl From<&&str> for Value {
    fn from(v: &&str) -> Self {
        Self::Text((*v).to_owned())
    }
}
