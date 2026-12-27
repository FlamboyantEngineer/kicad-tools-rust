//! The board and schematic open in a running KiCad: reading them with their unsaved changes,
//! editing them with KiCad's own undo, and running KiCad's exports and checks.
//!
//! [`Client`] sends any command of KiCad's API. [`Board`], [`Schematic`] and [`Project`] name the
//! commands of one open document; items are [`proto::Message`]s. [`Server`] starts a KiCad without
//! a window for a file that is not open, and [`open_in_editor`] an editor with one.
//!
//! The feature `ipc` alone has the connection, the messages and the commands for libraries; the documents need `live`,
//! and [`tools`], which offers all this to agents as JSON tools, needs `live-tools`.
//!
//! KiCad 11 and later are supported; [`Options::oldest`] says what older ones have. A command a KiCad lacks fails with
//! [`ApiError::is_unsupported`].
//!
//! ```no_run
//! # #[cfg(feature = "live")]
//! # fn main() -> Result<(), kicad_tools::live::ApiError> {
//! use kicad_tools::live::Client;
//!
//! let kicad = Client::connect()?;
//! let board = kicad.board()?;
//! let mut tracks = board.items(&["KOT_PCB_TRACE"])?;
//! for track in &mut tracks {
//!     track.set("width.value_nm", 250_000);
//! }
//! // One undo step. Nothing changes when KiCad refuses a track.
//! board.commit("Widen the tracks", |board| board.update(&tracks))?;
//! // The same board as this library's readers give it.
//! let design = board.design()?;
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "live"))]
//! # fn main() {}
//! ```

#[cfg(feature = "live")]
mod board;
#[cfg(feature = "live")]
mod burst;
#[cfg(feature = "live")]
mod checks;
mod client;
#[cfg(feature = "live")]
mod document;
#[cfg(feature = "live")]
mod editor;
#[cfg(feature = "live")]
pub mod export;
#[cfg(all(test, unix))]
#[cfg_attr(
    not(feature = "live-tools"),
    allow(dead_code, reason = "each feature tests with its own part")
)]
pub(crate) mod fake;
#[cfg(feature = "live")]
mod files;
#[cfg(feature = "live")]
pub mod geometry;
mod libraries;
#[cfg(feature = "live")]
pub mod ops;
#[cfg(feature = "live")]
mod project;
pub mod proto;
#[cfg(feature = "live")]
mod schematic;
#[cfg(feature = "live")]
mod server;
#[cfg(feature = "live-tools")]
pub mod tools;
#[cfg(feature = "live")]
mod tuning;
#[cfg(feature = "live")]
pub mod windows;

pub use client::{ApiError, Client, DocumentKind, Options, Version};
pub use libraries::{LibraryScope, LibraryType};
#[cfg(feature = "live")]
pub use {
    board::{Board, ImportOptions, ImportReport},
    burst::BurstBoard,
    checks::{Check, Finding},
    document::{Document, JobReport, id, item_id, nm, to_mm, vector},
    editor::{
        Editor, OpenError, OpenOptions, Opened, find as find_in_editors, open as open_in_editor,
    },
    project::Project,
    schematic::{Net, Schematic, Sheet},
    server::{Server, ServerOptions, find_cli},
    tuning::Tuned,
};
