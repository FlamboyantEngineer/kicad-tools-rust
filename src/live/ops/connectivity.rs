//! Which pads copper joins.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::super::proto::Message;
use super::super::{ApiError, Board, item_id};
use super::items::{check_nets, net_filter, net_of, parts, reference};

/// A net whose pads copper does not join yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenNet {
    /// Its name.
    pub net: String,
    /// The pads of each part that copper joins, such as `R1.2`. There are two or more.
    pub parts: Vec<BTreeSet<String>>,
}

/// The way from one pad of a net along all that joins it.
struct Walk<'a> {
    net: &'a str,
    /// Pads no part has yet, with their names.
    left: BTreeMap<&'a str, &'a str>,
    seen: BTreeSet<String>,
    /// What was found last, to ask about next.
    front: Vec<String>,
    parts: Vec<BTreeSet<String>>,
}

impl<'a> Walk<'a> {
    fn new(net: &'a str, pads: &'a [(String, String)]) -> Self {
        let mut walk = Self {
            net,
            left: pads.iter().map(|(i, n)| (&**i, &**n)).collect(),
            seen: BTreeSet::new(),
            front: Vec::new(),
            parts: Vec::new(),
        };
        walk.go_on();
        walk
    }

    /// Starts the next part when the last one is whole.
    fn go_on(&mut self) {
        if self.front.is_empty()
            && let Some((id, name)) = self.left.pop_first()
        {
            self.seen.insert(id.to_owned());
            self.front.push(id.to_owned());
            self.parts.push(BTreeSet::from([name.to_owned()]));
        }
    }

    fn found(&mut self, items: &[&Message]) {
        let new = items.iter().map(|i| item_id(i).to_owned());
        self.front = new.filter(|i| self.seen.insert(i.clone())).collect();
        let pads = self.front.iter().filter_map(|i| self.left.remove(&**i));
        if let Some(part) = self.parts.last_mut() {
            part.extend(pads.map(str::to_owned));
        }
        self.go_on();
    }
}

/// The nets whose pads copper does not join, as KiCad's own connectivity has it. Zones count as last filled.
/// `nets` are names or patterns; without any it is all of them.
///
/// # Errors
/// When there is no net of a name, and as [`Client::call`](super::super::Client::call).
pub fn connectivity(board: &Board, nets: &[&str]) -> Result<Vec<OpenNet>, ApiError> {
    check_nets(board, nets)?;
    let wanted = net_filter(nets);
    let mut pads: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (_, footprint) in board.footprints()? {
        for pad in parts(&footprint, "Pad") {
            let net = net_of(&pad);
            if !net.is_empty() && wanted(net) {
                let name = format!("{}.{}", reference(&footprint), pad.text("number"));
                let of_net = pads.entry(net.to_owned()).or_default();
                of_net.push((item_id(&pad).to_owned(), name));
            }
        }
    }
    let several = pads.iter().filter(|(_, pads)| pads.len() > 1);
    let mut walks: Vec<_> = several.map(|(net, pads)| Walk::new(net, pads)).collect();
    // KiCad gives the neighbours without saying whose they are, so one question has one part of each net.
    // Where the answer does not tell the nets apart, the question is split.
    let mut open: VecDeque<Vec<&mut Walk>> = VecDeque::from([walks.iter_mut().collect()]);
    while let Some(mut group) = open.pop_front() {
        group.retain(|w| !w.front.is_empty());
        if group.is_empty() {
            continue;
        }
        let ids = group
            .iter()
            .flat_map(|w| w.front.iter().map(String::as_str));
        let found = board.connected(&ids.collect::<Vec<_>>(), &[])?;
        if let [walk] = &mut group[..] {
            walk.found(&found.iter().collect::<Vec<_>>());
            open.push_back(group);
            continue;
        }
        let mut by_net: BTreeMap<&str, Vec<&Message>> = BTreeMap::new();
        for item in &found {
            by_net.entry(net_of(item)).or_default().push(item);
        }
        let known = group.iter().filter(|w| by_net.contains_key(w.net)).count();
        if known < by_net.len() {
            let other = group.split_off(group.len() / 2);
            open.extend([group, other]);
            continue;
        }
        for walk in &mut group {
            walk.found(by_net.get(walk.net).map_or(&[], Vec::as_slice));
        }
        open.push_back(group);
    }
    let open = walks.into_iter().filter(|w| w.parts.len() > 1);
    Ok(open
        .map(|w| OpenNet {
            net: w.net.to_owned(),
            parts: w.parts,
        })
        .collect())
}
