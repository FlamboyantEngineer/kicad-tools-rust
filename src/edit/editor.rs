//! The text of a board, for changing it in place.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;

use ecad_edit::{Change, Snapshot};
use ecad_model::Diagnostic;
use ecad_model::geometry::{Coord, Point, Shape};
use ecad_model::layer::{Layer, LayerSpan};

use super::footprint;
use super::via::NewVia;
use super::{Changed, EditError, downwards};
use crate::Error;
use crate::common::{self, LayerMap};
use crate::pcb::{FIRST_NEW_OVERBARS, ViaDefaults, file_version, item_is_locked, layer_table};
use crate::sexpr::{Node, ParseError, RootLists, root_lists};
use crate::write::patch::{Edits, line_after, with_line};
use crate::write::{mm, quote, xy};

/// Diagnostic code for zones whose fills are those from before the change.
pub(crate) const NOT_FILLED: &str = "kicad.edit.zones-not-filled";

/// The first file version with `uuid` in place of `tstamp`.
const UUIDS: u64 = 20_231_212;
/// The last file version of KiCad 5, which has no curved tracks.
const KICAD_5: u64 = 20_171_130;

/// The farthest place of KiCad's boards, in nanometres.
const FARTHEST: Coord = 2_147_483_637;

/// What follows the items of a board in its file.
const TRAILERS: [&str; 4] = ["group", "generated", "embedded_fonts", "embedded_files"];

/// The lists directly in the list at `range`, with their places in the whole text.
pub(super) fn inside<'t>(text: &'t str, range: &Range<usize>) -> Result<RootLists<'t>, ParseError> {
    let mut found = root_lists(&text[range.clone()])?;
    for (r, _) in found.lists.iter_mut().chain(&mut found.atoms) {
        *r = r.start + range.start..r.end + range.start;
    }
    found.end += range.start;
    Ok(found)
}

pub(super) fn check_root(root: &RootLists<'_>, expected: &'static str) -> Result<(), EditError> {
    let head = root.atoms.first().and_then(|(_, n)| n.as_str());
    if head != Some(expected) {
        return Err(EditError::Read(Error::NotKicad {
            expected,
            found: head.unwrap_or_default().to_owned(),
        }));
    }
    Ok(())
}

/// The document with only the lists called one of `heads`.
pub(super) fn header<'t>(root: &RootLists<'t>, heads: &[&str]) -> Node<'t> {
    let keyword = root.atoms.first().map(|(_, n)| n.clone());
    let lists = root.lists.iter().map(|(_, n)| n);
    let lists = lists.filter(|n| n.head().is_some_and(|h| heads.contains(&h)));
    Node::List(keyword.into_iter().chain(lists.cloned()).collect())
}

pub(super) struct Editor<'t> {
    text: &'t str,
    root: RootLists<'t>,
    version: u64,
    /// The file's name of each copper layer.
    layers: Vec<(Layer, String)>,
    /// The `(net …)` of each net, by the name that the reader gives it.
    nets: HashMap<String, String>,
    /// Whether nets have numbers.
    numbered: bool,
    /// Every id in the file.
    ids: HashSet<String>,
}

/// What one change does to the text.
enum Step {
    Add(String),
    Remove,
    Move,
}

impl<'t> Editor<'t> {
    pub(super) fn new(text: &'t str) -> Result<Self, EditError> {
        let root = root_lists(text)?;
        check_root(&root, "kicad_pcb")?;
        let header = header(&root, &["version", "layers"]);
        let version = file_version(&header);
        let (map, _) = layer_table(&header, version);
        let mut out = Self {
            text,
            version,
            layers: names(&map),
            nets: HashMap::new(),
            numbered: root.lists.iter().any(|(_, n)| is_numbered(n)),
            ids: HashSet::new(),
            root,
        };
        out.index();
        Ok(out)
    }

    /// Collects the nets and ids of all items.
    fn index(&mut self) {
        // Of two nets with one name the first in the file counts: it is looked at last.
        let mut open: Vec<&Node<'t>> = self.root.lists.iter().map(|(_, n)| n).collect();
        let mut nets = Vec::new();
        while let Some(node) = open.pop() {
            if node.is("uuid") || node.is("tstamp") {
                self.ids.extend(node.arg_str(0).map(str::to_owned));
            } else if node.is("net") {
                nets.push(node);
            } else {
                open.extend(node.lists());
            }
        }
        for net in nets {
            let (raw, spelled) = match (net.arg(0), net.arg_str(1)) {
                (Some(Node::Atom(number)), Some(raw)) => (raw, (*number).to_owned()),
                (Some(Node::Str(raw)), None) => (&**raw, quote(raw)),
                _ => continue,
            };
            // As the reader names them.
            let name = if self.version < FIRST_NEW_OVERBARS {
                common::unescape_text(&common::convert_overbars(raw))
            } else {
                common::unescape_text(raw)
            };
            self.nets.insert(name, format!("(net {spelled})"));
        }
    }

    /// The items called one of `heads` with an id, by it.
    fn items(&self, heads: &[&str]) -> HashMap<&str, usize> {
        let lists = self.root.lists.iter().enumerate();
        let items = lists.filter(|(_, (_, n))| n.head().is_some_and(|h| heads.contains(&h)));
        items
            .filter_map(|(i, (_, n))| Some((id_of(n)?, i)))
            .collect()
    }

    fn net(&self, name: Option<&str>) -> Result<String, String> {
        match name {
            None if self.numbered => Ok(" (net 0)".to_owned()),
            None => Ok(String::new()),
            Some(name) => match self.nets.get(name) {
                Some(net) => Ok(format!(" {net}")),
                None => Err(format!("the board has no net {name}")),
            },
        }
    }

    fn layer(&self, layer: Layer) -> Result<String, String> {
        let found = self.layers.iter().find(|(l, _)| *l == layer);
        found
            .map(|(_, name)| quote(name))
            .ok_or_else(|| format!("{} is no copper layer of the board", layer.key()))
    }

    /// The text of a track or an arc, without its id.
    fn track(
        &self,
        layer: Layer,
        width: Coord,
        shape: &Shape,
        net: Option<&str>,
    ) -> Result<String, String> {
        let ends = shape.start_mid_end().ok_or("a track is a line or an arc")?;
        in_range(&ends)?;
        let [start, mid, end] = ends.map(xy);
        let (head, mid) = if matches!(shape, Shape::Arc { .. }) {
            if self.version <= KICAD_5 {
                return Err("KiCad 5 has no curved tracks".to_owned());
            }
            if start == end || start == mid || mid == end {
                return Err("the arc is too short for a file".to_owned());
            }
            ("arc", format!(" (mid {mid})"))
        } else {
            ("segment", String::new())
        };
        Ok(format!(
            "({head} (start {start}){mid} (end {end}) (width {}) (layer {}){}",
            mm(width),
            self.layer(layer)?,
            self.net(net)?
        ))
    }

    /// The text of a via, without its id.
    fn via(&self, at: Point, via: NewVia<'_>, net: Option<&str>) -> Result<String, String> {
        in_range(&[at])?;
        let NewVia {
            diameter,
            drill,
            span,
            ..
        } = via;
        // Every version reads a buried via that is called blind.
        let kind = if span == LayerSpan::THROUGH {
            ""
        } else {
            " blind"
        };
        Ok(format!(
            "(via{kind} (at {}) (size {}) (drill {}) (layers {} {}){}{}",
            xy(at),
            mm(diameter),
            mm(drill),
            self.layer(span.from)?,
            self.layer(span.to)?,
            via.members(self.version, self.via_defaults(), &self.layers),
            self.net(net)?
        ))
    }

    fn via_defaults(&self) -> ViaDefaults {
        let setup = self.root.lists.iter().find(|(_, n)| n.is("setup"));
        ViaDefaults::of(setup.map(|(_, setup)| setup))
    }

    /// What a change does, or why it cannot be made. The reason names the item.
    fn step(&self, change: &Change, on: &Snapshot, places: &Places<'_>) -> Result<Step, String> {
        let about = |what: &str, net: Option<&str>, at: Option<Point>, why: &str| {
            let net = net.map(|n| format!(" of {n}")).unwrap_or_default();
            let at = at.map(|p| format!(" at ({}, {})", mm(p.x), mm(-p.y)));
            format!("the {what}{net}{}: {why}", at.unwrap_or_default())
        };
        let there = |found: Option<&usize>| -> Result<&(Range<usize>, Node<'t>), String> {
            let item = found.and_then(|i| self.root.lists.get(*i));
            let item = item.ok_or("it is not in the file")?;
            if item_is_locked(&item.1) {
                return Err("it is locked".to_owned());
            }
            Ok(item)
        };
        match change {
            Change::AddTrack {
                layer,
                width,
                shape,
                net,
            } => {
                let start = shape.start_mid_end().map(|[start, ..]| start);
                let track = self.track(*layer, *width, shape, net.as_deref());
                track
                    .map(Step::Add)
                    .map_err(|e| about("track", net.as_deref(), start, &e))
            }
            Change::AddVia {
                position,
                diameter,
                drill,
                span,
                net,
                finish,
            } => {
                let via = NewVia {
                    diameter: *diameter,
                    drill: *drill,
                    span: downwards(*span),
                    finish: finish.as_ref(),
                };
                let via = self.via(*position, via, net.as_deref());
                via.map(Step::Add)
                    .map_err(|e| about("via", net.as_deref(), Some(*position), &e))
            }
            Change::RemoveTrack { id } => match there(places.tracks.get(id.as_str())) {
                Ok(_) => Ok(Step::Remove),
                Err(e) => Err(about(&format!("track {id}"), None, None, &e)),
            },
            Change::RemoveVia { id } => match there(places.vias.get(id.as_str())) {
                Ok(_) => Ok(Step::Remove),
                Err(e) => Err(about(&format!("via {id}"), None, None, &e)),
            },
            Change::MoveComponent {
                id,
                position,
                rotation,
            } => {
                let moved = there(places.parts.get(id.as_str()));
                let moved = moved.and_then(|(range, _)| {
                    in_range(&[*position])?;
                    let edits = &mut Edits::default();
                    let to = (*position, *rotation);
                    footprint::place(self.text, range, self.version, to, edits)
                });
                moved.map(|()| Step::Move).map_err(|e| {
                    let ids = on.ids.components.iter();
                    let mut parts = ids.zip(&on.board.components);
                    let part = parts.find(|(i, _)| i.as_ref() == Some(id));
                    let name = part.map(|(_, part)| part.designator.as_str());
                    let name = name.filter(|name| !name.is_empty());
                    format!("{}: {e}", name.unwrap_or(id))
                })
            }
        }
    }

    fn places(&self) -> Places<'_> {
        Places {
            parts: self.items(&["footprint", "module"]),
            tracks: self.items(&["segment", "arc"]),
            vias: self.items(&["via"]),
        }
    }

    /// The changes that cannot be made in this file, by their places in the list, and why.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn refused(&self, on: &Snapshot, changes: &[Change]) -> Vec<(usize, String)> {
        let places = self.places();
        let steps = changes.iter().map(|c| self.step(c, on, &places));
        steps
            .enumerate()
            .filter_map(|(i, step)| Some((i, step.err()?)))
            .collect()
    }

    /// The text with `changes` made, which are for the board `on`.
    pub(super) fn change(&self, on: &Snapshot, changes: &[Change]) -> Result<Changed, EditError> {
        on.check(changes)?;
        let places = self.places();
        let (mut refused, mut new) = (Vec::new(), Vec::new());
        let mut gone: HashMap<&str, usize> = HashMap::new();
        // The last of several moves of a part counts.
        let mut moves = BTreeMap::new();
        for (at, change) in changes.iter().enumerate() {
            let step = match self.step(change, on, &places) {
                Ok(step) => step,
                Err(why) => {
                    refused.push((at, why));
                    continue;
                }
            };
            if let Step::Add(item) = step {
                new.push(item);
            }
            match change {
                Change::RemoveTrack { id } => {
                    gone.extend(places.tracks.get_key_value(id.as_str()));
                }
                Change::RemoveVia { id } => gone.extend(places.vias.get_key_value(id.as_str())),
                Change::MoveComponent {
                    id,
                    position,
                    rotation,
                } => {
                    if let Some(index) = places.parts.get(id.as_str()) {
                        moves.insert(*index, (at, (*position, *rotation)));
                    }
                }
                Change::AddTrack { .. } | Change::AddVia { .. } => {}
            }
        }
        if !refused.is_empty() {
            return Err(EditError::Refused(refused));
        }

        let mut edits = Edits::default();
        for (index, (at, to)) in moves {
            if let Some((range, _)) = self.root.lists.get(index) {
                footprint::place(self.text, range, self.version, to, &mut edits)
                    .map_err(|why| EditError::Refused(vec![(at, why)]))?;
            }
        }
        let ids = gone.keys().map(|id| (*id).to_owned());
        self.leave_groups(ids.collect(), &mut edits)?;
        for (range, _) in gone.values().filter_map(|i| self.root.lists.get(*i)) {
            edits.put(&with_line(self.text, range), String::new())?;
        }
        let mut added = Vec::new();
        let mut hasher = DefaultHasher::new();
        self.text.hash(&mut hasher);
        let seed = hasher.finish();
        let at = self.end_of_items();
        let mut lines = String::new();
        for item in new {
            let id = self.new_id(seed, &item, added.len());
            let id_text = if self.with_uuids() {
                format!("(uuid {})", quote(&id))
            } else {
                format!("(tstamp {id})")
            };
            lines.push_str(&line_after(self.text, at, &format!("{item} {id_text})")));
            added.push(id);
        }
        if !lines.is_empty() {
            edits.put(&(at..at), lines)?;
        }

        let mut diagnostics = Vec::new();
        let pours = on.board.zones.iter().filter(|z| z.keepout.is_none());
        let pours = u32::try_from(pours.count()).unwrap_or(u32::MAX);
        if pours > 0 && !changes.is_empty() {
            let message = "Zones are filled as before: fill them again in KiCad.";
            diagnostics.push(Diagnostic::warning(NOT_FILLED, message).times(pours));
        }
        Ok(Changed {
            text: edits.apply(self.text),
            added,
            diagnostics,
        })
    }

    /// Takes items out of the groups and tuning patterns that hold them. A group goes with its last member.
    fn leave_groups(&self, mut gone: HashSet<String>, edits: &mut Edits) -> Result<(), EditError> {
        if gone.is_empty() {
            return Ok(());
        }
        let mut groups = Vec::new();
        for (range, node) in &self.root.lists {
            if !(node.is("group") || node.is("generated")) {
                continue;
            }
            let lists = inside(self.text, range)?.lists;
            if let Some((members, _)) = lists.into_iter().find(|(_, n)| n.is("members")) {
                let mut members = inside(self.text, &members)?.atoms;
                members.remove(0);
                groups.push((range, node, members));
            }
        }
        let is_gone =
            |gone: &HashSet<String>, n: &Node<'_>| n.as_str().is_some_and(|id| gone.contains(id));
        // A group that ends can be the last member of another one.
        loop {
            let ends = groups.iter().position(|(_, _, members)| {
                !members.is_empty() && members.iter().all(|(_, n)| is_gone(&gone, n))
            });
            let Some(ends) = ends else { break };
            let (range, node, _) = groups.remove(ends);
            let id = id_of(node).or_else(|| node.value("id"));
            gone.extend(id.map(str::to_owned));
            edits.put(&with_line(self.text, range), String::new())?;
        }
        for (_, _, members) in groups {
            for (range, _) in members.iter().filter(|(_, n)| is_gone(&gone, n)) {
                let blank = self.text[..range.start].trim_end().len();
                edits.put(&(blank..range.end), String::new())?;
            }
        }
        Ok(())
    }

    /// Where new items go: after the last track or via, else after the last item.
    fn end_of_items(&self) -> usize {
        let last = |is: &dyn Fn(&Node<'_>) -> bool| {
            let mut lists = self.root.lists.iter().rev();
            lists.find(|(_, n)| is(n)).map(|(range, _)| range.end)
        };
        let copper = |n: &Node<'_>| ["segment", "arc", "via"].iter().any(|h| n.is(h));
        let item = |n: &Node<'_>| !TRAILERS.iter().any(|h| n.is(h));
        last(&copper)
            .or_else(|| last(&item))
            .unwrap_or(self.root.end)
    }

    fn with_uuids(&self) -> bool {
        let mut ids = self.root.lists.iter().filter_map(|(_, n)| {
            let uuid = n.child("uuid").map(|_| true);
            uuid.or_else(|| n.child("tstamp").map(|_| false))
        });
        ids.next().unwrap_or(self.version >= UUIDS)
    }

    fn new_id(&self, seed: u64, item: &str, index: usize) -> String {
        new_id(seed, item, index, |id| self.ids.contains(id))
    }
}

/// An id that nothing in the file has. `seed` stands for the text. The same change of the same text gets the same one.
pub(super) fn new_id(seed: u64, item: &str, index: usize, taken: impl Fn(&str) -> bool) -> String {
    for attempt in 0_u32.. {
        let half = |part: u8| {
            let mut hasher = DefaultHasher::new();
            (seed, item, index, attempt, part).hash(&mut hasher);
            hasher.finish()
        };
        let (a, b) = (half(0), half(1));
        // Version 8 is for ids that a program makes in its own way.
        let id = format!(
            "{:08x}-{:04x}-8{:03x}-{:04x}-{:012x}",
            a >> 32,
            (a >> 16) & 0xffff,
            a & 0xfff,
            (b >> 48) & 0x3fff | 0x8000,
            b & 0xffff_ffff_ffff
        );
        if !taken(&id) {
            return id;
        }
    }
    String::new()
}

/// The places of the items with an id among the lists of the file.
struct Places<'e> {
    parts: HashMap<&'e str, usize>,
    tracks: HashMap<&'e str, usize>,
    vias: HashMap<&'e str, usize>,
}

fn id_of<'n>(item: &'n Node<'_>) -> Option<&'n str> {
    item.value("uuid").or_else(|| item.value("tstamp"))
}

/// Whether an entry of the net table numbers its net.
fn is_numbered(n: &Node<'_>) -> bool {
    n.is("net") && n.arg_str(1).is_some() && matches!(n.arg(0), Some(Node::Atom(_)))
}

/// The names of a file for its copper layers.
fn names(map: &LayerMap) -> Vec<(Layer, String)> {
    let inner = (1..map.copper_count.saturating_sub(1)).map(Layer::Copper);
    let all = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].into_iter();
    all.chain(inner)
        .map(|layer| {
            let own = map.aliases.iter().find(|(_, l)| *l == layer);
            let name = own.map_or_else(|| common::layer_name(layer), |(name, _)| name.clone());
            (layer, name)
        })
        .collect()
}

pub(super) fn in_range(places: &[Point]) -> Result<(), String> {
    let far = |p: &Point| p.x.abs().max(p.y.abs()) > FARTHEST;
    if places.iter().any(far) {
        return Err("a place is more than 2.1 m from the origin".to_owned());
    }
    Ok(())
}
