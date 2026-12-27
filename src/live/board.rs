//! The commands of an open board.

use std::ops::Deref;
use std::path::Path;

use ecad_model::Design;

use super::document::{FOUND, checked_angle, checked_nm, checked_vector, full, same_id};
use super::proto::Message;
use super::{ApiError, Document, id, item_id};

/// An open board. Its items, undo steps, selection and exports are those of [`Document`].
#[derive(Debug, Clone)]
pub struct Board(Document);

impl Deref for Board {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.0
    }
}

/// How [`Board::import_netlist`] and [`Board::update_from_schematic`] change the board.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, as in the dialog of KiCad"
)]
pub struct ImportOptions {
    /// Report what would change and change nothing.
    pub dry_run: bool,
    /// Match footprints by reference instead of by their link to the symbol.
    pub by_reference: bool,
    /// Delete footprints the schematic does not have.
    pub delete_extra: bool,
    /// Replace footprints whose symbol names another one.
    pub update_footprints: bool,
    /// Make the schematic's groups on the board.
    pub transfer_groups: bool,
    /// Change locked footprints too.
    pub override_locks: bool,
}

/// What KiCad reports about an import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Problems that kept parts from being imported.
    pub errors: u32,
    /// Lesser problems.
    pub warnings: u32,
    /// Footprints added.
    pub new_footprints: u32,
    /// KiCad's text, one line per change.
    pub text: String,
}

impl ImportReport {
    /// What [`ImportReport::read`] reads.
    const FIELDS: &[&str] = &[
        "error_count",
        "warning_count",
        "new_footprint_count",
        "report",
    ];

    fn read(reply: &Message) -> Self {
        let count = |name: &str| u32::try_from(reply.int(name)).unwrap_or_default();
        Self {
            errors: count("error_count"),
            warnings: count("warning_count"),
            new_footprints: count("new_footprint_count"),
            text: reply.text("report").into(),
        }
    }
}

impl Board {
    /// Treats a document as a board.
    pub fn new(document: Document) -> Self {
        Self(document)
    }

    fn command(name: &str) -> Message {
        Message::new(&format!("board.commands.{name}"))
    }

    fn part(&self, command: &str, field: &str) -> Result<Message, ApiError> {
        let reply = self.call_for(Self::command(command), &[field])?;
        let part = reply.message(field).cloned();
        part.ok_or_else(|| {
            ApiError::UnexpectedAnswer(format!("KiCad's answer to {command} is empty"))
        })
    }

    /// The board with its unsaved changes as this library reads it from a file.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn design(&self) -> Result<Design, ApiError> {
        let name = self.path().unwrap_or_default();
        let name = name.file_name().unwrap_or_default().to_string_lossy();
        crate::read_board(&name, &self.to_text()?)
            .map_err(|e| ApiError::UnexpectedAnswer(e.to_string()))
    }

    // ---- Nets ----

    /// The nets, as `board.types.Net`, of the given net classes if any are named.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn nets(&self, classes: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetNets").with_all("netclass_filter", classes.to_vec());
        let reply = self.call_for(command, &["nets.name"])?;
        Ok(reply.messages("nets").cloned().collect())
    }

    /// The items on nets, of the given types if any are named.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn items_by_net(&self, nets: &[&str], types: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetItemsByNet")
            .try_with_all("types", types)?
            .with_all(
                "nets",
                nets.iter()
                    .map(|n| Message::new("board.types.Net").with("name", *n)),
            );
        Document::found(&self.call_for(command, FOUND)?)
    }

    /// The items on the nets of net classes.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn items_by_class(
        &self,
        classes: &[&str],
        types: &[&str],
    ) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetItemsByNetClass")
            .try_with_all("types", types)?
            .with_all("net_classes", classes.to_vec());
        Document::found(&self.call_for(command, FOUND)?)
    }

    /// The items whose copper touches the given ones.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn connected(&self, ids: &[&str], types: &[&str]) -> Result<Vec<Message>, ApiError> {
        let command = Self::command("GetConnectedItems")
            .with_all("items", ids.iter().map(|i| id(i)))
            .try_with_all("types", types)?;
        Document::found(&self.call_for(command, FOUND)?)
    }

    /// The net class in force for each net: the net's name with a `common.project.NetClass`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn classes_of(&self, nets: &[Message]) -> Result<Vec<(String, Message)>, ApiError> {
        let command = Self::command("GetNetClassForNets").try_with_all("net", nets.to_vec())?;
        let fields = ["classes.key", "classes.value.name"];
        let reply = self.client().call_for(&command, &fields)?;
        Ok(reply
            .messages("classes")
            .filter_map(|e| Some((e.text("key").to_owned(), e.message("value")?.clone())))
            .collect())
    }

    // ---- Zones and pads ----

    /// Fills zones again: those given, or all.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn refill_zones(&self, zones: &[&str]) -> Result<(), ApiError> {
        let start = Message::new("board.tasks.StartRefillZonesTask");
        let start = start.with_all("zones", zones.iter().map(|z| id(z)));
        self.task(start).map(drop)
    }

    /// The outline of pads on a layer such as `BL_F_Cu`, as `common.types.PolygonWithHoles` by
    /// identifier.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn pad_outlines(
        &self,
        pads: &[&str],
        layer: &str,
    ) -> Result<Vec<(String, Message)>, ApiError> {
        let command = Self::command("GetPadShapeAsPolygon")
            .with_all("pads", pads.iter().map(|p| id(p)))
            .try_with("layer", layer)?;
        let reply = self.call_for(command, &["pads.value", "polygons"])?;
        Ok(reply
            .messages("pads")
            .zip(reply.messages("polygons"))
            .map(|(pad, outline)| (pad.text("value").to_owned(), outline.clone()))
            .collect())
    }

    /// Which of the pads and vias have copper on which of the layers.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn pads_on_layers(
        &self,
        items: &[&str],
        layers: &[&str],
    ) -> Result<Vec<(String, String, bool)>, ApiError> {
        let command = Self::command("CheckPadstackPresenceOnLayers")
            .with_all("items", items.iter().map(|p| id(p)))
            .try_with_all("layers", layers)?;
        let fields = ["entries.presence", "entries.item.value", "entries.layer"];
        let reply = self.call_for(command, &fields)?;
        Ok(reply
            .messages("entries")
            .map(|e| {
                let present = e.enumeration("presence") == "PSP_PRESENT";
                (
                    e.text("item.value").to_owned(),
                    e.enumeration("layer"),
                    present,
                )
            })
            .collect())
    }

    // ---- Setup ----

    /// The stack-up, a `board.BoardStackup`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn stackup(&self) -> Result<Message, ApiError> {
        self.part("GetBoardStackup", "stackup")
    }

    /// Changes the stack-up and returns it.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call); no KiCad tested so far has this command.
    pub fn set_stackup(&self, stackup: &Message) -> Result<Message, ApiError> {
        let command = Self::command("UpdateBoardStackup").try_with("stackup", stackup.clone())?;
        let reply = self.call_for(command, &["stackup"])?;
        Ok(reply.message("stackup").unwrap_or(stackup).clone())
    }

    /// The number of copper layers and all enabled layers.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn layers(&self) -> Result<(u32, Vec<String>), ApiError> {
        self.layer_list(Self::command("GetBoardEnabledLayers"))
    }

    fn layer_list(&self, command: Message) -> Result<(u32, Vec<String>), ApiError> {
        let reply = self.call_for(command, &["copper_layer_count", "layers"])?;
        let count = u32::try_from(reply.int("copper_layer_count")).unwrap_or_default();
        Ok((count, reply.enums("layers")))
    }

    /// Sets the number of copper layers and the other layers. What is on a layer that goes is deleted,
    /// without undo.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn set_layers(&self, copper: u32, others: &[&str]) -> Result<(u32, Vec<String>), ApiError> {
        let command = Self::command("SetBoardEnabledLayers")
            .with("copper_layer_count", i64::from(copper))
            .try_with_all("layers", others)?;
        self.layer_list(command)
    }

    /// The name the board gives a layer.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn layer_name(&self, layer: &str) -> Result<String, ApiError> {
        let command = Self::command("GetBoardLayerName").try_with("layer", layer)?;
        let reply = self.call_for(command, &["name"])?;
        Ok(reply.text("name").to_owned())
    }

    /// The layer with this name on the board.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn layer_by_name(&self, name: &str) -> Result<String, ApiError> {
        let command = Self::command("GetBoardLayerByName").with("name", name);
        let reply = self.call_for(command, &["layer"])?;
        Ok(reply.enumeration("layer"))
    }

    /// The rules of the board setup, a `board.BoardDesignRules`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn rules(&self) -> Result<Message, ApiError> {
        self.part("GetBoardDesignRules", "rules")
    }

    /// Changes the rules and returns them as KiCad stored them.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn set_rules(&self, rules: &Message) -> Result<Message, ApiError> {
        let command = Self::command("SetBoardDesignRules").try_with("rules", rules.clone())?;
        let reply = self.call_for(command, &["rules"])?;
        Ok(reply.message("rules").unwrap_or(rules).clone())
    }

    /// The custom rules, each a `board.CustomRule`.
    ///
    /// # Errors
    /// When the rule file has an error, with KiCad's text, or as [`Client::call`](super::Client::call).
    pub fn custom_rules(&self) -> Result<Vec<Message>, ApiError> {
        self.rule_list(Self::command("GetCustomDesignRules"))
    }

    /// Replaces the custom rules and returns them.
    ///
    /// # Errors
    /// As [`Board::custom_rules`].
    pub fn set_custom_rules(&self, rules: &[Message]) -> Result<Vec<Message>, ApiError> {
        let command =
            Self::command("SetCustomDesignRules").try_with_all("rules", rules.to_vec())?;
        self.rule_list(command)
    }

    fn rule_list(&self, command: Message) -> Result<Vec<Message>, ApiError> {
        let reply = self.call_for(command, &["status", "error_text", "rules"])?;
        let status = reply.enumeration("status");
        if status == "CRS_INVALID" {
            return Err(ApiError::Refused {
                status,
                message: reply.text("error_text").into(),
            });
        }
        Ok(reply.messages("rules").cloned().collect())
    }

    /// Text and line defaults by class of layer, each a `board.BoardLayerGraphicsDefaults`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn graphics_defaults(&self) -> Result<Vec<Message>, ApiError> {
        let reply = self.call_for(Self::command("GetGraphicsDefaults"), &["defaults.layers"])?;
        Ok(reply.messages("defaults.layers").cloned().collect())
    }

    /// The settings of the plot dialog, a `board.jobs.BoardPlotSettings`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn plot_settings(&self) -> Result<Message, ApiError> {
        self.part("GetBoardPlotSettings", "plot_settings")
    }

    /// Changes the settings of the plot dialog.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn set_plot_settings(&self, settings: &Message) -> Result<(), ApiError> {
        let command = Self::command("SetBoardPlotSettings");
        self.call(command.try_with("plot_settings", settings.clone())?)
            .map(drop)
    }

    /// The grid origin, or the drill and place origin, in millimetres.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn origin(&self, drill: bool) -> Result<[f64; 2], ApiError> {
        let command = Self::command("GetBoardOrigin").with("type", origin(drill));
        let reply = self.call_for(command, &["x_nm", "y_nm"])?;
        Ok([reply.int("x_nm"), reply.int("y_nm")].map(super::to_mm))
    }

    /// Moves the grid origin, or the drill and place origin.
    ///
    /// # Errors
    /// For a place that is none, or as [`Client::call`](super::Client::call).
    pub fn set_origin(&self, drill: bool, x: f64, y: f64) -> Result<(), ApiError> {
        let command = Self::command("SetBoardOrigin").with("type", origin(drill));
        self.call(command.with("origin", checked_vector([x, y])?))
            .map(drop)
    }

    /// The files stored in the board, each a `common.types.EmbeddedFile`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn embedded_files(&self) -> Result<Vec<Message>, ApiError> {
        let reply = self.call_for(Self::command("GetEmbeddedFiles"), &["files"])?;
        Ok(reply.messages("files").cloned().collect())
    }

    /// Stores files in the board: beside those there, or instead of them.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn embed(&self, files: &[Message], replace: bool) -> Result<(), ApiError> {
        let name = if replace {
            "SetEmbeddedFiles"
        } else {
            "AddEmbeddedFiles"
        };
        let list =
            Message::new("common.types.EmbeddedFiles").try_with_all("files", files.to_vec())?;
        self.call(Self::command(name).with("files", list)).map(drop)
    }

    // ---- Footprints ----

    /// Turns items over to the other side, as KiCad's Flip does, and returns them.
    ///
    /// # Errors
    /// As [`Document::create`].
    pub fn flip(&self, ids: &[&str], top_to_bottom: bool) -> Result<Vec<Message>, ApiError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let direction = if top_to_bottom {
            "BFD_TOP_BOTTOM"
        } else {
            "BFD_LEFT_RIGHT"
        };
        let command = Self::command("FlipItems")
            .with_all("items", ids.iter().map(|i| id(i)))
            .with("direction", direction);
        self.accepted(command, "flipped_items", Some(ids.len()))
    }

    /// Places a footprint of a library, at millimetres and degrees, and returns it. Needs KiCad 11 with
    /// the library loaded.
    ///
    /// # Errors
    /// For a place or an angle that is none, or as [`Client::call`](super::Client::call).
    pub fn place(
        &self,
        library: &str,
        name: &str,
        at: [f64; 2],
        angle: f64,
        back: bool,
    ) -> Result<Message, ApiError> {
        let command = Self::command("PlaceFootprintFromLibrary")
            .with("lib_id.library_nickname", library)
            .with("lib_id.entry_name", name)
            .with("position", checked_vector(at)?)
            .with("orientation.value_degrees", checked_angle(angle)?)
            .with("layer", if back { "BL_B_Cu" } else { "BL_F_Cu" });
        let reply = self.call_for(command, &["item"])?;
        let item = reply.message("item").and_then(Message::unpack);
        item.ok_or_else(|| ApiError::UnexpectedAnswer("KiCad placed no footprint".into()))
    }

    /// Changes the board to match a netlist file, as KiCad's import does.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call). Problems with single parts are in the report.
    pub fn import_netlist(
        &self,
        netlist: &Path,
        options: &ImportOptions,
    ) -> Result<ImportReport, ApiError> {
        let command = Self::command("ImportNetlist")
            .with("netlist_path", full(netlist)?)
            .with("dry_run", options.dry_run)
            .with(
                "match_mode",
                if options.by_reference {
                    "NMM_REFERENCE"
                } else {
                    "NMM_UUID"
                },
            )
            .with("delete_extra_footprints", options.delete_extra)
            .with("update_footprints", options.update_footprints)
            .with("transfer_groups", options.transfer_groups)
            .with("override_locks", options.override_locks);
        let reply = self.call_long_for(command, ImportReport::FIELDS)?;
        Ok(ImportReport::read(&reply))
    }

    /// Changes the board to match the open schematic, as Update PCB from Schematic does.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call). Problems with single parts are in the report.
    pub fn update_from_schematic(
        &self,
        schematic: &super::Schematic,
        options: &ImportOptions,
    ) -> Result<ImportReport, ApiError> {
        let command = Message::new("common.commands.UpdateBoardFromSchematic")
            .with("board", self.spec().clone())
            .with("schematic", schematic.spec().clone())
            .with(
                "settings.match_mode",
                if options.by_reference {
                    "AMM_REFERENCE"
                } else {
                    "AMM_UUID"
                },
            )
            .with("settings.dry_run", options.dry_run)
            .with("settings.delete_extra_footprints", options.delete_extra)
            .with("settings.update_footprints", options.update_footprints)
            .with("settings.transfer_groups", options.transfer_groups)
            .with("settings.override_locks", options.override_locks)
            .with("settings.update_fields", true);
        let reply = self
            .client()
            .call_long_for(&command, ImportReport::FIELDS)?;
        Ok(ImportReport::read(&reply))
    }

    // ---- View ----

    /// The layers the editor shows.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn visible_layers(&self) -> Result<Vec<String>, ApiError> {
        let reply = self.call_for(Self::command("GetVisibleLayers"), &["layers"])?;
        Ok(reply.enums("layers"))
    }

    /// Shows these layers and hides the others.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn show_layers(&self, layers: &[&str]) -> Result<(), ApiError> {
        let command = Self::command("SetVisibleLayers").try_with_all("layers", layers)?;
        self.call(command).map(drop)
    }

    /// The layer the editor draws on.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn active_layer(&self) -> Result<String, ApiError> {
        let reply = self.call_for(Self::command("GetActiveLayer"), &["layer"])?;
        Ok(reply.enumeration("layer"))
    }

    /// Changes the layer the editor draws on.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn set_active_layer(&self, layer: &str) -> Result<(), ApiError> {
        self.call(Self::command("SetActiveLayer").try_with("layer", layer)?)
            .map(drop)
    }

    /// How the editor dims, colors and mirrors, a `board.commands.BoardEditorAppearanceSettings`.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn appearance(&self) -> Result<Message, ApiError> {
        self.client()
            .call(&Self::command("GetBoardEditorAppearanceSettings"))
    }

    /// Changes how the editor dims, colors and mirrors.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn set_appearance(&self, settings: &Message) -> Result<(), ApiError> {
        let command = Self::command("SetBoardEditorAppearanceSettings");
        self.client()
            .call(&command.try_with("settings", settings.clone())?)
            .map(drop)
    }

    /// Hands items to the user's cursor to move. KiCad is busy until they are placed.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn move_by_hand(&self, ids: &[&str]) -> Result<(), ApiError> {
        let command = Self::command("InteractiveMoveItems");
        self.call(command.with_all("items", ids.iter().map(|i| id(i))))
            .map(drop)
    }

    /// Puts a marker like those of the design rule check on the board and returns its identifier.
    /// `severity` is a name such as `DRS_WARNING`.
    ///
    /// # Errors
    /// For another severity or a place that is none, or as [`Client::call`](super::Client::call).
    pub fn mark(
        &self,
        severity: &str,
        message: &str,
        at: [f64; 2],
        items: &[&str],
    ) -> Result<String, ApiError> {
        let command = Self::command("InjectDrcError")
            .try_with("severity", severity)?
            .with("message", message)
            .with("position", checked_vector(at)?)
            .with_all("items", items.iter().map(|i| id(i)));
        let reply = self.call_for(command, &["marker.value"])?;
        Ok(reply.text("marker.value").to_owned())
    }

    /// The footprints by reference. A reference used twice is there twice.
    ///
    /// # Errors
    /// As [`Client::call`](super::Client::call).
    pub fn footprints(&self) -> Result<Vec<(String, Message)>, ApiError> {
        let items = self.items(&["KOT_PCB_FOOTPRINT"])?;
        Ok(items
            .into_iter()
            .filter(is_footprint)
            .map(|f| (f.text("reference_field.text.text.text").to_owned(), f))
            .collect())
    }

    /// Moves footprints to positions in millimetres and, where given, angles in degrees. Their pads,
    /// drawings and texts go along; tracks stay. Use inside [`Document::commit`].
    ///
    /// Returns each footprint once, although `moves` may name it several times: the moves add up.
    ///
    /// # Errors
    /// When a footprint is not there or locked, a number is no place or angle, or something in a
    /// footprint cannot go along ([`geometry::try_place`](super::geometry::try_place)), all before
    /// anything is sent; or as [`Document::update`].
    pub fn move_footprints(
        &self,
        moves: &[(&str, [f64; 2], Option<f64>)],
    ) -> Result<Vec<Message>, ApiError> {
        let footprints = self.items(&["KOT_PCB_FOOTPRINT"])?;
        let mut out: Vec<Message> = Vec::new();
        for (id, at, angle) in moves {
            let wanted = same_id(id);
            let is_it = |f: &&mut Message| same_id(item_id(f)) == wanted;
            let at = [checked_nm(at[0])?, checked_nm(at[1])?];
            let place = |footprint: &mut Message| {
                super::geometry::try_place(footprint, at, *angle)
                    .map_err(|e| ApiError::Invalid(format!("footprint {id}: {e}")))
            };
            // KiCad keeps only the last version of an item, so it goes out once with all its moves.
            if let Some(footprint) = out.iter_mut().find(is_it) {
                place(footprint)?;
                continue;
            }
            let footprint = footprints
                .iter()
                .find(|f| is_footprint(f) && same_id(item_id(f)) == wanted);
            let mut footprint = footprint
                .cloned()
                .ok_or_else(|| ApiError::not_found("footprint", *id))?;
            if footprint.enumeration("locked") == "LS_LOCKED" {
                return Err(ApiError::locked("footprint", *id));
            }
            place(&mut footprint)?;
            out.push(footprint);
        }
        self.update(&out)
    }
}

fn is_footprint(item: &Message) -> bool {
    item.kind() == "FootprintInstance"
}

fn origin(drill: bool) -> &'static str {
    if drill { "BOT_DRILL" } else { "BOT_GRID" }
}
