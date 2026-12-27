//! What sets a new via apart from a plain one: its solder mask, what closes its hole, and its lands.

use std::fmt::Write as _;

use ecad_edit::{Change, ItemId, Snapshot, ViaFinish};
use ecad_model::Diagnostic;
use ecad_model::board::{Via, ViaMask};
use ecad_model::geometry::Coord;
use ecad_model::layer::{Layer, LayerSpan};

use crate::pcb::{VIA_PROTECTION_VERSION, ViaDefaults};
use crate::write::mm;

/// Diagnostic code for vias that are not finished as planned.
const NOT_WRITTEN: &str = "kicad.edit.via-finish-not-written";
/// Diagnostic code for plain vias that the board setup finishes in its own way.
const AS_BOARD: &str = "kicad.edit.via-as-board-setup";

/// The first file version in which a via has a mask and lands of its own: KiCad 9.
const OWN_FINISH: u64 = 20_241_229;
/// The first file version that writes a choice as `(name yes)`.
const YES: u64 = 20_231_212;

/// A new via with its finish.
#[derive(Clone, Copy)]
pub(crate) struct NewVia<'a> {
    pub(crate) diameter: Coord,
    pub(crate) drill: Coord,
    /// From the top down.
    pub(crate) span: LayerSpan,
    /// `None` for one that follows the board setup. A plain via that has to be plain is `Some`.
    pub(crate) finish: Option<&'a ViaFinish>,
}

/// The lands of a via that are not all alike.
#[derive(Default)]
pub(crate) struct Lands {
    /// For lands that are gone where nothing connects: whether those of the end layers stay.
    pub(crate) unused_go: Option<bool>,
    /// The land of each copper layer below the first. Empty when all are as on that one.
    pub(crate) sizes: Vec<(Layer, Coord)>,
}

impl NewVia<'_> {
    /// Whether the mask covers the via on each side that it reaches. `None` for a side that is up to the board.
    pub(crate) fn tented(&self) -> [Option<bool>; 2] {
        let ends = [self.span.from, self.span.to];
        let of = |layer: Layer, side: usize| {
            let mask = self.finish.filter(|_| ends.contains(&layer))?.mask[side];
            Some(mask == ViaMask::Covered)
        };
        [of(Layer::TOP_COPPER, 0), of(Layer::BOTTOM_COPPER, 1)]
    }

    pub(crate) fn lands(&self, copper: impl IntoIterator<Item = Layer>) -> Lands {
        let own = self.finish.map_or(&[][..], |f| &f.layer_diameters);
        // A land that is no larger than the hole is one that was taken away.
        let gone = |layer: Layer| own.iter().any(|(l, d)| *l == layer && *d <= self.drill);
        let mut out = Lands {
            unused_go: own
                .iter()
                .any(|(layer, _)| gone(*layer))
                .then(|| !gone(self.span.from) && !gone(self.span.to)),
            sizes: Vec::new(),
        };
        if own.iter().any(|(_, d)| *d > self.drill) {
            let land = |layer: Layer| {
                let own = own.iter().find(|(l, _)| *l == layer && !gone(layer));
                (layer, own.map_or(self.diameter, |(_, d)| *d))
            };
            let below = copper.into_iter().filter(|l| *l != Layer::TOP_COPPER);
            out.sizes = below.map(land).collect();
            // From the top down, whatever the order of the layer table.
            out.sizes.sort_by_key(|(layer, _)| *layer);
        }
        out
    }

    /// The members of a `(via …)` for all this, in the form of a file of `version` whose board setup is `setup`. What
    /// that version has no form for is left out: [`differences`] finds it.
    pub(super) fn members(
        &self,
        version: u64,
        setup: ViaDefaults,
        layers: &[(Layer, String)],
    ) -> String {
        let mut out = String::new();
        let Some(finish) = self.finish else {
            return out;
        };
        let word = |yes: bool| if yes { "yes" } else { "no" };
        let sides = |name: &str, [front, back]: [bool; 2]| {
            format!(" ({name} (front {}) (back {}))", word(front), word(back))
        };
        let [front, back] = self.tented();
        let tented = [
            front.unwrap_or(setup.tented[0]),
            back.unwrap_or(setup.tented[1]),
        ];
        if tented != setup.tented && version >= VIA_PROTECTION_VERSION {
            out.push_str(&sides("tenting", tented));
        } else if tented != setup.tented && version >= OWN_FINISH {
            let names = ["front", "back"].into_iter().zip(tented);
            let names: Vec<_> = names.filter(|(_, on)| *on).map(|(name, _)| name).collect();
            let names = if names.is_empty() {
                vec!["none"]
            } else {
                names
            };
            let _ = write!(out, " (tenting {})", names.join(" "));
        }
        if version >= VIA_PROTECTION_VERSION {
            let (own, board) = (finish.protection, setup.protection);
            if own.capped != board.capped {
                let _ = write!(out, " (capping {})", word(own.capped));
            }
            if own.covered != board.covered {
                out.push_str(&sides("covering", own.covered));
            }
            if own.plugged != board.plugged {
                out.push_str(&sides("plugging", own.plugged));
            }
            if own.filled != board.filled {
                let _ = write!(out, " (filling {})", word(own.filled));
            }
        }
        let lands = self.lands(layers.iter().map(|(layer, _)| *layer));
        if let Some(ends_stay) = lands.unused_go {
            let yes = if version >= YES { " yes" } else { "" };
            let _ = write!(out, " (remove_unused_layers{yes})");
            if ends_stay {
                let _ = write!(out, " (keep_end_layers{yes})");
            }
        }
        if !lands.sizes.is_empty() && version >= OWN_FINISH {
            out.push_str(" (padstack (mode custom)");
            for (layer, size) in lands.sizes {
                if let Some((_, name)) = layers.iter().find(|(l, _)| *l == layer) {
                    let name = crate::write::quote(name);
                    let _ = write!(out, " (layer {name} (size {}))", mm(size));
                }
            }
            out.push(')');
        }
        out
    }
}

/// What to know of the new vias in `written`, whose new copper has the ids `added` in the order of `changes`: those
/// that are not finished as planned.
pub(super) fn differences(
    changes: &[Change],
    written: &Snapshot,
    added: &[ItemId],
) -> Vec<Diagnostic> {
    let new = |c: &&Change| matches!(c, Change::AddTrack { .. } | Change::AddVia { .. });
    let vias = std::iter::zip(&written.ids.vias, &written.board.vias);
    let vias: std::collections::HashMap<&str, &Via> = vias
        .filter_map(|(id, via)| Some((id.as_deref()?, via)))
        .collect();
    let (mut lost, mut as_board) = (Vec::new(), Vec::new());
    for (change, id) in changes.iter().filter(new).zip(added) {
        let Change::AddVia { finish, .. } = change else {
            continue;
        };
        let Some(via) = vias.get(id.as_str()) else {
            continue;
        };
        let plan = finish.clone().unwrap_or_default();
        let mut planned = (*via).clone();
        planned.layer_diameters = plan.layer_diameters;
        let mut copper = written.board.copper_layers().into_iter();
        let same = via.mask == plan.mask
            && via.protection == plan.protection
            && copper.all(|layer| via.diameter_on(layer) == planned.diameter_on(layer));
        if !same {
            let list = if finish.is_some() {
                &mut lost
            } else {
                &mut as_board
            };
            list.push(via.position);
        }
    }
    let told = [
        (
            lost,
            Diagnostic::warning(
                NOT_WRITTEN,
                "New vias have another solder mask, filling or size of lands than planned: the version of the file or \
                 the mask expansion of the board does not allow it.",
            ),
        ),
        (
            as_board,
            Diagnostic::info(
                AS_BOARD,
                "New vias follow the board setup, which opens the solder mask over vias or closes their holes.",
            ),
        ),
    ];
    let told = told.into_iter().filter_map(|(at, diagnostic)| {
        let count = u32::try_from(at.len()).unwrap_or(u32::MAX);
        Some(diagnostic.at(*at.first()?).times(count))
    });
    told.collect()
}
