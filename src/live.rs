//! The board and schematic open in a running KiCad: reading them with their unsaved changes,
//! editing them with KiCad's own undo, and running KiCad's exports and checks.
//!
//! [`Client`] sends any command of KiCad's API. [`Board`], [`Schematic`] and [`Project`] name the
//! commands of one open document; items are [`proto::Message`]s. [`Server`] starts a KiCad without
//! a window for a file that is not open, and [`open_in_editor`] an editor with one.
//!
//! Only KiCad 11 and later are supported. A command a KiCad lacks fails with
//! [`ApiError::is_unsupported`].
//!
//! ```no_run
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
//! # Ok::<(), kicad_tools::live::ApiError>(())
//! ```

mod board;
mod burst;
mod checks;
mod client;
mod document;
mod editor;
pub mod geometry;
mod libraries;
mod project;
pub mod proto;
mod schematic;
mod server;
pub mod tools;
pub mod windows;

pub use board::{Board, ImportOptions, ImportReport};
pub use burst::BurstBoard;
pub use checks::{Check, Diagnostic, Severity};
pub use client::{ApiError, Client, DocumentKind, Options, Version};
pub use document::{Document, JobReport, id, item_id, nm, to_mm, vector};
pub use editor::{
    Editor, OpenError, OpenOptions, Opened, find as find_in_editors, open as open_in_editor,
};
pub use libraries::{LibraryScope, LibraryType};
pub use project::Project;
pub use schematic::{Net, Schematic, Sheet};
pub use server::{Server, ServerOptions, find_cli};
