//! Nets on pins: labels, power symbols, wires and no-connect marks.

use std::collections::{BTreeMap, BTreeSet};

use super::super::geometry::point;
use super::super::proto::Message;
use super::super::schematic::orientation;
use super::super::{ApiError, LibraryType, Schematic, Sheet, vector};
use super::items::field_text;
use super::step::{load_libraries, on_document, shown};
use super::symbols::{
    Direction, Pin, Placed, move_fields, pin_nets, pins_of, reference, split_reference, template,
};
use super::{Step, invalid};

/// The kinds of labels that name a net.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LabelKind {
    /// Holds for its sheet.
    #[default]
    Local,
    /// Holds for the whole schematic.
    Global,
    /// Goes on through the pin of its name on the sheet's symbol.
    Hierarchical,
}

/// What draws a net on a pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetMark {
    /// A label.
    Label(LabelKind),
    /// The power symbol that is named like the net.
    Power,
}

impl NetMark {
    fn name(self) -> &'static str {
        match self {
            Self::Label(LabelKind::Local) => "local",
            Self::Label(LabelKind::Global) => "global",
            Self::Label(LabelKind::Hierarchical) => "hierarchical",
            Self::Power => "power",
        }
    }

    /// Whether the net it draws is the same on every sheet.
    fn is_everywhere(self) -> bool {
        matches!(self, Self::Power | Self::Label(LabelKind::Global))
    }
}

/// How nets are drawn where a connection does not say.
#[derive(Debug, Clone, Copy)]
pub struct NetStyle<'a> {
    /// The label of a net without a power symbol.
    pub label: LabelKind,
    /// The library of power symbols.
    pub power_library: &'a str,
    /// The length of a wire between the pin and what draws the net; 0 for none.
    pub stub: i64,
}

impl Default for NetStyle<'_> {
    fn default() -> Self {
        Self {
            label: LabelKind::default(),
            power_library: "power",
            stub: 0,
        }
    }
}

/// What is to be on a pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinNet<'a> {
    /// A net.
    Net {
        /// Its name.
        name: &'a str,
        /// What draws it. Without this it is a power symbol where there is one by that name, else the
        /// label of the [`NetStyle`].
        mark: Option<NetMark>,
    },
    /// The mark of a pin that is left open on purpose.
    NoConnect,
}

/// A pin of a placed symbol, whichever unit of the part it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinName<'a> {
    /// The reference or id of the part.
    pub reference: &'a str,
    /// The number of the pin.
    pub pin: &'a str,
}

/// The end of a wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireEnd<'a> {
    /// At a pin.
    Pin(PinName<'a>),
    /// At a place.
    At([i64; 2]),
}

/// What [`connect_pins`] adds.
#[derive(Debug, Clone, Default)]
pub struct Connections<'a> {
    /// Nets for pins.
    pub pins: Vec<(PinName<'a>, PinNet<'a>)>,
    /// Wires, with one bend at most.
    pub wires: Vec<[WireEnd<'a>; 2]>,
    /// The name or path of the sheet for wires between places. Without one it is the root sheet.
    pub sheet: Option<&'a str>,
    /// How the nets are drawn.
    pub style: NetStyle<'a>,
}

/// What [`connect_pins`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Connected {
    /// Whether the schematic was changed: not in a dry run, nor when all is connected already.
    pub applied: bool,
    /// The new items, junctions included.
    pub created: Vec<Message>,
    /// The pins that were on their net, such as `R1.2`.
    pub already_connected: Vec<String>,
    /// The pins that new wires run over although nothing asked to connect them.
    pub wires_over_pins: BTreeSet<String>,
}

/// Puts nets on pins: labels, power symbols and no-connect marks.
pub(super) struct Connector<'a> {
    placed: &'a Placed,
    style: NetStyle<'a>,
    /// The power symbol of each net, `None` for a net that has none.
    power: BTreeMap<String, Option<Message>>,
    pub(super) highest: BTreeMap<String, u32>,
    in_library: Option<BTreeSet<String>>,
}

impl<'a> Connector<'a> {
    pub(super) fn new(placed: &'a Placed, style: NetStyle<'a>) -> Self {
        Self {
            placed,
            style,
            power: BTreeMap::new(),
            highest: placed.highest(),
            in_library: None,
        }
    }

    /// The next free reference for a prefix such as `R`.
    pub(super) fn next(&mut self, prefix: &str) -> String {
        let highest = self.highest.entry(prefix.to_owned()).or_insert(0);
        *highest = highest.saturating_add(1);
        if prefix.starts_with('#') {
            format!("{prefix}{highest:02}")
        } else {
            format!("{prefix}{highest}")
        }
    }

    /// The power symbol of a net: one like those already placed, else the library's.
    fn power_symbol(&mut self, net: &str) -> Result<Option<Message>, ApiError> {
        if let Some(known) = self.power.get(net) {
            return Ok(known.clone());
        }
        let used = self.placed.symbols.iter().map(|s| &s.1).find(|s| {
            field_text(s, "value_field") == net
                && s.enumeration("definition.type") == "SST_GLOBAL_POWER"
                && pins_of(s).len() == 1
        });
        let symbol = if let Some(used) = used {
            let mut symbol = used.clone();
            symbol.clear("id").clear("path");
            Some(symbol)
        } else {
            if self.in_library.is_none() {
                let client = self.placed.schematic.client();
                let library = [self.style.power_library];
                load_libraries(client, LibraryType::Symbol);
                // A library that is not there has no symbols: labels are used.
                let items = client.library_items(LibraryType::Symbol, &library);
                let items = items.unwrap_or_default().into_iter();
                self.in_library = Some(items.map(|(_, name)| name).collect());
            }
            let there = self.in_library.as_ref().is_some_and(|l| l.contains(net));
            let root = self.placed.schematic.on(&self.placed.sheets[0]);
            let id = format!("{}:{net}", self.style.power_library);
            if there {
                Some(template(&root, &id, [0, 0], 0, 1)?)
            } else {
                None
            }
        };
        self.power.insert(net.to_owned(), symbol.clone());
        Ok(symbol)
    }

    /// The items that put `net` on a pin.
    pub(super) fn connect(
        &mut self,
        pin: &Pin,
        net: &str,
        mark: Option<NetMark>,
    ) -> Result<Vec<Message>, ApiError> {
        let [dx, dy] = pin.away.step();
        let stub = self.style.stub.max(0);
        let end = [pin.at[0] + dx * stub, pin.at[1] + dy * stub];
        let mut out = Vec::new();
        if stub > 0 {
            out.push(wire(pin.at, end));
        }
        let power = match mark {
            None | Some(NetMark::Power) => self.power_symbol(net)?,
            Some(NetMark::Label(_)) => None,
        };
        if let Some(mut symbol) = power {
            let old = symbol.message("position").map(point).unwrap_or_default();
            symbol
                .set("position.x_nm", end[0])
                .set("position.y_nm", end[1]);
            let turned = turned_to(&symbol, pin.away);
            symbol.set("transform.orientation", orientation(turned)?);
            symbol
                .clear("transform.mirror_x")
                .clear("transform.mirror_y");
            move_fields(&mut symbol, |[x, y]| {
                [x - old[0] + end[0], y - old[1] + end[1]]
            });
            let prefix = split_reference(reference(&symbol))
                .map_or("#PWR", |(p, _)| p)
                .to_owned();
            let next = self.next(if prefix.is_empty() { "#PWR" } else { &prefix });
            symbol.set("reference_field.text.text", next);
            out.push(symbol);
            return Ok(out);
        }
        let kind = match mark {
            Some(NetMark::Label(kind)) => kind,
            None => self.style.label,
            Some(NetMark::Power) => {
                return Err(invalid(format!(
                    "the library {} has no power symbol {net}",
                    self.style.power_library
                )));
            }
        };
        out.push(label(kind, net, end, pin.away, shape_of(&pin.kind)));
        Ok(out)
    }
}

/// The angle at which the body of a one-pin symbol lies in direction `away`.
fn turned_to(symbol: &Message, away: Direction) -> u16 {
    let mut trial = symbol.clone();
    trial
        .clear("transform.mirror_x")
        .clear("transform.mirror_y");
    let fits = |angle: &u16| {
        let mut trial = trial.clone();
        trial.set(
            "transform.orientation",
            orientation(*angle).unwrap_or("SSO_0"),
        );
        // The pin leads away from the body, so the body is on the other side.
        pins_of(&trial)
            .first()
            .is_some_and(|p| p.away.opposite() == away)
    };
    [0, 90, 180, 270].into_iter().find(fits).unwrap_or(0)
}

pub(in crate::live) fn shape_of(pin: &str) -> &'static str {
    match pin {
        "input" => "SLSH_INPUT",
        "output" => "SLSH_OUTPUT",
        "bidirectional" => "SLSH_BIDI",
        "tristate" => "SLSH_TRISTATE",
        _ => "SLSH_PASSIVE",
    }
}

fn wire(from: [i64; 2], to: [i64; 2]) -> Message {
    Message::new("schematic.types.SchematicLine")
        .with("start.x_nm", from[0])
        .with("start.y_nm", from[1])
        .with("end.x_nm", to[0])
        .with("end.y_nm", to[1])
        .with("type", "SLT_WIRE")
}

pub(in crate::live) fn label(
    kind: LabelKind,
    net: &str,
    place: [i64; 2],
    away: Direction,
    shape: &str,
) -> Message {
    let name = match kind {
        LabelKind::Local => "schematic.types.LocalLabel",
        LabelKind::Global => "schematic.types.GlobalLabel",
        LabelKind::Hierarchical => "schematic.types.HierarchicalLabel",
    };
    let spin = match away {
        Direction::Right => "SLSS_RIGHT",
        Direction::Up => "SLSS_UP",
        Direction::Left => "SLSS_LEFT",
        Direction::Down => "SLSS_BOTTOM",
    };
    let mut label = Message::new(name)
        .with("position.x_nm", place[0])
        .with("position.y_nm", place[1])
        .with("text.position.x_nm", place[0])
        .with("text.position.y_nm", place[1])
        .with("text.text", net)
        .with("text.attributes.size", vector(1.27, 1.27))
        .with("text.attributes.visible", true)
        .with("spin_style", spin);
    if label.has_field("shape") {
        label.set("shape", shape);
    }
    label
}

pub(in crate::live) fn no_connect(place: [i64; 2]) -> Message {
    Message::new("schematic.types.NoConnectMarker")
        .with("position.x_nm", place[0])
        .with("position.y_nm", place[1])
}

/// What one call puts on places and nets, so that it does not join two nets itself. A net has the kind
/// of its label with it; `None` marks a pin that is not connected.
#[derive(Default)]
pub(super) struct Wanted<'a> {
    places: BTreeMap<(usize, [i64; 2]), Want<'a>>,
    nets: BTreeMap<String, Want<'a>>,
}

pub(super) type Want<'a> = Option<(&'a str, Option<NetMark>)>;

impl<'a> Wanted<'a> {
    /// Whether this is new. The same again is not; something else is an error. `net` is the net the
    /// pin is on already, without a name of its own.
    pub(super) fn first(
        &mut self,
        what: &str,
        sheet: usize,
        pin: &Pin,
        net: Option<&str>,
        want: Want<'a>,
    ) -> Result<bool, ApiError> {
        let place = (sheet, pin.at);
        let known = self.places.get(&place);
        let known = known.or_else(|| self.nets.get(net?)).copied();
        if known.is_some_and(|known| known != want) {
            let show = |want: Want| match want {
                Some((net, Some(mark))) => format!("the {} net {net}", mark.name()),
                Some((net, None)) => format!("the net {net}"),
                None => "no net".to_owned(),
            };
            return Err(invalid(format!(
                "{what} cannot get {}: this call gives {} to what it is connected to",
                show(want),
                show(known.flatten())
            )));
        }
        self.places.insert(place, want);
        if let Some(net) = net {
            self.nets.insert(net.to_owned(), want);
        }
        Ok(known.is_none())
    }
}

/// Whether a pin on the net `now` is on the one a label on `sheet` would draw. A label that holds for
/// the whole schematic draws `net` itself. Another has the names of its sheet in front, or those of a
/// sheet further up when the net comes in through sheet pins.
fn is_on(now: &str, net: &str, sheet: &Sheet, everywhere: bool) -> bool {
    now == net
        || !everywhere
            && now
                .strip_suffix(net)
                .is_some_and(|above| above.ends_with('/') && sheet.names.starts_with(above))
}

/// Connects pins of placed symbols and draws wires, with the junctions they need.
///
/// # Errors
/// When there is no such part, pin or sheet, or a name fits several parts; when a pin is on another named
/// net, or what is asked for would join two nets; and as [`Document::commit`](super::super::Document::commit).
pub fn connect_pins(
    schematic: &Schematic,
    connections: &Connections,
    step: &Step,
) -> Result<Connected, ApiError> {
    if connections.pins.is_empty() && connections.wires.is_empty() {
        return Err(invalid("there are no connections and no wires to add"));
    }
    let placed = Placed::read(schematic.clone())?;
    let nets = pin_nets(schematic)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for net in nets.values() {
        *counts.entry(net).or_default() += 1;
    }
    let mut connector = Connector::new(&placed, connections.style);
    let mut by_sheet: BTreeMap<usize, Vec<Message>> = BTreeMap::new();
    let mut kept = Vec::new();
    let mut wanted = Wanted::default();
    // Where the call itself asks for a connection.
    let mut meant: BTreeSet<(usize, [i64; 2])> = BTreeSet::new();
    for (PinName { reference, pin }, to) in &connections.pins {
        let what = format!("{reference}.{pin}");
        let (sheet, pin) = placed.pin(reference, pin)?;
        let on = nets.get(&(placed.sheets[sheet].path.clone(), pin.id.clone()));
        let on = on.map(String::as_str).filter(|n| !n.is_empty());
        let now = on.filter(|n| {
            !n.starts_with("unconnected-") && (counts[n] > 1 || !n.starts_with("Net-("))
        });
        let items = match *to {
            PinNet::NoConnect => {
                if let Some(now) = now {
                    return Err(invalid(format!("{what} is connected to {now}")));
                }
                if !wanted.first(&what, sheet, &pin, on, None)? {
                    continue;
                }
                vec![no_connect(pin.at)]
            }
            PinNet::Net { name: net, mark } => {
                if net.trim().is_empty() {
                    return Err(invalid(format!("the net for {what} has no name")));
                }
                if let Some(now) = now.filter(|n| !n.starts_with("Net-(")) {
                    let near = is_on(now, net, &placed.sheets[sheet], false);
                    let everywhere = near
                        && match mark {
                            Some(mark) => mark.is_everywhere(),
                            None => {
                                connections.style.label == LabelKind::Global
                                    || connector.power_symbol(net)?.is_some()
                            }
                        };
                    if !near || !is_on(now, net, &placed.sheets[sheet], everywhere) {
                        return Err(invalid(format!(
                            "{what} is on {now}: delete what connects it first"
                        )));
                    }
                    kept.push(what);
                    continue;
                }
                if !wanted.first(&what, sheet, &pin, on, Some((net, mark)))? {
                    // The same place or wire: one label is enough.
                    kept.push(what);
                    continue;
                }
                connector.connect(&pin, net, mark)?
            }
        };
        meant.insert((sheet, pin.at));
        by_sheet.entry(sheet).or_default().extend(items);
    }
    let points_on = placed.sheet(connections.sheet)?;
    for ends in &connections.wires {
        let end = |end: &WireEnd| match *end {
            WireEnd::Pin(PinName { reference, pin }) => {
                let (sheet, pin) = placed.pin(reference, pin)?;
                Ok::<_, ApiError>((Some(sheet), pin.at, Some(pin.away)))
            }
            WireEnd::At(place) => Ok((None, on_document("the end of a wire", place)?, None)),
        };
        let ((sheet_a, a, away_a), (sheet_b, b, away_b)) = (end(&ends[0])?, end(&ends[1])?);
        if let (Some(a), Some(b)) = (sheet_a, sheet_b)
            && a != b
        {
            return Err(invalid(
                "a wire cannot go from one sheet to another: use a label",
            ));
        }
        let sheet = sheet_a.or(sheet_b).unwrap_or(points_on);
        if a == b {
            return Err(invalid(format!("a wire goes from {} to itself", shown(a))));
        }
        let of = |end| wanted.places.get(&(sheet, end));
        if let (Some(one), Some(other)) = (of(a), of(b))
            && one != other
        {
            return Err(invalid(format!(
                "a wire from {} to {} joins what this call puts on different nets",
                shown(a),
                shown(b)
            )));
        }
        meant.extend([(sheet, a), (sheet, b)]);
        let items = by_sheet.entry(sheet).or_default();
        if a[0] == b[0] || a[1] == b[1] {
            items.push(wire(a, b));
            continue;
        }
        // Leave the first pin, or reach the last one, along its direction.
        let level = match (away_a, away_b) {
            (Some(away), _) => away.is_level(),
            (None, Some(away)) => !away.is_level(),
            (None, None) => true,
        };
        let bend = if level { [b[0], a[1]] } else { [a[0], b[1]] };
        items.extend([wire(a, bend), wire(bend, b)]);
    }
    let mut report = Connected {
        applied: false,
        created: Vec::new(),
        already_connected: kept,
        wires_over_pins: BTreeSet::new(),
    };
    if by_sheet.values().all(Vec::is_empty) {
        return Ok(report);
    }
    report.wires_over_pins = pins_under(&placed, &by_sheet, &meant);
    for (sheet, items) in &mut by_sheet {
        let dots = junctions(&placed, *sheet, items)?;
        items.extend(dots);
    }
    report.created = step.make(schematic, "Connect pins", || {
        let mut made = Vec::new();
        for (sheet, items) in &by_sheet {
            made.extend(schematic.on(&placed.sheets[*sheet]).create(items)?);
        }
        Ok(made)
    })?;
    report.applied = !step.dry_run;
    Ok(report)
}

/// A wire's ends.
fn wire_ends(item: &Message) -> Option<([i64; 2], [i64; 2])> {
    let end = |f: &str| item.message(f).map(point).unwrap_or_default();
    (item.kind() == "SchematicLine" && item.enumeration("type") == "SLT_WIRE")
        .then(|| (end("start"), end("end")))
}

/// The pins that new wires run over although nothing asked to connect them.
fn pins_under(
    placed: &Placed,
    new: &BTreeMap<usize, Vec<Message>>,
    meant: &BTreeSet<(usize, [i64; 2])>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (sheet, symbol) in &placed.symbols {
        let wires = new.get(sheet).into_iter().flatten().filter_map(wire_ends);
        let wires: Vec<_> = wires.collect();
        if wires.is_empty() {
            continue;
        }
        for pin in pins_of(symbol) {
            if !meant.contains(&(*sheet, pin.at)) && wires.iter().any(|w| touches(*w, pin.at)) {
                out.insert(format!("{}.{}", reference(symbol), pin.number));
            }
        }
    }
    out
}

/// The junctions new wires need: where three ends meet, or an end lies on a wire.
fn junctions(placed: &Placed, sheet: usize, new: &[Message]) -> Result<Vec<Message>, ApiError> {
    let on = placed.schematic.on(&placed.sheets[sheet]);
    let mut wires: Vec<_> = on
        .items(&["KOT_SCH_LINE"])?
        .iter()
        .filter_map(wire_ends)
        .collect();
    let added: Vec<_> = new.iter().filter_map(wire_ends).collect();
    if added.is_empty() {
        return Ok(Vec::new());
    }
    wires.extend(&added);
    let there: BTreeSet<_> = on
        .items(&["KOT_SCH_JUNCTION"])?
        .iter()
        .filter_map(|j| j.message("position").map(point))
        .collect();
    let symbols = placed.symbols.iter().filter(|(s, _)| *s == sheet);
    let pins: Vec<_> = symbols
        .flat_map(|(_, s)| pins_of(s))
        .map(|p| p.at)
        .collect();
    // Any wire's end counts: a new wire may pass over the end of an old one.
    let ends: BTreeSet<_> = wires.iter().flat_map(|(a, b)| [*a, *b]).collect();
    let near_new = |p: &[i64; 2]| added.iter().any(|w| touches(*w, *p));
    let out = ends
        .into_iter()
        .filter(near_new)
        .filter(|p| !there.contains(p));
    let out = out.filter(|p| {
        let ending = wires.iter().filter(|(a, b)| a == p || b == p).count();
        let passing = wires
            .iter()
            .filter(|w| touches(**w, *p) && w.0 != *p && w.1 != *p)
            .count();
        ending + 2 * passing + pins.iter().filter(|e| *e == p).count() >= 3
    });
    Ok(out
        .map(|[x, y]| {
            Message::new("schematic.types.Junction")
                .with("position.x_nm", x)
                .with("position.y_nm", y)
        })
        .collect())
}

/// Whether a point is on a line, its ends included.
pub(in crate::live) fn touches((a, b): ([i64; 2], [i64; 2]), p: [i64; 2]) -> bool {
    let cross = i128::from(b[0] - a[0]) * i128::from(p[1] - a[1])
        - i128::from(b[1] - a[1]) * i128::from(p[0] - a[0]);
    let between = |i: usize| (a[i].min(b[i])..=a[i].max(b[i])).contains(&p[i]);
    cross == 0 && between(0) && between(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_on_a_wire() {
        assert!(touches(([0, 0], [10, 0]), [5, 0]) && touches(([0, 0], [10, 10]), [10, 10]));
        assert!(!touches(([0, 0], [10, 0]), [11, 0]) && !touches(([0, 0], [10, 0]), [5, 1]));
    }
}
