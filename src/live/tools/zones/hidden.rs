//! What KiCad's API leaves out of a zone. 11.0.0-rc1 does not send it, and an update sets it back to what a new
//! zone has: the lock, how the corners of hatch openings are smoothed, and the link of a placement area to
//! others. The board as a text has all three.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use super::super::super::proto::Message;
use super::super::super::{ApiError, Board, item_id};
use super::super::invalid;
use crate::sexpr::parse;

/// What the API leaves out of one zone.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Hidden {
    pub(super) locked: bool,
    /// The effort, from 1, and the amount of the smoothing.
    smoothing: Option<(f64, f64)>,
    linked: bool,
}

pub(super) type AllHidden = BTreeMap<String, Hidden>;

/// Reads it for every zone that is not in a footprint, by identifier.
///
/// # Errors
/// When KiCad does not give the board as a text.
pub(super) fn read(board: &Board) -> Result<AllHidden, ApiError> {
    let text = board.to_text()?;
    let root = parse(&text).map_err(|e| invalid(format!("the board as KiCad gives it: {e}")))?;
    let zones = root.children("zone").filter_map(|zone| {
        let fill = zone.child("fill");
        let of_fill = |name: &str| fill.and_then(|f| f.number(name));
        let effort = of_fill("hatch_smoothing_level").filter(|level| *level > 0.0);
        let amount = of_fill("hatch_smoothing_value").unwrap_or_default();
        let hidden = Hidden {
            locked: zone.flag("locked"),
            smoothing: effort.map(|effort| (effort, amount)),
            linked: zone
                .child("placement")
                .is_some_and(|p| p.child("link").is_some()),
        };
        Some((zone.value("uuid")?.to_lowercase(), hidden))
    });
    Ok(zones.collect())
}

/// What is known of one zone. A KiCad that does send the lock is believed.
pub(super) fn of(all: &AllHidden, zone: &Message) -> Hidden {
    let mut hidden = all
        .get(&item_id(zone).to_lowercase())
        .copied()
        .unwrap_or_default();
    hidden.locked |= zone.enumeration("locked") == "LS_LOCKED";
    hidden
}

impl Hidden {
    /// The smoothing for [`describe`](super::describe).
    pub(super) fn smoothing(&self) -> Option<Json> {
        let (effort, amount) = self.smoothing?;
        Some(json!({ "effort": effort, "amount": amount }))
    }

    /// What a change through the API takes from the zone, besides its lock.
    pub(super) fn lost(&self) -> Vec<&'static str> {
        let mut lost = Vec::new();
        if self.smoothing.is_some() {
            lost.push("the smoothing of its hatch openings");
        }
        if self.linked {
            lost.push("its link to other placement areas");
        }
        lost
    }
}
