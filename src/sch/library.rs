//! Resolve symbol inheritance once per library entry. Parent definitions can
//! follow their children in the file or be shared by many placed symbols.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use super::{
    CUSTOM_PROPERTY, Diagnostic, MAX_EXPANDED_ITEMS, Node, PinProperties, common,
    custom_properties, sub_symbol_unit,
};

fn items<'a, 's>(node: &'a mut Node<'s>) -> &'a mut [Node<'s>] {
    match node {
        Node::List(list) => list,
        _ => &mut [],
    }
}

fn decode_id(node: &mut Node<'_>) {
    if let Some(id) = items(node).get_mut(1)
        && let Some(text) = id.as_str()
        && let std::borrow::Cow::Owned(name) = super::symbol_id(text)
    {
        *id = Node::Str(name.into());
    }
}

/// [`normalize_ids`] for one definition. Leaves everything else as it is.
pub(crate) fn normalize_definition(def: &mut Node<'_>) {
    if def.is("symbol") {
        decode_id(def);
        for base in items(def).iter_mut().filter(|n| n.is("extends")) {
            decode_id(base);
        }
    }
}

/// KiCad accepts both spellings of a slash in symbol IDs, even in a single file.
/// Normalize before indexing so duplicate detection and inheritance agree with lookup.
pub(crate) fn normalize_ids(root: &mut Node<'_>) {
    let is_library = root.is("kicad_symbol_lib");
    for item in items(root) {
        if is_library {
            normalize_definition(item);
        } else if item.is("lib_symbols") {
            items(item).iter_mut().for_each(normalize_definition);
        } else if item.is("symbol") {
            for field in items(item) {
                if field.is("lib_id") || field.is("lib_name") {
                    decode_id(field);
                }
            }
        }
    }
}

pub(crate) fn property_parts<'a>(p: &'a Node) -> Option<(bool, &'a str, &'a str)> {
    let private = matches!(p.arg(0), Some(Node::Atom("private")));
    let first = usize::from(private);
    Some((private, p.arg_str(first)?, p.arg_str(first + 1)?))
}

/// The fields every KiCad symbol has.
const MANDATORY_FIELDS: [&str; 5] = [
    "Reference",
    "Value",
    "Footprint",
    "Datasheet",
    "Description",
];

type Unit<'s> = (&'s Node<'s>, (u32, u32));

#[derive(Default, Clone)]
pub(super) struct SymbolDefinition<'s> {
    pub units: Rc<[Unit<'s>]>,
    pub unit_count: u32,
    pub properties: Rc<[&'s Node<'s>]>,
    pub power: Option<bool>,
    pub exclude_from_bom: bool,
    pub exclude_from_board: bool,
    pub pin_names: Option<&'s Node<'s>>,
    pub pin_numbers: Option<&'s Node<'s>>,
    pub pin_maps: Rc<HashMap<&'s str, &'s Node<'s>>>,
    pub associations: Option<&'s Node<'s>>,
    /// Custom properties of the symbol, or without any those of its parent.
    pub custom: Rc<BTreeMap<String, String>>,
    pub pin_custom: Rc<PinProperties>,
}

impl<'s> SymbolDefinition<'s> {
    /// The definition of `node` on top of `parent`. Without `merge` its own fields replace all
    /// inherited ones.
    fn derive(node: &'s Node<'s>, parent: Option<&Self>, standalone: bool, merge: bool) -> Self {
        let mut def = parent.cloned().unwrap_or_default();
        let custom = custom_properties(node);
        if !custom.is_empty() {
            def.custom = Rc::new(custom);
        }
        if parent.is_none() {
            let name = node.arg_str(0).unwrap_or("");
            let item = name.rsplit_once(':').map_or(name, |(_, s)| s);
            // Unit/style zero means common to all units/styles.
            def.units = std::iter::once((node, (0, 0)))
                .chain(node.children("symbol").map(|u| {
                    let n = common::unescape_text(u.arg_str(0).unwrap_or(""));
                    (u, sub_symbol_unit(&n, item))
                }))
                .collect();
            let pins = def.units.iter().flat_map(|(u, _)| u.children("pin"));
            let pins = pins.filter(|p| p.child(CUSTOM_PROPERTY).is_some());
            let pins =
                pins.filter_map(|p| Some((p.value("number")?.to_owned(), custom_properties(p))));
            def.pin_custom = Rc::new(pins.collect());
            def.unit_count = def
                .units
                .iter()
                .map(|(_, (u, _))| *u)
                .max()
                .unwrap_or(0)
                .max(1);
        }
        // KiCad starts from a copy of the root symbol: the power kind, the
        // exclusion flags and the pin text settings are the root's, whatever a derived
        // symbol states.
        if parent.is_none() {
            def.power = node
                .child("power")
                .map(|p| p.arg_str(0) == Some("local"))
                .or_else(|| node.has_atom("power").then_some(false));
            def.exclude_from_bom = node.child("in_bom").is_some() && !node.flag("in_bom");
            def.exclude_from_board = node.child("on_board").is_some() && !node.flag("on_board");
            def.pin_names = node.child("pin_names");
            def.pin_numbers = node.child("pin_numbers");
        }
        // Pin maps and associated footprints inherit as one bundle: a symbol that defines
        // either has its own bundle, else it takes its parent's whole bundle.
        let maps = node
            .child("pin_maps")
            .filter(|m| m.items().iter().any(|i| i.is("pin_map")));
        let associations = node
            .child("associated_footprints")
            .filter(|a| a.items().iter().skip(1).any(|i| matches!(i, Node::List(_))));
        if parent.is_none() || maps.is_some() || associations.is_some() {
            def.associations = associations;
            let mut own = HashMap::new();
            for map in maps
                .into_iter()
                .flat_map(|m| m.items().iter().rev().filter(|m| m.is("pin_map")))
            {
                if let Some(id) = map.arg_str(0) {
                    own.insert(id, map);
                }
            }
            def.pin_maps = Rc::new(own);
        }
        // Derived properties come first. Preserve their order; a derived field replaces the
        // inherited one of its name, except that an empty mandatory field (KiCad writes them
        // all, usually empty) lets the inherited value show through.
        // Placed symbols already carry their own fields. Only an independent
        // symbol library needs a merged list for every derived symbol.
        if standalone && node.child("property").is_some() {
            if !merge {
                def.properties = Rc::default();
            }
            let inherited: HashSet<&str> = def
                .properties
                .iter()
                .filter_map(|&p| Some(property_parts(p)?.1))
                .collect();
            let mut seen = HashSet::new();
            def.properties = node
                .children("property")
                .filter(|&p| {
                    property_parts(p).is_none_or(|(_, k, v)| {
                        !(v.is_empty() && MANDATORY_FIELDS.contains(&k) && inherited.contains(k))
                    })
                })
                .chain(def.properties.iter().copied())
                .filter(|&p| property_parts(p).is_some_and(|(_, k, _)| seen.insert(k)))
                .collect();
        }
        def
    }
}

#[derive(Default)]
pub(super) struct SymbolLibrary<'s> {
    pub names: Vec<&'s str>,
    standalone: bool,
    nodes: HashMap<&'s str, &'s Node<'s>>,
    resolved: HashMap<&'s str, Rc<SymbolDefinition<'s>>>,
    /// Fields in the merged lists of derived symbols, against [`MAX_EXPANDED_ITEMS`].
    merged: usize,
    /// Derived symbols whose inherited fields were left out by that limit.
    pub unmerged: usize,
}

impl<'s> SymbolLibrary<'s> {
    pub fn index(root: Option<&'s Node<'s>>, diagnostics: &mut Vec<Diagnostic>) -> Self {
        let mut lib = Self {
            standalone: root.is_some_and(|r| r.is("kicad_symbol_lib")),
            ..Self::default()
        };
        for symbol in root.into_iter().flat_map(|r| r.children("symbol")) {
            let Some(name) = symbol.arg_str(0) else {
                continue;
            };
            if lib.nodes.insert(name, symbol).is_none() {
                if lib.standalone {
                    lib.names.push(name);
                }
            } else {
                diagnostics.push(
                    Diagnostic::warning(
                        "kicad.sch.duplicate-lib-symbol",
                        format!("duplicate library symbol {name}, using the last definition"),
                    )
                    .about(name),
                );
            }
        }
        lib
    }

    pub fn node(&self, name: &str) -> Option<&'s Node<'s>> {
        self.nodes.get(name).copied()
    }

    /// The definition of `name` without what it inherits.
    pub fn own(&self, name: &str) -> Option<SymbolDefinition<'s>> {
        let node = self.nodes.get(name)?;
        Some(SymbolDefinition::derive(node, None, self.standalone, true))
    }

    pub fn resolve(
        &mut self,
        name: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Rc<SymbolDefinition<'s>>> {
        if let Some(def) = self.resolved.get(name) {
            return Some(def.clone());
        }
        let (&id, &symbol) = self.nodes.get_key_value(name)?;
        if symbol.child("extends").is_none() {
            let def = Rc::new(SymbolDefinition::derive(
                symbol,
                None,
                self.standalone,
                true,
            ));
            self.resolved.insert(id, def.clone());
            return Some(def);
        }
        let (mut key, mut node) = (id, symbol);
        let mut chain = Vec::new();
        let mut visited = HashMap::new();
        // Walk iteratively to the first known ancestor. Invalid cycles use each
        // participant's own definition, never an arbitrary neighbour's pins.
        let mut parent = loop {
            if let Some(def) = self.resolved.get(key) {
                break Some(def.clone());
            }
            if let Some(start) = visited.insert(key, chain.len()) {
                diagnostics.push(
                    Diagnostic::warning(
                        "kicad.sch.inheritance-cycle",
                        format!("cyclic symbol inheritance at {key}"),
                    )
                    .about(key),
                );
                for (id, symbol) in chain.drain(start..) {
                    self.resolved.insert(
                        id,
                        Rc::new(SymbolDefinition::derive(
                            symbol,
                            None,
                            self.standalone,
                            true,
                        )),
                    );
                }
                break self.resolved.get(key).cloned();
            }
            chain.push((key, node));
            let Some(base) = node.value("extends") else {
                break None;
            };
            let next = self.nodes.get_key_value(base).or_else(|| {
                // Embedded symbol IDs may be qualified while extends names
                // just the item in that same library.
                let (library, _) = key.split_once(':')?;
                self.nodes
                    .get_key_value(format!("{library}:{base}").as_str())
            });
            let Some((&id, &symbol)) = next else {
                diagnostics.push(
                    Diagnostic::warning(
                        "kicad.sch.missing-parent",
                        format!("symbol {key} extends missing library symbol {base}"),
                    )
                    .about(key),
                );
                break None;
            };
            (key, node) = (id, symbol);
        };
        for (id, symbol) in chain.into_iter().rev() {
            // Each member of a chain lists the fields of all those before it.
            let own = self.standalone && symbol.child("property").is_some();
            let merge = self.merged < MAX_EXPANDED_ITEMS;
            let def = Rc::new(SymbolDefinition::derive(
                symbol,
                parent.as_deref(),
                self.standalone,
                merge,
            ));
            if own && parent.is_some() {
                self.merged += def.properties.len();
                self.unmerged += usize::from(!merge);
            }
            self.resolved.insert(id, def.clone());
            parent = Some(def);
        }
        parent
    }
}
