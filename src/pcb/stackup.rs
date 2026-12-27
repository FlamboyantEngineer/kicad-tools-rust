//! The stack-up of a board file: reading it, and changing it in place.

use ecad_model::Board;
use ecad_model::layer::{Layer, Side, StackEntry, StackMaterial};
use ecad_model::stackup::{DielectricKind, DielectricModel, EdgeConnector, MaterialProperties};

use super::named_color;
use crate::common;
use crate::sexpr::Node;

mod write;

pub use write::{StackupChanged, StackupError, change_stackup, stackup_support};

/// What KiCad writes for a material that nobody chose.
const NOT_SPECIFIED: &str = "Not specified";

/// What a row of the stack-up is. Its layer says so even where the descriptive type is left out or was edited.
fn material_of(name: &str, kind: &str, layer: Option<Layer>) -> StackMaterial {
    let kind = kind.to_ascii_lowercase();
    match layer {
        Some(Layer::SolderMask(_)) => StackMaterial::SolderMask,
        Some(Layer::Silkscreen(_)) => StackMaterial::Silkscreen,
        Some(Layer::SolderPaste(_)) => StackMaterial::SolderPaste,
        Some(Layer::Copper(_)) => StackMaterial::Copper,
        _ if name.ends_with(".Cu") || kind == "copper" => StackMaterial::Copper,
        _ if kind.contains("solder mask") => StackMaterial::SolderMask,
        _ if kind.contains("silk") => StackMaterial::Silkscreen,
        _ if kind.contains("paste") => StackMaterial::SolderPaste,
        _ => StackMaterial::Dielectric,
    }
}

/// An entry of the model with the row of the file it is from.
struct Read {
    /// Index of the `layer` item.
    row: usize,
    /// Index of the sublayer in it.
    part: usize,
    entry: StackEntry,
}

/// The rows of a `stackup` item. A dielectric has an entry for each of its sublayers. Paste is not part of a finished board and is
/// left out.
fn entries(stack: &Node, layer_of: &dyn Fn(&str) -> Option<Layer>) -> Vec<Read> {
    let mut out = Vec::new();
    for (row, l) in stack.children("layer").enumerate() {
        let name = l.arg_str(0).unwrap_or("");
        let kind = l.value("type").unwrap_or("");
        let layer = layer_of(name);
        let material = material_of(name, kind, layer);
        if material == StackMaterial::SolderPaste {
            continue;
        }
        let parts = l
            .items()
            .split(|n| matches!(n, Node::Atom("addsublayer")) || n.is("addsublayer"));
        for (part, items) in parts.enumerate() {
            let value = |key: &str| items.iter().find(|n| n.is(key));
            let word = |key: &str| value(key).and_then(|n| n.arg_str(0)).map(str::trim);
            let number = |key: &str| value(key)?.arg_f64(0).filter(|v| v.is_finite());
            let thickness = value("thickness");
            let locked = thickness.is_some_and(|t| t.has_atom("locked"));
            let kind = match kind.to_ascii_lowercase().as_str() {
                "core" => Some(DielectricKind::Core),
                "prepreg" => Some(DielectricKind::Prepreg),
                _ => None,
            };
            let model = match word("dielectric_model") {
                Some("constant") => Some(DielectricModel::Constant),
                Some("djordjevic_sarkar") => Some(DielectricModel::DjordjevicSarkar),
                _ => None,
            };
            let entry = StackEntry {
                layer,
                material,
                thickness: thickness
                    .and_then(|t| t.arg_f64(0))
                    .map_or(0, common::board_mm),
                name: if part == 0 {
                    name.to_owned()
                } else {
                    format!("{name} ({})", part + 1)
                },
                color: word("color").and_then(named_color),
                dielectric_constant: number("epsilon_r"),
                loss_tangent: number("loss_tangent"),
                kind: kind.filter(|_| material == StackMaterial::Dielectric),
                substance: word("material")
                    .filter(|m| *m != NOT_SPECIFIED)
                    .unwrap_or("")
                    .to_owned(),
                thickness_locked: locked,
                properties: MaterialProperties {
                    frequency_hz: number("spec_frequency").filter(|f| *f > 0.0),
                    dielectric_model: model,
                    ..MaterialProperties::default()
                },
            };
            out.push(Read { row, part, entry });
        }
    }
    out
}

/// Reads the `stackup` item of a board's setup.
pub(super) fn read(board: &mut Board, stack: &Node, layer_of: &dyn Fn(&str) -> Option<Layer>) {
    let text = |key| stack.value(key).map(str::trim);
    board.finish = text("copper_finish")
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    board.build.impedance_controlled = stack.flag("dielectric_constraints");
    board.build.edge_plating = stack.flag("edge_plating");
    board.build.edge_connector = match text("edge_connector") {
        Some("yes") => EdgeConnector::Plain,
        Some("bevelled") => EdgeConnector::Bevelled,
        _ => EdgeConnector::None,
    };
    let mut stackup: Vec<StackEntry> = entries(stack, layer_of)
        .into_iter()
        .map(|r| r.entry)
        .collect();
    // The user's name of a copper layer is in the layer table.
    for e in &mut stackup {
        let copper = e.layer.filter(|l| matches!(l, Layer::Copper(_)));
        if let Some(info) = board.layers.iter().find(|i| Some(i.layer) == copper) {
            e.name.clone_from(&info.name);
        }
    }
    board.stackup = stackup;
    for e in &board.stackup {
        let shown = match e.material {
            StackMaterial::SolderMask => &mut board.mask_color,
            StackMaterial::Silkscreen => &mut board.silkscreen_color,
            StackMaterial::Copper
            | StackMaterial::Dielectric
            | StackMaterial::SolderPaste
            | StackMaterial::Coverlay
            | StackMaterial::Adhesive
            | StackMaterial::Stiffener => continue,
        };
        let top = matches!(
            e.layer,
            Some(Layer::SolderMask(Side::Top) | Layer::Silkscreen(Side::Top))
        );
        if e.color.is_some() && (top || shown.is_none()) {
            *shown = e.color;
        }
    }
}
