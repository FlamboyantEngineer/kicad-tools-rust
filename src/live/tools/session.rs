//! A toolbox for a program that runs longer than the KiCad windows it works with.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value as Json;

use super::super::ApiError;
use super::Toolbox;

/// A [`Toolbox`] that is kept between calls and finds every KiCad that is opened and closed meanwhile, for a
/// server or a plugin. Clones share it, and one call at a time runs.
///
/// ```no_run
/// use kicad_tools::live::tools::Session;
/// use serde_json::json;
///
/// let kicad = Session::default();
/// kicad.call("get_session", &json!({}))?;
/// // The user closes the board and opens another one.
/// kicad.call("list_nets", &json!({}))?;
/// # Ok::<(), kicad_tools::live::ApiError>(())
/// ```
#[derive(Debug, Clone)]
pub struct Session(Arc<Mutex<Toolbox>>);

impl Default for Session {
    /// Looks for every running KiCad at the first call.
    fn default() -> Self {
        Toolbox::new(Vec::new()).into()
    }
}

impl From<Toolbox> for Session {
    fn from(kicad: Toolbox) -> Self {
        Self(Arc::new(Mutex::new(kicad)))
    }
}

impl Session {
    /// Runs a tool as [`Toolbox::call`] does. `get_session` also lists what was opened since the last call.
    ///
    /// # Errors
    /// As [`Toolbox::call`], and when no KiCad runs.
    pub fn call(&self, name: &str, arguments: &Json) -> Result<Json, ApiError> {
        let ask = |kicad: &Toolbox| kicad.call(name, arguments);
        if name == "get_session" {
            self.with_all(ask)
        } else {
            self.with(ask)
        }
    }

    /// Runs `ask` with the kept toolbox. When what it needs is not open there ([`ApiError::is_not_open`]), it looks
    /// for every KiCad that was opened since and runs `ask` once more, but only when `ask` had KiCad change
    /// nothing before that.
    ///
    /// # Errors
    /// The one of `ask`, or when no KiCad runs.
    pub fn with<T>(&self, ask: impl Fn(&Toolbox) -> Result<T, ApiError>) -> Result<T, ApiError> {
        self.on(&crate::ipc::sockets, false, ask)
    }

    /// [`Session::with`] that first takes in every KiCad that was opened since the last call.
    ///
    /// # Errors
    /// As [`Session::with`].
    pub fn with_all<T>(
        &self,
        ask: impl Fn(&Toolbox) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        self.on(&crate::ipc::sockets, true, ask)
    }

    fn on<T>(
        &self,
        sockets: &dyn Fn() -> Vec<PathBuf>,
        all: bool,
        ask: impl Fn(&Toolbox) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut kicad = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !all && !kicad.clients.is_empty() {
            let changes = |kicad: &Toolbox| -> u64 {
                let clients = kicad.clients.iter();
                clients.map(super::super::Client::changes).sum()
            };
            let before = changes(&kicad);
            match ask(&kicad) {
                Err(e) if e.is_not_open() && changes(&kicad) == before => {}
                result => return result,
            }
        }
        kicad.refresh_from(&sockets())?;
        ask(&kicad)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::{Cell, RefCell};

    use serde_json::json;

    use super::super::super::Client;
    use super::super::super::fake::{Answer, kicad, ok, version};
    use super::super::super::proto::Message;
    use super::*;

    /// A KiCad with one empty document of this type.
    fn with(kind: &'static str) -> impl Fn(&Message) -> Answer + Send + Sync {
        move |c| {
            let reply = |name: &str| Message::new(name);
            Answer::Reply(
                "AS_OK",
                match c.kind() {
                    "GetVersion" => return version(11),
                    "GetOpenDocuments" => {
                        let document = Message::new("common.types.DocumentSpecifier")
                            .with("type", kind)
                            .with("project.name", "a")
                            .with("project.path", "/work/");
                        let open = c.enumeration("type") == kind;
                        reply("common.commands.GetOpenDocumentsResponse")
                            .with_all("documents", open.then_some(document))
                    }
                    "GetItems" => {
                        reply("common.commands.GetItemsResponse").with("status", "IRS_OK")
                    }
                    "GetSheetHierarchy" | "GetSchematicHierarchy" => {
                        reply("schematic.types.SchematicHierarchyResponse")
                    }
                    _ => return ok(),
                },
            )
        }
    }

    /// KT-TOOLS-1.10
    #[test]
    fn a_kicad_opened_later_is_found_and_what_was_seen_stays() {
        let (board, _seen, board_file) = kicad(with("DOCTYPE_PCB"));
        let sockets = RefCell::new(vec![board_file.0.clone()]);
        let look = || sockets.borrow().clone();
        let session = Session::from(Toolbox::new(vec![board.unwrap()]));
        let call = |name: &str, args| session.on(&look, false, |k| k.call(name, &args));

        let first = call("get_design_changes", json!({"document": "pcb"})).unwrap();
        let since = json!({"document": "pcb", "since": first["revision"]});
        let schematic = |k: &Toolbox| k.schematic().map(|s| s.project_name().to_owned());
        assert!(
            session
                .on(&look, false, schematic)
                .unwrap_err()
                .is_not_open()
        );

        let (later, _seen, later_file) = kicad(with("DOCTYPE_SCHEMATIC"));
        drop(later);
        sockets.borrow_mut().push(later_file.0.clone());
        assert_eq!(session.on(&look, false, schematic).unwrap(), "a");
        // The board's KiCad was not connected to anew: what it had is still there to compare with.
        call("get_design_changes", since).unwrap();
        let count = |k: &Toolbox| Ok(k.clients().len());
        assert_eq!(session.on(&look, false, count).unwrap(), 2);
    }

    /// KT-TOOLS-1.10
    #[test]
    fn a_call_is_repeated_only_when_nothing_was_changed() {
        let (board, _seen, file) = kicad(with("DOCTYPE_PCB"));
        let look = || vec![file.0.clone()];
        let session = Session::from(Toolbox::new(vec![board.unwrap()]));
        for (command, runs) in [("GetVersion", 2), ("RefreshEditor", 1)] {
            let ran = Cell::new(0);
            let done = session.on(&look, false, |k| {
                ran.set(ran.get() + 1);
                let client: &Client = &k.clients()[0];
                client.call(&Message::new(&format!("common.commands.{command}")))?;
                Err::<(), _>(ApiError::NotRunning("closed".into()))
            });
            assert!(done.is_err());
            assert_eq!(ran.get(), runs, "{command}");
        }
    }

    #[test]
    fn a_session_connects_at_the_first_call() {
        let (_client, _seen, file) = kicad(with("DOCTYPE_PCB"));
        let session = Session::default();
        let name = |k: &Toolbox| k.board().map(|b| b.project_name().to_owned());
        let none = session.on(&Vec::new, false, name).unwrap_err();
        assert!(none.is_not_open());
        let found = session.on(&|| vec![file.0.clone()], false, name);
        assert_eq!(found.unwrap(), "a");
    }
}
