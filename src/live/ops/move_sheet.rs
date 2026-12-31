//! Parts of a sheet for a sheet of their own.

use std::collections::{BTreeMap, BTreeSet};

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::{ApiError, Schematic, item_id, vector};
use super::connect::{Connector, LabelKind, NetMark, NetStyle, label, shape_of, touches};
use super::items::{field_text, types};
use super::sheets::{NewSheet, SheetFiles, below, sheet_name, sheet_symbol, without_sheet};
use super::step::{on_document, vector_nm};
use super::symbols::{Direction, Pin, Placed, pins_of, reference, with_library_ids};
use super::{Step, invalid};

/// The distance between the pins of a new sheet.
const ROW: i64 = 2_540_000;

const LOCAL: NetMark = NetMark::Label(LabelKind::Local);

/// Pins that are not connected as before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangedNet {
    /// These were on one net.
    Was(BTreeSet<String>),
    /// These are now.
    Is(BTreeSet<String>),
}

/// What [`move_to_sheet`] did.
#[derive(Debug)]
pub struct MovedToSheet {
    /// Whether the schematic was changed: not in a dry run.
    pub applied: bool,
    /// The symbol of the new sheet.
    pub sheet: Option<Message>,
    /// How many items the new sheet holds.
    pub items: usize,
    /// The nets that go on through a pin of the sheet.
    pub sheet_pins: Vec<String>,
    /// What is connected in another way than before. There should be none.
    pub changed: Vec<ChangedNet>,
    /// Why [`MovedToSheet::changed`] could not be found out.
    pub not_compared: Option<ApiError>,
}

/// Which places of a sheet are connected.
struct Contacts {
    places: BTreeMap<[i64; 2], usize>,
    parent: Vec<usize>,
}

impl Contacts {
    fn new(points: BTreeSet<[i64; 2]>, wires: &[([i64; 2], [i64; 2])]) -> Self {
        let places: BTreeMap<_, _> = points
            .into_iter()
            .enumerate()
            .map(|(n, p)| (p, n))
            .collect();
        let mut out = Self {
            parent: (0..places.len()).collect(),
            places,
        };
        for wire in wires {
            let on = out.places.iter().filter(|(p, _)| touches(*wire, **p));
            let on: Vec<_> = on.map(|(_, n)| *n).collect();
            for pair in on.windows(2) {
                let (a, b) = (out.root(pair[0]), out.root(pair[1]));
                out.parent[a] = b;
            }
        }
        out
    }

    fn root(&self, mut n: usize) -> usize {
        while self.parent[n] != n {
            n = self.parent[n];
        }
        n
    }

    fn group(&self, place: [i64; 2]) -> Option<usize> {
        self.places.get(&place).map(|n| self.root(*n))
    }
}

/// What touches: the pins of parts, and what draws the net.
#[derive(Default)]
struct Group {
    moving: Vec<(String, Pin)>,
    /// Something that stays is connected: a part, a sheet or a bus.
    stays: bool,
    /// Net names with what draws them.
    names: Vec<(String, NetMark)>,
}

fn label_kind(item: &Message) -> Option<LabelKind> {
    match item.kind() {
        "LocalLabel" => Some(LabelKind::Local),
        "GlobalLabel" => Some(LabelKind::Global),
        "HierarchicalLabel" => Some(LabelKind::Hierarchical),
        _ => None,
    }
}

/// A name for a net without one, from a pin on it: `U1_Q`, and `U1_Q_N` for a pin with a bar over its
/// name. One that is in use already would join two nets, so then the pin's number and a count follow.
fn new_name(reference: &str, pin: &Pin, used: &mut BTreeSet<String>) -> String {
    let clean = |text: &str| -> String {
        let mut out = String::new();
        // Whether each open brace began a bar.
        let mut open = Vec::new();
        let mut before = ' ';
        for c in text.chars() {
            match c {
                '{' => open.push(before == '~'),
                '}' if open.pop() == Some(true) => out.push_str("_N"),
                c if c.is_alphanumeric() || "_+-".contains(c) => out.push(c),
                _ => {}
            }
            before = c;
        }
        out
    };
    let (part, number) = (clean(reference), clean(&pin.number));
    let name = clean(&pin.name);
    let short = format!("{part}_{}", if name.is_empty() { &number } else { &name });
    let long = format!("{part}_{number}");
    let more = (2_u32..).map(|n| format!("{long}_{n}"));
    let mut all = [short, long.clone()].into_iter().chain(more);
    let free = all.find(|name| !used.contains(name)).unwrap_or(long);
    used.insert(free.clone());
    free
}

/// Which pins are connected with each other, power symbols left out. What a net is called does not
/// count.
fn partition(schematic: &Schematic) -> Result<BTreeSet<BTreeSet<String>>, ApiError> {
    let placed = Placed::read(schematic.clone())?;
    let mut names = BTreeMap::new();
    for (sheet, symbol) in &placed.symbols {
        if reference(symbol).starts_with('#') {
            continue;
        }
        for pin in pins_of(symbol) {
            let name = format!("{}.{}", reference(symbol), pin.number);
            names.insert((placed.sheets[*sheet].path.clone(), pin.id), name);
        }
    }
    let nets = placed.schematic.nets(&["KOT_SCH_PIN"])?;
    let pins = nets.into_iter().map(|net| {
        let all = net.items.into_iter();
        let all = all.flat_map(|(sheet, ids)| ids.into_iter().map(move |id| (sheet.clone(), id)));
        all.filter_map(|key| names.get(&key).cloned()).collect()
    });
    Ok(pins.filter(|p: &BTreeSet<_>| !p.is_empty()).collect())
}

/// Moves parts, and the wiring that only serves them, from their sheet to a new one. Where a net goes on to
/// parts that stay, the new sheet gets a hierarchical label and a sheet pin; one with a power symbol or a
/// global label goes on through one. References and places stay. Two undo steps: the sheet, then what is on it.
///
/// `references` are references, patterns or ids of symbols on one sheet.
///
/// # Errors
/// When there is no such symbol, they are on several sheets or their sheet's file is used twice, when a name
/// or a file is in use, and as [`Document::commit`](super::super::Document::commit).
pub fn move_to_sheet(
    schematic: &Schematic,
    references: &[&str],
    new: &NewSheet,
    step: &Step,
) -> Result<MovedToSheet, ApiError> {
    let placed = Placed::read(schematic.clone())?;
    let NewSheet { name, file, at } = *new;
    let [x, y] = on_document("the place of the new sheet", at)?;
    let chosen: BTreeSet<_> = placed.named(references)?.into_iter().collect();
    let Some(source) = chosen.first().map(|i| placed.symbols[*i].0) else {
        return Err(invalid("references names no symbol"));
    };
    if chosen.iter().any(|i| placed.symbols[*i].0 != source) {
        return Err(invalid("the symbols are on more than one sheet"));
    }
    let from = &placed.sheets[source];
    let mut files = SheetFiles::new(schematic, &placed.sheets);
    if files.is_shared(source) {
        return Err(invalid(format!("{} is used by several sheets", from.file)));
    }
    sheet_name(&placed.sheets, from, name)?;
    let file = files.new_file(source, file)?;
    let on = schematic.on(from);
    let types = types(&[], false)?;
    let drawing: Vec<_> = on
        .items(&types)?
        .into_iter()
        .filter(|i| i.kind() != "SchematicSymbolInstance")
        .collect();
    let here: Vec<_> = placed
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, (s, _))| *s == source)
        .collect();

    // What touches what.
    let end = |i: &Message, f: &str| i.message(f).map(point).unwrap_or_default();
    let is_wire = |i: &Message| i.kind() == "SchematicLine" && i.enumeration("type") == "SLT_WIRE";
    let is_bus = |i: &Message| i.kind() == "SchematicLine" && i.enumeration("type") == "SLT_BUS";
    let mut points = BTreeSet::new();
    let mut wires = Vec::new();
    let places = |i: &Message| -> Vec<[i64; 2]> {
        match i.kind() {
            "SchematicLine" if is_wire(i) || is_bus(i) => vec![end(i, "start"), end(i, "end")],
            "Junction" | "NoConnectMarker" => vec![end(i, "position")],
            "SheetSymbol" => i.messages("pins").map(|p| end(p, "position")).collect(),
            "BusEntry" => {
                let ([x, y], [w, h]) = (end(i, "position"), end(i, "size"));
                vec![[x, y], [x + w, y + h]]
            }
            _ if label_kind(i).is_some() => vec![end(i, "position")],
            _ => Vec::new(),
        }
    };
    for item in &drawing {
        points.extend(places(item));
        if is_wire(item) || is_bus(item) {
            wires.push((end(item, "start"), end(item, "end")));
        }
    }
    for (_, (_, symbol)) in &here {
        points.extend(pins_of(symbol).iter().map(|p| p.at));
    }
    let contacts = Contacts::new(points, &wires);
    let mut groups: BTreeMap<usize, Group> = BTreeMap::new();
    let mut powers = Vec::new();
    // Local power symbols name a net of their sheet, as local labels do.
    let mut local_powers = Vec::new();
    for (index, (_, symbol)) in &here {
        let power = reference(symbol).starts_with('#') && !chosen.contains(index);
        let kind = match symbol.enumeration("definition.type").as_str() {
            "SST_GLOBAL_POWER" => Some(NetMark::Power),
            "SST_LOCAL_POWER" => Some(LOCAL),
            _ => None,
        };
        for pin in pins_of(symbol) {
            let Some(root) = contacts.group(pin.at) else {
                continue;
            };
            let group = groups.entry(root).or_default();
            if kind == Some(LOCAL) {
                let name = field_text(symbol, "value_field").to_owned();
                local_powers.push((*index, root, name, pin.clone()));
            }
            if power {
                if let Some(kind) = kind {
                    let name = field_text(symbol, "value_field").to_owned();
                    group.names.push((name, kind));
                }
                powers.push((*index, root));
            } else if chosen.contains(index) {
                group.moving.push((reference(symbol).to_owned(), pin));
            } else {
                group.stays = true;
            }
        }
    }
    for item in &drawing {
        for place in places(item) {
            let Some(root) = contacts.group(place) else {
                continue;
            };
            let group = groups.entry(root).or_default();
            if let Some(kind) = label_kind(item) {
                let name = item.text("text.text").to_owned();
                group.names.push((name, NetMark::Label(kind)));
            }
            group.stays |= is_bus(item) || matches!(item.kind(), "SheetSymbol" | "BusEntry");
        }
    }
    let moves = |root: usize| {
        groups
            .get(&root)
            .is_some_and(|g| !g.moving.is_empty() && !g.stays)
    };

    // The names that connect the new sheet with its parent, and how the parent calls them.
    let mut crossing: BTreeMap<String, LabelKind> = BTreeMap::new();
    let staying: BTreeSet<_> = groups
        .iter()
        .filter(|(root, _)| !moves(**root))
        .flat_map(|(_, g)| {
            g.names
                .iter()
                .filter(|(_, k)| *k == LOCAL)
                .map(|(n, _)| n.clone())
        })
        .collect();
    let mut inside: Vec<Message> = Vec::new();
    let mut outside: Vec<Message> = Vec::new();
    let mut gone: Vec<String> = Vec::new();
    let mut connector = Connector::new(&placed, NetStyle::default());
    // Every name that draws a net here, or anywhere with a power symbol.
    let mut used: BTreeSet<String> = drawing
        .iter()
        .filter(|i| label_kind(i).is_some())
        .map(|i| i.text("text.text").to_owned())
        .collect();
    let powered = placed.symbols.iter().map(|(_, s)| s);
    let powered = powered.filter(|s| s.enumeration("definition.type").ends_with("_POWER"));
    used.extend(powered.map(|s| field_text(s, "value_field").to_owned()));
    for index in &chosen {
        inside.push(placed.symbols[*index].1.clone());
        gone.push(item_id(&placed.symbols[*index].1).to_owned());
    }
    for (index, root) in powers {
        let symbol = &placed.symbols[index].1;
        if moves(root) && !gone.contains(&item_id(symbol).to_owned()) {
            inside.push(symbol.clone());
            gone.push(item_id(symbol).to_owned());
        }
    }
    for (index, root, name, pin) in &local_powers {
        if (moves(*root) || chosen.contains(index)) && staying.contains(name) {
            crossing.entry(name.clone()).or_insert(LabelKind::Local);
            let shape = "SLSH_BIDI";
            inside.push(label(
                LabelKind::Hierarchical,
                name,
                pin.at,
                pin.away,
                shape,
            ));
        }
    }
    for item in &drawing {
        let whole = places(item)
            .first()
            .and_then(|p| contacts.group(*p))
            .is_some_and(moves);
        if !whole {
            continue;
        }
        gone.push(item_id(item).to_owned());
        let text = if label_kind(item).is_some() {
            item.text("text.text").to_owned()
        } else {
            String::new()
        };
        match label_kind(item) {
            Some(kind @ LabelKind::Hierarchical) => {
                crossing.insert(text, kind);
                inside.push(item.clone());
            }
            Some(kind @ LabelKind::Local) if staying.contains(&text) => {
                crossing.entry(text.clone()).or_insert(kind);
                let away = match item.enumeration("spin_style").as_str() {
                    "SLSS_UP" => Direction::Up,
                    "SLSS_LEFT" => Direction::Left,
                    "SLSS_BOTTOM" => Direction::Down,
                    _ => Direction::Right,
                };
                inside.push(label(
                    LabelKind::Hierarchical,
                    &text,
                    end(item, "position"),
                    away,
                    "SLSH_BIDI",
                ));
            }
            _ => inside.push(item.clone()),
        }
    }
    for group in groups.values().filter(|g| g.stays && !g.moving.is_empty()) {
        let by = |kind: NetMark| {
            group
                .names
                .iter()
                .find(|(_, k)| *k == kind)
                .map(|(n, _)| n.as_str())
        };
        let mut done = BTreeSet::new();
        let everywhere = [NetMark::Power, NetMark::Label(LabelKind::Global)];
        let everywhere = everywhere.into_iter().find_map(|k| Some((by(k)?, k)));
        let (first, pin) = &group.moving[0];
        let hierarchical = by(NetMark::Label(LabelKind::Hierarchical));
        let net = by(LOCAL).or(hierarchical);
        let own = if everywhere.is_none() && net.is_none() {
            new_name(first, pin, &mut used)
        } else {
            String::new()
        };
        for (_, pin) in &group.moving {
            if !done.insert(pin.at) {
                continue;
            }
            if let Some((net, kind)) = everywhere {
                inside.extend(connector.connect(pin, net, Some(kind))?);
            } else {
                let name = net.unwrap_or(&own);
                inside.push(label(
                    LabelKind::Hierarchical,
                    name,
                    pin.at,
                    pin.away,
                    shape_of(&pin.kind),
                ));
            }
        }
        if everywhere.is_none() {
            let kind = if by(LOCAL).is_none() && hierarchical.is_some() {
                LabelKind::Hierarchical
            } else {
                LabelKind::Local
            };
            crossing.insert(net.unwrap_or(&own).to_owned(), kind);
            if net.is_none() {
                // The wire still ends where the pin was.
                outside.push(label(
                    LabelKind::Local,
                    &own,
                    pin.at,
                    pin.away.opposite(),
                    "SLSH_BIDI",
                ));
            }
        }
    }

    let rows = crossing.len() as i64 + 1;
    let height = (rows * ROW).max(12_700_000);
    let mut pins = Vec::new();
    for (n, (net, kind)) in crossing.iter().enumerate() {
        let at = [x, y + ROW * (n as i64 + 1)];
        let place = vector_nm(at);
        outside.push(label(*kind, net, at, Direction::Left, "SLSH_BIDI"));
        pins.push(
            Message::new("schematic.types.SheetPin")
                .with("position", place.clone())
                .with("text.position", place)
                .with("text.text", net.as_str())
                .with("text.attributes.size", vector(1.27, 1.27))
                .with("text.attributes.visible", true)
                .with("shape", "SLSH_BIDI")
                .with("side", "SHS_LEFT")
                .with("spin_style", "SLSS_RIGHT"),
        );
    }
    let symbol = sheet_symbol(name, &file, [x, y], [25_400_000, height]).with_all("pins", pins);
    with_library_ids(schematic, &mut inside)?;
    for item in &mut inside {
        item.clear("id");
        if item.kind() == "SchematicSymbolInstance" {
            item.clear("path");
        }
    }
    let mut report = MovedToSheet {
        applied: false,
        sheet: None,
        items: inside.len(),
        sheet_pins: crossing.into_keys().collect(),
        changed: Vec::new(),
        not_compared: None,
    };
    if step.dry_run {
        return Ok(report);
    }
    let before = partition(schematic)?;
    let made = step.make(schematic, "Move to sheet", || on.create(&[symbol]))?;
    let made = made.into_iter().next();
    let made = made.ok_or_else(|| invalid("KiCad does not give the new sheet"))?;
    let filled = below(schematic, from, &made).and_then(|sheet| {
        let gone: Vec<_> = gone.iter().map(String::as_str).collect();
        schematic.commit("Move to sheet: contents", |_| {
            on.delete(&gone)?;
            if !outside.is_empty() {
                on.create(&outside)?;
            }
            schematic.on(&sheet).create(&inside)
        })
    });
    if let Err(e) = filled {
        return Err(without_sheet(&on, item_id(&made), e));
    }
    report.applied = true;
    report.sheet = Some(made);
    // The parts are moved: an error now would say that they are not.
    match partition(schematic) {
        Ok(after) => {
            let was = before.difference(&after).cloned().map(ChangedNet::Was);
            let is = after.difference(&before).cloned().map(ChangedNet::Is);
            report.changed = was.chain(is).collect();
        }
        Err(e) => report.not_compared = Some(e),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-TOOLS-4.8
    #[test]
    fn made_up_names_are_new_and_keep_bars() {
        let pin = |number: &str, name: &str| Pin {
            id: String::new(),
            number: number.into(),
            name: name.into(),
            kind: String::new(),
            at: [0, 0],
            away: Direction::Right,
        };
        let mut used = BTreeSet::from(["R1_2".to_owned()]);
        let mut name = |r: &str, n: &str, t: &str| new_name(r, &pin(n, t), &mut used);
        assert_eq!(name("U1", "5", "Q"), "U1_Q");
        assert_eq!(name("U1", "3", "~{Q}"), "U1_Q_N");
        assert_eq!(name("U1", "7", "D~{WR}{x}"), "U1_DWR_Nx");
        assert_eq!(name("U1", "8", "Q"), "U1_8");
        assert_eq!(name("U1", "8", "Q"), "U1_8_2");
        assert_eq!(name("U1", "A<", "A<"), "U1_A");
        assert_eq!(name("U1", "A", "A"), "U1_A_2");
        assert_eq!(name("R1", "2", "~"), "R1_2_2");
    }

    /// KT-TOOLS-4.8
    #[test]
    fn contact_goes_along_wires() {
        let points = BTreeSet::from([[0, 0], [5, 0], [10, 0], [20, 0]]);
        let contacts = Contacts::new(points, &[([0, 0], [10, 0])]);
        assert_eq!(contacts.group([0, 0]), contacts.group([5, 0]));
        assert_ne!(contacts.group([0, 0]), contacts.group([20, 0]));
        assert_eq!(contacts.group([1, 1]), None);
    }
}
