//! The symbol and footprint libraries of a running KiCad.

use std::time::Duration;

#[cfg(feature = "live")]
use super::Document;
use super::client::{deadline, is_over};
use super::proto::Message;
use super::{ApiError, Client};

/// A type of library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryType {
    /// Symbols.
    Symbol,
    /// Footprints.
    Footprint,
    /// Design blocks.
    DesignBlock,
}

impl LibraryType {
    fn name(self) -> &'static str {
        match self {
            Self::Symbol => "LT_SYMBOL",
            Self::Footprint => "LT_FOOTPRINT",
            Self::DesignBlock => "LT_DESIGN_BLOCK",
        }
    }
}

/// Which of KiCad's library tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryScope {
    /// The user's.
    Global,
    /// The project's.
    Project,
    /// Both.
    Both,
}

impl LibraryScope {
    fn name(self) -> &'static str {
        match self {
            Self::Global => "LTS_GLOBAL",
            Self::Project => "LTS_PROJECT",
            Self::Both => "LTS_BOTH",
        }
    }
}

fn command(name: &str) -> Message {
    Message::new(&format!("common.commands.{name}"))
}

/// What [`done`] reads.
const DONE: &[&str] = &["code", "error_message"];

/// Fails when a library command was not carried out.
fn done(reply: &Message) -> Result<(), ApiError> {
    let status = reply.enumeration("code");
    if status == "LCS_OK" {
        return Ok(());
    }
    Err(ApiError::Refused {
        status,
        message: reply.text("error_message").into(),
    })
}

/// What [`names`] reads.
const NAMES: &[&str] = &["items.library_nickname", "items.entry_name"];

fn names(reply: &Message) -> Vec<(String, String)> {
    reply
        .messages("items")
        .map(|i| {
            let library = i.text("library_nickname").to_owned();
            (library, i.text("entry_name").to_owned())
        })
        .collect()
}

/// Libraries. They need the editor that uses them open, or a KiCad without a window.
impl Client {
    /// The libraries in the tables with their state, each a `common.types.LibraryStatusEntry`.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn libraries(
        &self,
        kinds: &[LibraryType],
        scope: LibraryScope,
    ) -> Result<Vec<Message>, ApiError> {
        let command = command("GetLibraryStatuses")
            .with_all("types", kinds.iter().map(|k| k.name()))
            .with("scope", scope.name());
        Ok(self
            .call_for(&command, &["libraries.status"])?
            .messages("libraries")
            .cloned()
            .collect())
    }

    /// The rows of a library table, each a `common.types.LibraryTableEntry`; `expanded` replaces the
    /// variables in their locations.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn library_table(
        &self,
        kind: LibraryType,
        scope: LibraryScope,
        expanded: bool,
    ) -> Result<Vec<Message>, ApiError> {
        let command = command("GetLibraryTable")
            .with("type", kind.name())
            .with("scope", scope.name())
            .with("substituted", expanded);
        let reply = self.call_for(&command, &["rows"])?;
        Ok(reply.messages("rows").cloned().collect())
    }

    /// Loads every library and waits for it. Only a KiCad without a window needs it; the editors do it themselves.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn load_libraries(&self, kinds: &[LibraryType]) -> Result<(), ApiError> {
        let command = command("LoadAllLibraries").with_all("type", kinds.iter().map(|k| k.name()));
        done(&self.call_long_for(&command, DONE)?)?;
        self.wait_for_libraries(kinds, self.options().long_timeout)
            .map(drop)
    }

    /// Loads libraries again from disk: those named, or all of the table.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn reload_libraries(
        &self,
        kind: LibraryType,
        scope: LibraryScope,
        names: &[&str],
    ) -> Result<(), ApiError> {
        let command = command("ReloadLibrary")
            .with("type", kind.name())
            .with("scope", scope.name())
            .with_all("nickname", names.to_vec());
        done(&self.call_long_for(&command, DONE)?)
    }

    /// Waits until no library is loading, and returns them.
    ///
    /// # Errors
    /// After `limit`, or as [`Client::call`].
    pub fn wait_for_libraries(
        &self,
        kinds: &[LibraryType],
        limit: Duration,
    ) -> Result<Vec<Message>, ApiError> {
        let end = deadline(limit);
        loop {
            let libraries = self.libraries(kinds, LibraryScope::Both)?;
            let loading = |l: &Message| l.enumeration("status") == "LLS_LOADING";
            if !libraries.iter().any(loading) {
                return Ok(libraries);
            }
            if is_over(end) {
                return Err(ApiError::NoAnswer("libraries are still loading".into()));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// What libraries hold, as library and item name. No name means every loaded library.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn library_items(
        &self,
        kind: LibraryType,
        libraries: &[&str],
    ) -> Result<Vec<(String, String)>, ApiError> {
        let command = command("GetLibraryItems")
            .with("type", kind.name())
            .with_all("nickname", libraries.to_vec());
        Ok(names(&self.call_for(&command, NAMES)?))
    }

    /// Finds items as KiCad's chooser does, best first.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn search_libraries(
        &self,
        kind: LibraryType,
        query: &str,
    ) -> Result<Vec<(String, String)>, ApiError> {
        let command = command("SearchLibraries")
            .with("type", kind.name())
            .with("query", query);
        Ok(names(&self.call_for(&command, NAMES)?))
    }

    /// Opens a footprint in the footprint editor, which has to be open.
    ///
    /// # Errors
    /// As [`Client::call`].
    pub fn open_library_footprint(&self, library: &str, name: &str) -> Result<(), ApiError> {
        let command = command("OpenLibraryItem")
            .with("type", "DOCTYPE_FOOTPRINT")
            .with("identifier.library_nickname", library)
            .with("identifier.entry_name", name);
        self.call(&command).map(drop)
    }
}

#[cfg(feature = "live")]
impl Client {
    /// Definitions from libraries, as `schematic.types.SchematicSymbol` or `board.types.Footprint`.
    /// `document` lets the libraries of its project be used.
    ///
    /// # Errors
    /// When an item is not there, or as [`Client::call`].
    pub fn library_definitions(
        &self,
        kind: LibraryType,
        items: &[(&str, &str)],
        document: Option<&Document>,
    ) -> Result<Vec<Message>, ApiError> {
        let mut command = command("GetItemsFromLibrary")
            .with("type", kind.name())
            .with_all(
                "item_ids",
                items.iter().map(|(library, name)| {
                    Message::new("common.types.LibraryIdentifier")
                        .with("library_nickname", *library)
                        .with("entry_name", *name)
                }),
            );
        if let Some(document) = document {
            command.set("document", document.spec().clone());
        }
        let found = Document::found(&self.call_for(&command, super::document::FOUND)?)?;
        if found.len() == items.len() {
            return Ok(found);
        }
        let has = |(library, name): &&(&str, &str)| {
            let is_it = |f: &Message| {
                f.text("id.library_nickname") == *library && f.text("id.entry_name") == *name
            };
            found.iter().any(is_it)
        };
        let missing = items.iter().filter(|item| !has(item));
        let missing: Vec<_> = missing.map(|(l, n)| format!("{l}:{n}")).collect();
        if missing.is_empty() {
            return Err(ApiError::UnexpectedAnswer(format!(
                "the libraries have {} of the {} items",
                found.len(),
                items.len()
            )));
        }
        Err(ApiError::not_found("library item", missing.join(", ")))
    }
}
