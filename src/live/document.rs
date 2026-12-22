//! What boards and schematics have in common: items, undo steps, the selection, saving and exports.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use super::proto::{Message, Value};
use super::{ApiError, Client, Project};

/// How long exports, checks and loading may take.
pub(super) const LONG: Duration = Duration::from_mins(10);

/// Millimetres as KiCad's nanometres.
pub fn nm(mm: f64) -> i64 {
    (mm * 1e6).round() as i64
}

/// KiCad's nanometres as millimetres.
pub fn to_mm(nm: i64) -> f64 {
    nm as f64 / 1e6
}

/// A position or size in millimetres as a `common.types.Vector2`.
pub fn vector(x: f64, y: f64) -> Message {
    Message::new("common.types.Vector2")
        .with("x_nm", nm(x))
        .with("y_nm", nm(y))
}

/// A `common.types.KIID`.
pub fn id(value: &str) -> Message {
    Message::new("common.types.KIID").with("value", value)
}

/// An identifier to compare: KiCad takes them in capitals too and answers in small letters.
pub(super) fn same_id(id: &str) -> String {
    id.to_ascii_lowercase()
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

    /// The document's file. A library item has none.
    pub fn path(&self) -> Option<PathBuf> {
        let name = match self.spec.enumeration("type").as_str() {
            "DOCTYPE_PCB" => self.spec.text("board_filename").to_owned(),
            "DOCTYPE_SCHEMATIC" => format!("{}.kicad_sch", self.project_name()),
            "DOCTYPE_PROJECT" => format!("{}.kicad_pro", self.project_name()),
            _ => return None,
        };
        (!name.is_empty()).then(|| self.folder().join(name))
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

    pub(super) fn call_long(&self, command: Message) -> Result<Message, ApiError> {
        self.client.call_within(&self.address(command)?, LONG)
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
        let command = Self::command("GetItems").with_all("types", types.to_vec());
        Self::found(&self.call(command)?)
    }

    /// The items with these identifiers.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn items_by_id(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("GetItemsById"), "items", ids);
        Self::found(&self.call(command)?)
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
        Self::accepted(&self.call(command)?, "created_items", items.len())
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
        Self::accepted(&self.call(command)?, "updated_items", items.len())
    }

    /// Checks the status of every item in an answer.
    pub(super) fn accepted(
        reply: &Message,
        field: &str,
        expected: usize,
    ) -> Result<Vec<Message>, ApiError> {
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
        let reply = self.call(command)?;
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

    /// Makes the changes in `change` one step of KiCad's undo named `title`. An error drops them all.
    /// KiCad's window shows them at the end.
    ///
    /// # Errors
    /// The error of `change`, or KiCad's. When the last command itself gets no answer
    /// ([`ApiError::is_uncertain`]), the step may be there.
    pub fn commit<T>(
        &self,
        title: &str,
        change: impl FnOnce(&Self) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        /// Drops the step when `change` panics: KiCad would keep it open and refuse the next one.
        struct Open<'a>(&'a Document, Option<Message>, &'a str, bool);
        impl Open<'_> {
            fn end(&mut self, action: &str) -> Result<(), ApiError> {
                self.3 = false;
                let mut command = Document::command("EndCommit")
                    .with("action", action)
                    .with("message", self.2);
                if let Some(step) = &self.1 {
                    command.set("id", step.clone());
                }
                self.0.call(command).map(drop)
            }
        }
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                if self.3 {
                    let _ = self.end("CMA_DROP");
                }
            }
        }

        let reply = self.call(Self::command("BeginCommit"))?;
        let mut open = Open(self, reply.message("id").cloned(), title, true);
        let done = change(self)?;
        if let Err(e) = open.end("CMA_COMMIT") {
            // An open step would swallow later changes.
            open.3 = !e.is_uncertain();
            return Err(e);
        }
        Ok(done)
    }

    /// Adds what `text` holds in KiCad's file format, as pasting does, and returns the new items.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn paste(&self, text: &str) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("ParseAndCreateItemsFromString").with("contents", text);
        let reply = self.call(command)?;
        let count = reply.messages("created_items").count();
        Self::accepted(&reply, "created_items", count)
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
        let reply = self.call(Self::with_ids(command, "items", ids))?;
        Ok(reply
            .messages("items")
            .zip(reply.messages("boxes"))
            .map(|(item, b)| {
                let (x, y) = (b.int("position.x_nm"), b.int("position.y_nm"));
                let (w, h) = (b.int("size.x_nm"), b.int("size.y_nm"));
                let edges = [x, y, x + w, y + h].map(to_mm);
                (item.text("value").to_owned(), edges)
            })
            .collect())
    }

    /// Whether a point in millimetres hits an item.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn hit(&self, item: &str, x: f64, y: f64, tolerance: f64) -> Result<bool, ApiError> {
        let command = Self::command("HitTest")
            .with("id", id(item))
            .with("position", vector(x, y))
            .with("tolerance", nm(tolerance));
        Ok(self.call(command)?.enumeration("result") == "HTR_HIT")
    }

    // ---- Selection ----

    /// The selected items, of the given types if any are named.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn selection(&self, types: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetSelection").with_all("types", types.to_vec());
        Ok(Self::unpacked(&self.call(command)?, "items"))
    }

    /// Selects items beside those selected, and returns the selection.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn select(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("AddToSelection"), "items", ids);
        Ok(Self::unpacked(&self.call(command)?, "items"))
    }

    /// Takes items out of the selection, and returns the rest.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn deselect(&self, ids: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::with_ids(Self::command("RemoveFromSelection"), "items", ids);
        Ok(Self::unpacked(&self.call(command)?, "items"))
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
        let reply = self.call_long(Self::command("SaveDocumentToString"))?;
        Ok(reply.text("contents").to_owned())
    }

    /// Whether there are unsaved changes. `None` when KiCad does not tell.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn is_modified(&self) -> Result<Option<bool>, ApiError> {
        let reply = self.call(Self::command("GetDocumentModifiedState"))?;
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
        self.call_long(Self::command("SaveDocument")).map(drop)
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
        let path = std::path::absolute(path).map_err(|e| ApiError::Invalid(e.to_string()))?;
        let command = Self::command("SaveCopyOfDocument")
            .with("path", path.to_string_lossy().into_owned())
            .with("options.overwrite", overwrite)
            .with("options.include_project", with_project);
        self.call_long(command).map(drop)
    }

    /// Loads the file again. Unsaved changes and the undo history are gone.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn revert(&self) -> Result<(), ApiError> {
        self.call_long(Self::command("RevertDocument")).map(drop)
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
        self.call(Self::command("GetTitleBlockInfo"))
    }

    /// Changes the title block.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_title_block(&self, title_block: &Message) -> Result<(), ApiError> {
        let command = Self::command("SetTitleBlockInfo");
        self.call(command.with("title_block", title_block.clone()))
            .map(drop)
    }

    /// The page, a `common.types.PageSettings`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn page(&self) -> Result<Message, ApiError> {
        self.call(Self::command("GetPageSettings"))
    }

    /// Changes the page and returns it.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn set_page(&self, page: &Message) -> Result<Message, ApiError> {
        let command = Self::command("SetPageSettings");
        self.call(command.with("page_settings", page.clone()))
    }

    // ---- Variants ----

    /// The design variants with their descriptions.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn variants(&self) -> Result<Vec<(String, String)>, ApiError> {
        let reply = self.call(Self::command("GetVariants"))?;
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
        let reply = self.call(Self::command("GetCurrentVariant"))?;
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

    /// Runs one of KiCad's exports on the document with its unsaved changes. `job` is a command such as
    /// `board.jobs.RunBoardJobExportGerbers` or `schematic.jobs.RunSchematicJobExportPdf` with its
    /// options; `output` is the file or folder.
    ///
    /// # Errors
    /// When KiCad reports an error, or as [`Client::call`].
    pub fn export(&self, job: Message, output: &Path) -> Result<JobReport, ApiError> {
        if !job.has_field("job_settings") {
            return Err(ApiError::Invalid(format!("{} is no export", job.name())));
        }
        let output = std::path::absolute(output).map_err(|e| ApiError::Invalid(e.to_string()))?;
        let job = job.with("job_settings.document", self.spec.clone()).with(
            "job_settings.output_path",
            output.to_string_lossy().into_owned(),
        );
        let reply = self.client.call_within(&job, LONG)?;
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
        let end = std::time::Instant::now() + LONG;
        let reply = self.call_long(start)?;
        let token = reply.message("token").cloned();
        let token = token.ok_or_else(|| ApiError::Invalid("KiCad started no task".into()))?;
        let ask = Message::new("common.tasks.GetTaskStatus").with("token", token.clone());
        let mut pause = Duration::from_millis(20);
        loop {
            let reply = self.client.call_within(&ask, LONG)?;
            let state = reply.enumeration("state");
            match state.as_str() {
                "TS_COMPLETED" => return Ok(token),
                "TS_RUNNING" if std::time::Instant::now() < end => {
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
            let item = item.ok_or_else(|| ApiError::Invalid(format!("there is no item {id}")))?;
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
        let reply = self.call(command)?;
        Ok(reply.texts("text").into_iter().map(str::to_owned).collect())
    }

    /// A short description for logs and agents.
    pub fn summary(&self) -> serde_json::Value {
        json!({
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
