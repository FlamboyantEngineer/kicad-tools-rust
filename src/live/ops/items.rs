//! What KiCad's messages say about an item, and names of items.

use std::collections::BTreeMap;

use super::super::geometry;
use super::super::proto::Message;
use super::super::{ApiError, Board, item_id};
use super::invalid;
use super::names::{self, fits};

/// The kinds of items by their short names: board, then schematic.
const KINDS: [(&str, &str); 38] = [
    ("footprint", "KOT_PCB_FOOTPRINT"),
    ("pad", "KOT_PCB_PAD"),
    ("track", "KOT_PCB_TRACE"),
    ("arc", "KOT_PCB_ARC"),
    ("via", "KOT_PCB_VIA"),
    ("zone", "KOT_PCB_ZONE"),
    ("text", "KOT_PCB_TEXT"),
    ("textbox", "KOT_PCB_TEXTBOX"),
    ("shape", "KOT_PCB_SHAPE"),
    ("dimension", "KOT_PCB_DIMENSION"),
    ("group", "KOT_PCB_GROUP"),
    ("table", "KOT_PCB_TABLE"),
    ("image", "KOT_PCB_REFERENCE_IMAGE"),
    ("barcode", "KOT_PCB_BARCODE"),
    ("field", "KOT_PCB_FIELD"),
    ("marker", "KOT_PCB_MARKER"),
    ("point", "KOT_PCB_POINT"),
    ("symbol", "KOT_SCH_SYMBOL"),
    ("wire", "KOT_SCH_LINE"),
    ("junction", "KOT_SCH_JUNCTION"),
    ("no_connect", "KOT_SCH_NO_CONNECT"),
    ("label", "KOT_SCH_LABEL"),
    ("global_label", "KOT_SCH_GLOBAL_LABEL"),
    ("hierarchical_label", "KOT_SCH_HIER_LABEL"),
    ("directive_label", "KOT_SCH_DIRECTIVE_LABEL"),
    ("sheet", "KOT_SCH_SHEET"),
    ("text", "KOT_SCH_TEXT"),
    ("textbox", "KOT_SCH_TEXTBOX"),
    ("shape", "KOT_SCH_SHAPE"),
    ("image", "KOT_SCH_BITMAP"),
    ("table", "KOT_SCH_TABLE"),
    ("bus_entry", "KOT_SCH_BUS_WIRE_ENTRY"),
    ("bus_entry", "KOT_SCH_BUS_BUS_ENTRY"),
    ("group", "KOT_SCH_GROUP"),
    ("rule_area", "KOT_SCH_RULE_AREA"),
    ("marker", "KOT_SCH_MARKER"),
    ("sheet_pin", "KOT_SCH_SHEET_PIN"),
    ("table_cell", "KOT_SCH_TABLECELL"),
];

/// Kinds that only come inside another item or are not part of the design.
const NOT_LISTED: [&str; 6] = ["pad", "field", "marker", "point", "sheet_pin", "table_cell"];

/// KiCad's names of the item types `kinds` asks for.
pub(in crate::live) fn types(kinds: &[&str], board: bool) -> Result<Vec<&'static str>, ApiError> {
    let prefix = if board { "KOT_PCB" } else { "KOT_SCH" };
    let here = || KINDS.iter().filter(|(_, t)| t.starts_with(prefix));
    if kinds.is_empty() {
        let usual = here().filter(|(k, _)| !NOT_LISTED.contains(k));
        return Ok(usual.map(|(_, t)| *t).collect());
    }
    if let Some(wrong) = kinds.iter().find(|k| !here().any(|(kind, _)| kind == *k)) {
        let all: Vec<_> = here().map(|(k, _)| *k).collect();
        return Err(invalid(format!(
            "there is no kind {wrong}; the kinds are {}",
            all.join(" ")
        )));
    }
    let wanted = here().filter(|(k, _)| kinds.contains(k));
    Ok(wanted.map(|(_, t)| *t).collect())
}

/// Where a copper layer lies between the front, 0, and the back; `None` for another layer.
pub(in crate::live) fn depth(layer: &str) -> Option<u32> {
    match layer {
        "BL_F_Cu" => Some(0),
        "BL_B_Cu" => Some(u32::MAX),
        _ => layer
            .strip_prefix("BL_In")?
            .strip_suffix("_Cu")?
            .parse()
            .ok(),
    }
}

/// Whether an item is on one of these layers. A via is on every copper layer it goes through.
pub(in crate::live) fn is_on(item: &Message, layers: &[String]) -> bool {
    let own = layer_codes(item);
    if item.kind() == "Via" {
        let ends = own.iter().filter_map(|l| depth(l));
        let (first, last) = (ends.clone().min(), ends.max());
        let through = first.unwrap_or(0)..=last.unwrap_or(u32::MAX);
        let mut wanted = layers.iter().filter_map(|l| depth(l));
        return wanted.any(|d| through.contains(&d));
    }
    own.iter().any(|l| layers.contains(l))
}

/// The text of a field of a symbol, a sheet or a footprint.
pub(in crate::live) fn field_text<'a>(item: &'a Message, field: &str) -> &'a str {
    if !item.has_field(field) {
        return "";
    }
    let inner = if item.name().starts_with("board.") {
        "text.text.text"
    } else {
        "text.text"
    };
    item.message(field).map_or("", |f| f.text(inner))
}

/// The layers an item names, such as `BL_F_Cu`: for a via the first and the last.
pub(in crate::live) fn layer_codes(item: &Message) -> Vec<String> {
    if item.kind().starts_with("Schematic") {
        return Vec::new();
    }
    let fields = ["layer", "layers", "pad_stack.layers"];
    let field = fields.into_iter().find(|f| item.has_field(f));
    field.map_or_else(Vec::new, |f| item.enums(f))
}

/// The net of a copper item.
pub(in crate::live) fn net_of(item: &Message) -> &str {
    let field = ["net.name", "copper_settings.net.name"]
        .into_iter()
        .find(|f| item.has_field(f));
    field.map_or("", |f| item.text(f))
}

/// Whether an item is placed in a region of millimetres: a track or an arc with its ends and its middle.
pub(in crate::live) fn within(item: &Message, [left, top, right, bottom]: [f64; 4]) -> bool {
    let inside = |p: [i64; 2]| {
        let [x, y] = p.map(super::super::to_mm);
        (left..=right).contains(&x) && (top..=bottom).contains(&y)
    };
    let others = ["mid", "end"].into_iter().filter(|f| item.has_field(f));
    let mut others = others.filter_map(|f| item.message(f)).map(geometry::point);
    geometry::position(item).is_some_and(inside) && others.all(inside)
}

/// Whether a net fits one of the names or patterns; any does when there are none.
pub(in crate::live) fn net_filter<'a>(names: &[&'a str]) -> impl Fn(&str) -> bool + use<'a> {
    let names = names.to_vec();
    move |net| {
        let fit = |n: &&str| *n == net || n.contains(['*', '?']) && fits(n, net);
        names.is_empty() || names.iter().any(fit)
    }
}

/// The items of one kind in a footprint.
pub(in crate::live) fn parts(
    footprint: &Message,
    kind: &'static str,
) -> impl Iterator<Item = Message> {
    let items = footprint.messages("definition.items");
    let items = items.filter_map(Message::unpack);
    items.filter(move |i| i.kind() == kind)
}

pub(in crate::live) fn reference(footprint: &Message) -> &str {
    field_text(footprint, "reference_field")
}

/// The footprints that references, patterns and ids name. A name that fits none is an error. A reference
/// that has a star in it, such as the `REF**` of a part without a number, is no pattern.
pub(in crate::live) fn named<'a>(
    all: &'a [(String, Message)],
    names: &[&str],
) -> Result<Vec<&'a Message>, ApiError> {
    let mut out: Vec<&Message> = Vec::new();
    for name in names {
        let names = all.iter().map(|(r, f)| (r.as_str(), item_id(f)));
        let found = names::named(names, name);
        if found.is_empty() {
            return Err(invalid(format!("there is no footprint {name}")));
        }
        for at in found {
            let (_, footprint) = &all[at];
            if !out.iter().any(|f| item_id(f) == item_id(footprint)) {
                out.push(footprint);
            }
        }
    }
    Ok(out)
}

/// Puts a footprint at a place with everything in it, or says which one cannot go there whole.
pub(in crate::live) fn put_at(
    footprint: &mut Message,
    place: [i64; 2],
    angle: Option<f64>,
) -> Result<(), ApiError> {
    let moved = geometry::try_place(footprint, place, angle);
    moved.map_err(|e| invalid(format!("{}: {e}", reference(footprint))))
}

pub(in crate::live) fn lock(locked: bool) -> &'static str {
    if locked { "LS_LOCKED" } else { "LS_UNLOCKED" }
}

pub(in crate::live) fn known_net<'n>(
    nets: &'n [Message],
    name: &str,
) -> Result<&'n Message, ApiError> {
    let found = nets.iter().find(|n| n.text("name") == name);
    found.ok_or_else(|| {
        let near = nets
            .iter()
            .map(|n| n.text("name"))
            .filter(|n| fits(name, n));
        let near: Vec<_> = near.take(5).collect();
        invalid(format!(
            "there is no net {name}; similar: {}",
            near.join(" ")
        ))
    })
}

pub(in crate::live) fn distance(a: [i64; 2], b: [i64; 2]) -> f64 {
    ((a[0] - b[0]) as f64).hypot((a[1] - b[1]) as f64)
}

/// Checks that there is a net of each name. A pattern may fit none.
pub(in crate::live) fn check_nets(board: &Board, names: &[&str]) -> Result<(), ApiError> {
    let exact = |n: &&&str| !n.is_empty() && !n.contains(['*', '?']);
    let mut exact = names.iter().filter(exact).peekable();
    if exact.peek().is_some() {
        let nets = board.nets(&[])?;
        for name in exact {
            known_net(&nets, name)?;
        }
    }
    Ok(())
}

pub(in crate::live) fn is_back(footprint: &Message) -> bool {
    footprint.enumeration("layer") == "BL_B_Cu"
}

pub(in crate::live) fn symbol_of(footprint: &Message) -> Option<&str> {
    footprint
        .messages("symbol_path.path")
        .last()
        .map(|p| p.text("value"))
}

/// The footprints of every sheet by the sheet's name, such as `/Channel 1/`.
pub(in crate::live) fn by_sheet(all: &[(String, Message)]) -> BTreeMap<&str, Vec<&Message>> {
    let mut out: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
    for (_, footprint) in all {
        let sheet = footprint.text("symbol_sheet_name");
        if !sheet.is_empty() && symbol_of(footprint).is_some() {
            out.entry(sheet).or_default().push(footprint);
        }
    }
    out
}

/// How a footprint is shown in a dry run that turns it over. KiCad moves what is in it as well.
pub(in crate::live) fn flipped(footprint: &Message) -> Message {
    let layer = if is_back(footprint) {
        "BL_F_Cu"
    } else {
        "BL_B_Cu"
    };
    footprint.clone().with("layer", layer)
}

/// The box around items with a margin.
pub(in crate::live) fn around(
    board: &Board,
    ids: &[String],
    margin: f64,
) -> Result<[f64; 4], ApiError> {
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    if ids.is_empty() {
        return Err(invalid("an area needs footprints or a region"));
    }
    let start = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    let boxes = board.bounds(&ids, false)?;
    if boxes.is_empty() {
        return Err(invalid("KiCad does not say where the area's items are"));
    }
    let [l, t, r, b] = boxes.into_iter().fold(start, |all, (_, one)| {
        [
            all[0].min(one[0]),
            all[1].min(one[1]),
            all[2].max(one[2]),
            all[3].max(one[3]),
        ]
    });
    Ok([l - margin, t - margin, r + margin, b + margin])
}
