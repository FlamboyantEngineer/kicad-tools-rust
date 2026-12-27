//! What is drawn on what in a schematic.

use std::fmt;

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Schematic, nm, to_mm};
use super::invalid;
use super::items::types;
use super::step::sheet;
use super::symbols::body;

/// What [`layout_problems`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct LayoutOptions<'a> {
    /// The name or path of a sheet; without one it is all of them.
    pub sheet: Option<&'a str>,
    /// The grid that places have to be on.
    pub grid: i64,
}

impl Default for LayoutOptions<'_> {
    /// All sheets, with KiCad's usual grid of 1.27 mm.
    fn default() -> Self {
        Self {
            sheet: None,
            grid: nm(1.27),
        }
    }
}

/// What makes a drawing hard to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LayoutProblemKind {
    /// A place is off the grid.
    OffGrid,
    /// A wire goes through the drawing of a symbol.
    WireThroughSymbol,
    /// Two labels lie on each other.
    LabelOnLabel,
    /// Two symbols or sheets lie on each other.
    SymbolOnSymbol,
    /// A label lies on a symbol or sheet.
    LabelOnSymbol,
}

impl LayoutProblemKind {
    /// A short name that stays the same between versions.
    pub fn code(self) -> &'static str {
        match self {
            Self::OffGrid => "off-grid",
            Self::WireThroughSymbol => "wire-through-symbol",
            Self::LabelOnLabel => "label-on-label",
            Self::SymbolOnSymbol => "symbol-on-symbol",
            Self::LabelOnSymbol => "label-on-symbol",
        }
    }
}

impl fmt::Display for LayoutProblemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OffGrid => "off the grid",
            Self::WireThroughSymbol => "a wire goes through a symbol",
            Self::LabelOnLabel => "labels lie on each other",
            Self::SymbolOnSymbol => "symbols or sheets lie on each other",
            Self::LabelOnSymbol => "a label lies on a symbol or sheet",
        })
    }
}

/// Something that is hard to read.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutProblem {
    /// What it is.
    pub kind: LayoutProblemKind,
    /// The names of the sheet, such as `/Power/`.
    pub sheet: String,
    /// Where.
    pub at: [i64; 2],
    /// The one or two items it is about.
    pub items: Vec<Message>,
}

/// The box of a symbol's drawing, a sheet, or about that of a label's text, in millimetres.
pub(in crate::live) fn extent(item: &Message) -> Option<[f64; 4]> {
    let at = |f: &str| item.message(f).map(point).unwrap_or_default();
    let [x, y] = at("position");
    let area = match item.kind() {
        "SchematicSymbolInstance" => body(item)?,
        "SheetSymbol" => {
            let [w, h] = at("size");
            [x, y, x + w, y + h]
        }
        kind => {
            let [_, size] = at("text.attributes.size");
            let count = item.text("text.text").chars().count();
            let long = i64::try_from(count).unwrap_or(0) * size * 9 / 10;
            let spin = item.enumeration("spin_style");
            if kind != "LocalLabel" {
                // A flag around the text, with the line in its middle. Two of them fit on pins 2.54 mm apart.
                let (long, half) = (long + size, size * 3 / 4);
                let area = match spin.as_str() {
                    "SLSS_UP" => [x - half, y - long, x + half, y],
                    "SLSS_LEFT" => [x - long, y - half, x, y + half],
                    "SLSS_BOTTOM" => [x - half, y, x + half, y + long],
                    _ => [x, y - half, x + long, y + half],
                };
                return Some(area.map(to_mm));
            }
            // The text stands on the line, a little above it.
            match spin.as_str() {
                "SLSS_UP" => [x - size, y - long, x, y],
                "SLSS_LEFT" => [x - long, y - size, x, y],
                "SLSS_BOTTOM" => [x - size, y, x, y + long],
                _ => [x, y - size, x + long, y],
            }
        }
    };
    Some(area.map(to_mm))
}

/// Whether two boxes share more than an edge.
fn overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    let by = |i: usize| a[i + 2].min(b[i + 2]) - a[i].max(b[i]);
    by(0) > 0.05 && by(1) > 0.05
}

/// Whether a level or upright line goes through the inside of a box and does not only end there.
fn crosses([x1, y1]: [f64; 2], [x2, y2]: [f64; 2], [l, t, r, b]: [f64; 4]) -> bool {
    let within = |v: f64, a: f64, b: f64| v > a + 0.05 && v < b - 0.05;
    if (y1 - y2).abs() < 1e-6 {
        within(y1, t, b) && x1.min(x2) <= l && x1.max(x2) >= r
    } else {
        (x1 - x2).abs() < 1e-6 && within(x1, l, r) && y1.min(y2) <= t && y1.max(y2) >= b
    }
}

/// Looks over the drawing of the schematic: symbols, sheets, wires, and local, global and hierarchical labels. KiCad gives no sizes for texts; those are estimates.
///
/// # Errors
/// When there is no such sheet or the grid is not above 0, and as
/// [`Client::call`](super::super::Client::call).
pub fn layout_problems(
    schematic: &Schematic,
    options: &LayoutOptions,
) -> Result<Vec<LayoutProblem>, ApiError> {
    let grid = options.grid;
    if grid <= 0 {
        return Err(invalid("grid is a length in mm above 0"));
    }
    let sheets = match options.sheet {
        Some(name) => vec![sheet(schematic, name)?],
        None => schematic.sheets()?,
    };
    let mut found = Vec::new();
    for page in &sheets {
        let on = schematic.on(page);
        let kinds = [
            "symbol",
            "wire",
            "label",
            "global_label",
            "hierarchical_label",
            "sheet",
        ];
        let items = on.items(&types(&kinds, false)?)?;
        let mut note = |kind: LayoutProblemKind, which: &[&Message], at: [i64; 2]| {
            found.push(LayoutProblem {
                kind,
                sheet: page.names.clone(),
                at,
                items: which.iter().map(|i| (*i).clone()).collect(),
            });
        };
        let end = |i: &Message, f: &str| i.message(f).map(point).unwrap_or_default();
        let (wires, others): (Vec<_>, Vec<_>) =
            items.iter().partition(|i| i.kind() == "SchematicLine");
        let off = |p: &[i64; 2]| p.iter().any(|v| v % grid != 0);
        for wire in &wires {
            if let Some(end) = ["start", "end"]
                .map(|f| end(wire, f))
                .iter()
                .find(|p| off(p))
            {
                note(LayoutProblemKind::OffGrid, &[wire], *end);
            }
        }
        let boxes: Vec<_> = others.iter().map(|i| extent(i)).collect();
        for (n, (a, area)) in others.iter().zip(&boxes).enumerate() {
            let place = end(a, "position");
            if off(&place) {
                note(LayoutProblemKind::OffGrid, &[a], place);
            }
            let Some(area) = area else { continue };
            for wire in wires
                .iter()
                .filter(|_| a.kind() == "SchematicSymbolInstance")
            {
                let ends = ["start", "end"].map(|f| end(wire, f).map(to_mm));
                if crosses(ends[0], ends[1], *area) {
                    note(LayoutProblemKind::WireThroughSymbol, &[wire, a], place);
                }
            }
            for (b, other) in others.iter().zip(&boxes).skip(n + 1) {
                if other.is_none_or(|other| !overlap(*area, other)) {
                    continue;
                }
                let label = |i: &Message| i.kind().ends_with("Label");
                let what = match (label(a), label(b)) {
                    (true, true) => LayoutProblemKind::LabelOnLabel,
                    (false, false) => LayoutProblemKind::SymbolOnSymbol,
                    _ => LayoutProblemKind::LabelOnSymbol,
                };
                note(what, &[a, b], end(b, "position"));
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-TOOLS-4.8
    #[test]
    fn boxes_and_wires() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert!(overlap(a, [9.0, 9.0, 12.0, 12.0]) && !overlap(a, [10.0, 0.0, 12.0, 5.0]));
        assert!(crosses([-1.0, 5.0], [11.0, 5.0], a) && !crosses([-1.0, 5.0], [0.0, 5.0], a));
        assert!(!crosses([-1.0, 10.0], [11.0, 10.0], a));
    }
}
