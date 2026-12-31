//! What a library's symbol holds beyond the model, so that replacing the symbol keeps it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ecad_model::geometry::Point;
use ecad_model::schematic::{Pin, SchSymbol};

use super::{Kind, Losses};
use crate::common;
use crate::sch::{CUSTOM_PROPERTY, expand_stacked_pin_number, property_parts, sub_symbol_unit};
use crate::sexpr::{Node, ParseError, RootLists, root_keyword, root_lists};

/// The parts of a symbol's old text that [`SchSymbol`] has no place for, as written.
#[derive(Default)]
pub(crate) struct Unmodelled<'t> {
    /// Settings of the symbol itself, by their keyword.
    pub lists: Vec<(String, &'t str)>,
    /// Its fields.
    pub fields: Vec<OldField<'t>>,
    /// Its pins.
    pub pins: Vec<OldPin<'t>>,
    /// Items by unit and body style; zero stands for every one.
    pub bodies: BTreeMap<(u32, u32), Vec<&'t str>>,
    /// What cannot stay with the new symbol.
    pub lost: Losses,
}

/// A field of the replaced symbol.
pub(crate) struct OldField<'t> {
    pub name: String,
    pub value: String,
    pub private: bool,
    /// Not hidden. The reader hides private fields, which show in the symbol editor only.
    pub shown: bool,
    pub lists: Vec<&'t str>,
}

/// A pin of the replaced symbol.
pub(crate) struct OldPin<'t> {
    /// Its unit; zero for every one.
    pub unit: u32,
    pub numbers: Vec<String>,
    /// As the reader gives it.
    pub name: String,
    pub position: Point,
    /// Whether the name and the number have a text size of zero.
    pub zero_sizes: [bool; 2],
    /// What it has beyond the model, and its custom properties.
    pub lists: Vec<&'t str>,
}

impl<'t> OldPin<'t> {
    /// What the pin keeps when `new` takes its place. Custom properties of `new` stand for all the old ones.
    pub fn kept(&self, new: &Pin) -> impl Iterator<Item = &'t str> {
        let replaced = new.custom.as_ref().is_some_and(|c| !c.library.is_empty());
        let custom = |list: &str| root_keyword(list) == CUSTOM_PROPERTY;
        let lists = self.lists.iter().copied();
        lists.filter(move |list| !(replaced && custom(list)))
    }
}

/// One thing drawn in a sub-symbol.
struct Item<'t> {
    unit: u32,
    style: u32,
    text: &'t str,
    node: Node<'t>,
}

/// What the reader understands of a drawing or text.
const DRAWING_PARTS: [&str; 20] = [
    "start",
    "mid",
    "end",
    "center",
    "radius",
    "pts",
    "stroke",
    "fill",
    "major_radius",
    "minor_radius",
    "rotation_angle",
    "start_angle",
    "end_angle",
    "start_shape",
    "end_shape",
    "at",
    "size",
    "margins",
    "effects",
    "uuid",
];

/// Whether the reader draws a list of a sub-symbol.
fn is_drawn(head: &str) -> bool {
    matches!(
        head,
        "pin"
            | "text"
            | "text_box"
            | "polyline"
            | "rectangle"
            | "circle"
            | "arc"
            | "bezier"
            | "ellipse"
            | "ellipse_arc"
    )
}

/// The child lists of the list `text` that `known` does not name.
fn other_lists<'t>(text: &'t str, known: &[&str]) -> Result<Vec<&'t str>, ParseError> {
    Ok(root_lists(text)?
        .lists
        .into_iter()
        .filter(|(_, n)| !known.iter().any(|k| n.is(k)))
        .map(|(range, _)| &text[range])
        .collect())
}

fn pin_numbers(pin: &Node) -> Vec<String> {
    let number = pin.value("number").unwrap_or("");
    let number = if number == "~" { "" } else { number };
    expand_stacked_pin_number(number).unwrap_or_else(|| vec![number.to_owned()])
}

/// The last symbol named `name`, which is the one that counts.
fn find<'r, 't>(
    root: &'r RootLists<'t>,
    name: &str,
) -> Option<&'r (std::ops::Range<usize>, Node<'t>)> {
    let same = |n: &Node| n.is("symbol") && n.arg_str(0) == Some(name);
    root.lists.iter().rev().find(|(_, n)| same(n))
}

impl<'t> Unmodelled<'t> {
    /// Which of the old pins each of `pins`, given with its unit, is. A pin that kept its number
    /// and name is itself, then one at the same place with the same name, whose number changed,
    /// then one of the same number. So two pins that exchange their numbers stay the pins they are.
    pub fn pins_of(&self, pins: &[(u32, &Pin)]) -> Vec<Option<usize>> {
        let mut by_number: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_place: HashMap<Point, Vec<usize>> = HashMap::new();
        for (i, old) in self.pins.iter().enumerate() {
            for number in &old.numbers {
                by_number.entry(number).or_default().push(i);
            }
            by_place.entry(old.position).or_default().push(i);
        }
        // How many pins of a unit an old one is already; one for each of its numbers.
        let mut taken: HashMap<(usize, u32), usize> = HashMap::new();
        let mut found = vec![None; pins.len()];
        let same_name = |old: &OldPin<'_>, p: &Pin| {
            let old = if old.name == "~" { "" } else { &old.name };
            let new = if p.name == "~" { "" } else { &p.name };
            old == new || common::convert_overbars(old) == new
        };
        for rank in 0..3 {
            for (found, &(unit, p)) in found.iter_mut().zip(pins) {
                if found.is_some() {
                    continue;
                }
                let candidates = if rank == 1 {
                    by_place.get(&p.position)
                } else {
                    by_number.get(p.number.as_str())
                };
                let free = candidates.into_iter().flatten().copied().filter(|&i| {
                    let old = &self.pins[i];
                    (old.unit == 0 || old.unit == unit)
                        && (rank == 2 || same_name(old, p))
                        && taken.get(&(i, unit)).is_none_or(|n| *n < old.numbers.len())
                });
                let best = free.min_by_key(|&i| self.pins[i].position != p.position);
                if let Some(i) = best {
                    *taken.entry((i, unit)).or_default() += 1;
                    *found = Some(i);
                }
            }
        }
        found
    }

    /// Collects what `text`, a library with the lists `root`, holds for the symbol that
    /// `symbol` replaces, itself or through the symbols it is derived from. `name` is that of both.
    pub fn of(
        text: &'t str,
        root: &RootLists<'t>,
        symbol: &SchSymbol,
        name: &str,
    ) -> Result<Self, ParseError> {
        let mut kept = Self::default();
        let mut seen = HashSet::new();
        let mut name = name;
        while seen.insert(name.to_owned())
            && let Some((range, node)) = find(root, name)
        {
            let text = &text[range.clone()];
            let parent = node.value("extends");
            let items = kept.add_entry(text, name, parent.is_none(), symbol)?;
            if let Some(parent) = parent {
                name = parent;
                continue;
            }
            kept.add_items(items, symbol)?;
            break;
        }
        Ok(kept)
    }

    /// Adds the settings and fields of one entry, where a derived one has not set them. The
    /// body of a symbol that is not derived is returned.
    fn add_entry(
        &mut self,
        text: &'t str,
        name: &str,
        is_root: bool,
        symbol: &SchSymbol,
    ) -> Result<Vec<Item<'t>>, ParseError> {
        let has_pins =
            !symbol.pins.is_empty() || symbol.other_units.iter().any(|u| !u.pins.is_empty());
        let item_name = name.rsplit_once(':').map_or(name, |(_, n)| n);
        let mut items = Vec::new();
        let mut own = Vec::new();
        for (range, node) in root_lists(text)?.lists {
            let text = &text[range];
            match node.head().unwrap_or("") {
                "extends" | "in_bom" | "on_board" => {}
                // A derived symbol has these from its parent.
                "symbol" | "power" | "exclude_from_sim" | "pin_names" | "pin_numbers"
                | "body_styles"
                    if !is_root => {}
                "pin_names" | "pin_numbers" if has_pins => {}
                // `(power local)` says more than the model.
                "power" if !symbol.power || node.arg_str(0).is_none() => {}
                "exclude_from_sim" if symbol.simulation.is_some() => {}
                "property" => {
                    let Some((private, key, value)) = property_parts(&node) else {
                        continue;
                    };
                    if self.fields.iter().any(|f| f.name == key) {
                        continue;
                    }
                    self.fields.push(OldField {
                        name: key.to_owned(),
                        value: value.to_owned(),
                        private,
                        shown: common::effects(&node, u64::MAX).1,
                        lists: other_lists(text, &["id", "at", "effects", "hide", "show_name"])?,
                    });
                }
                "symbol" => {
                    let unit = common::unescape_text(node.arg_str(0).unwrap_or(""));
                    let (unit, style) = sub_symbol_unit(&unit, item_name);
                    for (range, node) in root_lists(text)?.lists {
                        items.push(Item {
                            unit,
                            style,
                            text: &text[range],
                            node,
                        });
                    }
                }
                head if is_drawn(head) => items.push(Item {
                    unit: 0,
                    style: 0,
                    text,
                    node,
                }),
                head => own.push((head.to_owned(), text)),
            }
        }
        // Pin maps and the footprints they belong to are inherited together.
        let key = |head: &str| match head {
            "associated_footprints" => "pin_maps".to_owned(),
            head => head.to_owned(),
        };
        own.retain(|(head, _)| !self.lists.iter().any(|(h, _)| key(h) == key(head)));
        self.lists.append(&mut own);
        Ok(items)
    }

    /// Sorts out the body: the model holds the first body style, and texts of one unit only.
    fn add_items(&mut self, items: Vec<Item<'t>>, symbol: &SchSymbol) -> Result<(), ParseError> {
        let main = symbol.unit.max(1);
        let others: BTreeSet<u32> = symbol.other_units.iter().map(|u| u.unit).collect();
        let lost = &mut self.lost;

        // Another body style has pins of its own. It fits only a symbol with the same pins.
        let pins = symbol
            .pins
            .iter()
            .chain(symbol.other_units.iter().flat_map(|u| &u.pins));
        let numbers: BTreeSet<String> = pins.map(|p| p.number.clone()).collect();
        let mut styles: BTreeSet<u32> = items.iter().map(|i| i.style).filter(|&s| s > 1).collect();
        styles.retain(|&style| {
            let own: BTreeSet<String> = items
                .iter()
                .filter(|i| i.node.is("pin") && (i.style == 0 || i.style == style))
                .flat_map(|i| pin_numbers(&i.node))
                .collect();
            let fits = own == numbers;
            if !fits {
                lost.about(
                    Kind::Other,
                    "body style {}, which has other pins than the new symbol",
                    &style.to_string(),
                );
                self.lists.retain(|(head, _)| head != "body_styles");
            }
            fits
        });

        for item in items {
            let Item {
                unit, style, text, ..
            } = item;
            let node = &item.node;
            let head = node.head().unwrap_or("");
            let mut keep = |unit, style| self.bodies.entry((unit, style)).or_default().push(text);
            if style > 1 && !styles.contains(&style) {
                continue;
            }
            // Private items show in the symbol editor only, and the reader skips hidden texts.
            let own = style > 1
                || matches!(node.arg(0), Some(Node::Atom("private")))
                || (head == "text" && !common::effects(node, u64::MAX).1);
            let body = is_drawn(head);
            if unit != 0 && unit != main && !others.contains(&unit) {
                if own || !body || head.starts_with("text") {
                    lost.about(
                        Kind::Other,
                        "what unit {} held beyond its pins and drawings",
                        &unit.to_string(),
                    );
                }
                continue;
            }
            if own || !body {
                keep(unit, style);
                continue;
            }
            // The new symbol draws what all styles share in the first one.
            if style == 0 {
                for &style in &styles {
                    keep(unit, style);
                }
            }
            match head {
                "pin" => {
                    let known = ["at", "length", "name", "number", "hide"];
                    let at = common::at(node).0;
                    let zero = |key| {
                        let text = node.child(key);
                        text.is_some_and(|t| common::effects(t, u64::MAX).0.height == 0)
                    };
                    self.pins.push(OldPin {
                        unit,
                        numbers: pin_numbers(node),
                        name: node.value("name").unwrap_or("").to_owned(),
                        position: Point::new(at.x, -at.y),
                        zero_sizes: [zero("name"), zero("number")],
                        lists: other_lists(text, &known)?,
                    });
                    continue;
                }
                "text" | "text_box" if unit == 0 => {
                    for &unit in &others {
                        keep(unit, 1);
                    }
                }
                "text" | "text_box" if unit != main => {
                    keep(unit, 1);
                    continue;
                }
                _ => {}
            }
            for part in node.lists().filter_map(Node::head) {
                if !DRAWING_PARTS.contains(&part) {
                    lost.about(Kind::Other, "the `{}` of a drawing or text", part);
                }
            }
            if node
                .child("effects")
                .is_some_and(|e| e.child("href").is_some())
            {
                lost.add(Kind::Other, "the link of a text");
            }
            let fill = node.child("fill").and_then(|f| f.value("type"));
            if fill.is_some_and(|f| f.ends_with("hatch")) {
                lost.add(Kind::Look, "the hatching of a drawing");
            }
        }
        Ok(())
    }
}
