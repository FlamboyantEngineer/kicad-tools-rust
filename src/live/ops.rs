//! What is built on single commands of KiCad's API, for a program that works on the open board or
//! schematic: each function takes the document with its options, and returns what it found or changed.
//!
//! Places and lengths are nanometres with Y down, as in [`Message`](super::proto::Message)s, and angles are
//! degrees. A list of names takes a `*` and a `?` as in a file name; a name that is there exactly is no
//! pattern, such as the `R?` of a part without a number. An operation that changes something works
//! everything out before it sends the first command, and makes one undo step as its [`Step`] says.
//!
//! ```no_run
//! use kicad_tools::live::{Client, nm, ops};
//!
//! let board = Client::connect()?.board()?;
//! for net in ops::connectivity(&board, &["USB_*"])? {
//!     println!("{} is in {} parts", net.net, net.parts.len());
//! }
//! # Ok::<(), kicad_tools::live::ApiError>(())
//! ```

pub(super) mod connect;
mod connectivity;
pub(super) mod electrical;
pub(super) mod fillet;
pub(super) mod items;
pub(super) mod layout;
mod move_sheet;
pub(super) mod names;
mod place;
mod repeat;
mod reuse;
pub(super) mod sheets;
pub(super) mod step;
pub(super) mod symbols;
mod texts;

pub use connect::{
    Connected, Connections, LabelKind, NetMark, NetStyle, PinName, PinNet, WireEnd, connect_pins,
};
pub use connectivity::{OpenNet, connectivity};
pub use electrical::{ElectricalReport, change_electrical};
pub use fillet::{
    Corner, FilletOptions, FilletReport, NotRounded, SkippedCorner, fillet, sharp_corners,
};
pub use layout::{LayoutOptions, LayoutProblem, LayoutProblemKind, layout_problems};
pub use move_sheet::{ChangedNet, MovedToSheet, move_to_sheet};
pub use place::{NewSymbol, PlaceReport, PlacedSymbol, place_symbols};
pub use repeat::{RepeatOptions, RepeatReport, RepeatedChannel, repeat_layout};
pub use reuse::{ReuseOptions, ReusedSheet, reuse_sheet};
pub use sheets::{CopiedSheet, CopyOptions, NewSheet, copy_sheet};
pub use step::Step;
pub use symbols::{Direction, Mirror, Pin};
pub use texts::{TextsReport, change_texts, sheet_texts};

use super::{ApiError, files};

pub(super) fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::Invalid(why.into())
}
