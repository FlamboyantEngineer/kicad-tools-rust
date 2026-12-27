//! What KiCad knows about the lines of the ratsnest: colours, what is hidden and jumper pads.

use std::collections::{HashMap, HashSet};

use ecad_model::Board;
use ecad_model::board::{ComponentId, Jumper};
use ecad_model::geometry::Color;

use crate::common::unescape_text;
use crate::json::Json;
use crate::sexpr::Node;

/// Applies the choices of KiCad's local project settings (`.kicad_prl`) about the ratsnest to
/// [`Board::net_display`]: hidden nets and net classes, the ratsnest switched off, and colours of
/// nets switched off. Text that is no JSON changes nothing.
///
/// Like [`hidden_layers`](super::hidden_layers) this is a view preference of one
/// person, so that reading a project does not ask for the file.
pub fn apply_ratsnest_settings(board: &mut Board, settings: &str) {
    let Some(json) = Json::parse(settings) else {
        return;
    };
    let Some(settings) = json.get("board") else {
        return;
    };
    let names = |key: &str| -> Vec<&str> {
        let list = settings.get(key).map_or(&[][..], Json::as_array);
        list.iter().filter_map(Json::as_str).collect()
    };
    // Net names are stored with their escapes, which the names of the board have lost.
    let nets = names("hidden_nets").into_iter().map(unescape_text);
    let nets: HashSet<String> = nets.collect();
    let classes = names("hidden_netclasses");
    for (id, net) in board.nets.iter().enumerate() {
        let class = net.class.as_deref().unwrap_or("Default");
        if nets.contains(&net.name) || classes.contains(&class) {
            board.net_display.hidden.insert(id);
        }
    }
    // Up to KiCad 8 the list holds numbers, which changed their meaning between versions.
    let shown = names("visible_items");
    board.net_display.all_hidden |= !shown.is_empty() && !shown.contains(&"ratsnest");
    if settings.get("net_color_mode").and_then(Json::as_f64) == Some(0.0) {
        board.net_display.colors.clear();
    }
}

/// Whether the text of KiCad's `pcbnew.json`, the settings of the board editor, asks for curved
/// ratsnest lines. `None` when it does not say.
pub fn curved_ratsnest(settings: &str) -> Option<bool> {
    match Json::parse(settings)?.path(&["pcb_display", "ratsnest_curved"])? {
        Json::Bool(curved) => Some(*curved),
        Json::Null | Json::Number(_) | Json::String(_) | Json::Array(_) | Json::Object(_) => None,
    }
}

/// The colours that `net_settings` of the project gives nets, or else their classes.
pub(crate) fn read_net_colors(board: &mut Board, settings: &Json) {
    // Of names that are equal without their escapes the first counts.
    let mut nets: HashMap<String, &Json> = HashMap::new();
    for (name, value) in settings.get("net_colors").map_or(&[][..], Json::members) {
        nets.entry(unescape_text(name)).or_insert(value);
    }
    let classes = settings.get("classes").map_or(&[][..], Json::as_array);
    let of_class = |name: &str| {
        let class = |c: &&Json| c.get("name").and_then(Json::as_str) == Some(name);
        css_color(classes.iter().find(class)?.get("pcb_color")?.as_str()?)
    };
    for (id, net) in board.nets.iter().enumerate() {
        let own = nets.get(&net.name);
        let color = own
            .and_then(|value| css_color(value.as_str()?))
            .or_else(|| of_class(net.class.as_deref()?))
            .or_else(|| of_class("Default"));
        if let Some(color) = color {
            board.net_display.colors.insert(id, color);
        }
    }
}

/// `rgb(1, 2, 3)`, `rgba(1, 2, 3, 0.5)` or `#010203`. A colour that is fully transparent stands
/// for none.
fn css_color(text: &str) -> Option<Color> {
    let text = text.trim();
    if text.starts_with('#') {
        return text.parse().ok().filter(|c: &Color| c.a > 0);
    }
    let (_, values) = text.strip_suffix(')')?.split_once('(')?;
    let mut values = values.split(',').map(|v| v.trim().parse::<f64>().ok());
    let mut channel = || Some(values.next()??.clamp(0.0, 255.0).round() as u8);
    let (r, g, b) = (channel()?, channel()?, channel()?);
    let alpha = values.next().unwrap_or(Some(1.0))?;
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    (a > 0).then(|| Color::rgba(r, g, b, a))
}

/// The pads of a footprint that KiCad takes for connected: those of a `jumper_pad_groups` entry and,
/// where `duplicate_pad_numbers_are_jumpers` is set, those of one number.
pub(super) fn read_jumpers(board: &mut Board, footprint: &Node, component: ComponentId) {
    let own: Vec<(usize, &str)> = board
        .pads
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, p)| p.component == Some(component))
        .map(|(i, p)| (i, p.number.as_str()))
        .collect();
    let mut groups: Vec<Vec<&str>> = footprint
        .child("jumper_pad_groups")
        .into_iter()
        .flat_map(Node::items)
        .map(|group| group.items().iter().filter_map(Node::as_str).collect())
        .collect();
    if footprint.flag("duplicate_pad_numbers_are_jumpers") {
        let mut numbers: Vec<&str> = own.iter().map(|(_, n)| *n).collect();
        numbers.sort_unstable();
        numbers.dedup();
        groups.extend(numbers.into_iter().map(|n| vec![n]));
    }
    for group in groups {
        let mut pads: Vec<usize> = own
            .iter()
            .filter(|(_, number)| group.contains(number))
            .map(|(i, _)| *i)
            .collect();
        if pads.len() > 1 {
            pads.sort_unstable();
            board.jumpers.push(Jumper { pads, drawn: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use ecad_model::board::Net;

    use super::*;

    fn board(nets: &[(&str, Option<&str>)]) -> Board {
        let net = |(name, class): &(&str, Option<&str>)| Net {
            class: class.map(Into::into),
            ..Net::new(*name)
        };
        Board {
            nets: nets.iter().map(net).collect(),
            ..Board::default()
        }
    }

    /// KT-PROJECT-7.2: what the local settings hide.
    #[test]
    fn local_settings_hide_nets_and_classes() {
        let mut b = board(&[
            ("GND", None),
            ("SDA", Some("Bus")),
            ("SCL", Some("Bus")),
            ("CLK", None),
        ]);
        let plain = b.clone();
        for nothing in ["", "no json", "{}", r#"{"board": 3}"#] {
            apply_ratsnest_settings(&mut b, nothing);
            assert_eq!(b, plain, "{nothing}");
        }
        let settings = r#"{"board": {"hidden_nets": ["GND", "gone"], "hidden_netclasses": ["Bus"],
            "net_color_mode": 1, "visible_items": ["vias", "ratsnest"]}}"#;
        apply_ratsnest_settings(&mut b, settings);
        assert_eq!(b.net_display.hidden, [0, 1, 2].into());
        assert!(!b.net_display.all_hidden);

        let mut b = plain;
        let settings = r#"{"board": {"hidden_netclasses": ["Default"]}}"#;
        apply_ratsnest_settings(&mut b, settings);
        assert_eq!(b.net_display.hidden, [0, 3].into());
    }

    /// KT-PROJECT-7.2: the switch of the whole ratsnest and that of the net colours.
    #[test]
    fn local_settings_switch_the_ratsnest_and_its_colours_off() {
        for (items, off) in [
            (r#"["vias", "ratsnest"]"#, false),
            (r#"["vias"]"#, true),
            // KiCad 8 and before.
            ("[0, 1, 2]", false),
            ("[]", false),
        ] {
            let mut b = board(&[("A", None)]);
            let settings = format!(r#"{{"board": {{"visible_items": {items}}}}}"#);
            apply_ratsnest_settings(&mut b, &settings);
            assert_eq!(b.net_display.all_hidden, off, "{items}");
        }
        for (mode, colors) in [(0, 0), (1, 1), (2, 1)] {
            let mut b = board(&[("A", None)]);
            b.net_display.colors.insert(0, Color::rgba(1, 2, 3, 4));
            let settings = format!(r#"{{"board": {{"net_color_mode": {mode}}}}}"#);
            apply_ratsnest_settings(&mut b, &settings);
            assert_eq!(b.net_display.colors.len(), colors, "mode {mode}");
        }
    }

    /// KT-PROJECT-7.3
    #[test]
    fn the_board_editor_says_whether_lines_are_curved() {
        let of = |value: &str| {
            curved_ratsnest(&format!(
                r#"{{"pcb_display": {{"ratsnest_curved": {value}}}}}"#
            ))
        };
        assert_eq!((of("true"), of("false")), (Some(true), Some(false)));
        assert_eq!(of("1"), None);
        assert_eq!(curved_ratsnest("{}"), None);
        assert_eq!(curved_ratsnest("no json"), None);
    }

    /// KT-PROJECT-2.5
    #[test]
    fn nets_have_their_own_colour_or_that_of_their_class() {
        let mut b = board(&[
            ("GND", None),
            ("SDA", Some("Bus")),
            ("SCL", Some("Bus")),
            ("CLK", Some("Clear")),
        ]);
        let settings = r##"{
            "net_colors": {"GND": "rgb(1, 2, 3)", "SDA": "rgba(255, 0, 0, 0.502)", "gone": "#fff"},
            "classes": [
                {"name": "Clear", "pcb_color": "rgba(9, 9, 9, 0.000)"},
                {"name": "Bus", "pcb_color": "#0A0B0C"},
                {"name": "None"}
            ]}"##;
        read_net_colors(&mut b, &Json::parse(settings).unwrap());
        let colors: Vec<_> = b.net_display.colors.into_iter().collect();
        let want = [
            (0, Color::rgba(1, 2, 3, 255)),
            (1, Color::rgba(255, 0, 0, 128)),
            (2, Color::rgba(10, 11, 12, 255)),
        ];
        assert_eq!(colors, want);
        assert_eq!(css_color("#01020380"), Some(Color::rgba(1, 2, 3, 128)));
        for nothing in [
            "",
            "#12",
            "#gggggg",
            "rgb(1, 2)",
            "rgb(1, 2, x)",
            "rgba(1, 2, 3, x)",
        ] {
            assert_eq!(css_color(nothing), None, "{nothing}");
        }
    }
}
