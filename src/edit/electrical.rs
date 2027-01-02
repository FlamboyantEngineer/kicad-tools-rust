//! Electrical properties of the parts, pins and nets in schematics and symbol libraries.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;

use ecad_model::Diagnostic;
use ecad_model::electrical::{Meta, Property, Value};

use super::EditError;
use super::editor::{check_root, header, inside};
use super::fields::{Sheet, designator};
use crate::sch::{
    EVIDENCE, custom_properties, expand_stacked_pin_number, file_version, own_definition,
    pin_sides, sub_symbol_unit, symbol_id,
};
use crate::sexpr::{Node, RootLists, root_lists};
use crate::write::patch::{Edits, line_after, renamed, with_custom_properties};
use crate::write::{CUSTOM_PIN_PROPERTIES, quote};

/// The first version in which labels and placed symbols have custom properties.
const CUSTOM_PROPERTIES: u32 = 20_260_830;

/// Diagnostic code for a part that got a library symbol of its own in the schematic.
const OWN_SYMBOL: &str = "kicad.edit.own-symbol";
/// Diagnostic code for parts that keep their own values when those of their library symbol change.
const OWN_VALUES: &str = "kicad.edit.own-values-stay";

/// The one object that a property is on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PropertyOwner {
    /// A symbol of a library, as a default for its parts. KiCad 11.0.0-rc1 does not open a file with properties there, so
    /// a change of it is refused.
    LibrarySymbol {
        /// The name of the symbol. In a schematic it has its library before it, such as `Device:R`.
        symbol: String,
    },
    /// A pin of a library symbol, in a library or in the copy that a schematic has. It is the default for all parts.
    LibraryPin {
        /// The name of the symbol, as for [`PropertyOwner::LibrarySymbol`].
        symbol: String,
        /// The number of the pin.
        pin: String,
    },
    /// A placed symbol.
    Symbol {
        /// Its designator, or its unique id. A part with several units on the sheet needs the id.
        symbol: String,
    },
    /// A pin of a placed symbol.
    Pin {
        /// The designator of the part, or the unique id of the symbol.
        symbol: String,
        /// The number of the pin, or one of those of a stacked pin.
        pin: String,
    },
    /// A label, a directive or a pin of a sheet, for the net it is on.
    Label {
        /// Its unique id.
        id: String,
    },
}

impl std::fmt::Display for PropertyOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LibrarySymbol { symbol } => write!(f, "the library symbol {symbol}"),
            Self::LibraryPin { symbol, pin } => {
                write!(f, "pin {pin} of the library symbol {symbol}")
            }
            Self::Symbol { symbol } => f.write_str(symbol),
            Self::Pin { symbol, pin } => write!(f, "{symbol} pin {pin}"),
            Self::Label { id } => write!(f, "the label {id}"),
        }
    }
}

/// A new value for one property of one object.
#[derive(Debug, Clone, PartialEq)]
pub struct ElectricalChange {
    /// The object.
    pub owner: PropertyOwner,
    /// The property.
    pub property: Property,
    /// The new value. `None` takes the property off this object, with its evidence, so that a weaker one counts again.
    pub value: Option<Value>,
    /// The evidence for the value. `None` leaves none, since what is there is about the value before.
    pub meta: Option<Meta>,
    /// The text that was there when the change was planned, empty for none. For a pin that states none itself this is that of
    /// its library pin. With another text the value was changed meanwhile and stays. `None` changes it in any case.
    pub was: Option<String>,
}

/// Why a value stays as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ElectricalConflict {
    /// There is no such object.
    NoOwner,
    /// Several have this name; holds their unique ids.
    SeveralOwners(Vec<String>),
    /// It has another text by now, or none.
    Changed {
        /// The text.
        now: Option<String>,
    },
}

impl std::fmt::Display for ElectricalConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoOwner => f.write_str("there is no such object"),
            Self::SeveralOwners(ids) => write!(f, "several have this name: {}", ids.join(", ")),
            Self::Changed { now: Some(now) } => write!(f, "it was changed meanwhile to {now}"),
            Self::Changed { now: None } => f.write_str("it was removed meanwhile"),
        }
    }
}

/// A file with changed properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct ElectricalChanged {
    /// The text of the file.
    pub text: String,
    /// The changes that were made, by their places in the list.
    pub changed: Vec<usize>,
    /// The changes with nothing to do: the value is in force already.
    pub already: Vec<usize>,
    /// The changes that were left out, and why.
    pub conflicts: Vec<(usize, ElectricalConflict)>,
    /// What to know about the changes that were made.
    pub diagnostics: Vec<Diagnostic>,
    /// Where the file was kept as the user left it. `None` when nothing was written.
    pub backup: Option<PathBuf>,
}

type Texts = BTreeMap<String, String>;

/// What a change does to the properties of its object.
pub(crate) enum Step {
    Already,
    Changed(Option<String>),
    To(Texts),
}

impl ElectricalChange {
    /// Why no file and no open schematic can take the change, whatever is in it.
    pub(crate) fn fault(&self) -> Option<String> {
        let net = matches!(self.owner, PropertyOwner::Label { .. });
        let why = if matches!(self.owner, PropertyOwner::LibrarySymbol { .. }) {
            "KiCad 11.0.0-rc1 opens no file in which a library symbol itself has properties: set them on its pins".into()
        } else if net && !self.property.of_net() {
            "it belongs to a pin and not to a whole net".into()
        } else if self.value.is_none() && self.meta.is_some() {
            "evidence needs a value".into()
        } else {
            self.value.as_ref()?.check(self.property).err()?
        };
        Some(format!("{} of {}: {why}", self.property, self.owner))
    }

    /// `own` are the properties of the object itself, and `library` those that count where it has none.
    pub(crate) fn step(&self, own: &Texts, library: &Texts) -> Step {
        let (key, evidence) = (self.property.key(), self.property.meta_key());
        let stated = own.contains_key(&key) || own.contains_key(&evidence);
        let side = if stated { own } else { library };
        let now = side.get(&key);
        let same = match &self.value {
            None => !stated,
            Some(value) => {
                let there = now.and_then(|text| Value::parse(self.property, text).ok());
                let meta = side.get(&evidence).map(|text| Meta::parse(text).ok());
                there.as_ref() == Some(value)
                    && meta.as_ref().map(Option::as_ref) == self.meta.as_ref().map(Some)
            }
        };
        if same {
            return Step::Already;
        }
        if let Some(was) = &self.was
            && was != now.map_or("", String::as_str)
        {
            return Step::Changed(now.cloned());
        }
        let mut new = own.clone();
        new.remove(&key);
        new.remove(&evidence);
        if let Some(value) = &self.value {
            new.insert(key, value.text());
        }
        if let Some(meta) = &self.meta {
            new.insert(evidence, meta.text());
        }
        Step::To(new)
    }
}

/// The properties in force on a pin. A value of its own comes with its own evidence.
pub(crate) fn in_force(library: &Texts, own: &Texts) -> Texts {
    let mut out = library.clone();
    if own.is_empty() {
        return out;
    }
    out.retain(|k, _| {
        let subject = k.strip_suffix(EVIDENCE).unwrap_or(k);
        !own.contains_key(subject) && !own.contains_key(&format!("{subject}{EVIDENCE}"))
    });
    out.extend(own.iter().map(|(k, v)| (k.clone(), v.clone())));
    out
}

pub(crate) fn is_pin(number: &str, asked: &str) -> bool {
    number == asked
        || expand_stacked_pin_number(number).is_some_and(|all| all.iter().any(|n| n == asked))
}

/// The pins in the text of a library symbol, with their units.
fn pins_of(entry: &str) -> Result<Vec<(Range<usize>, Node<'_>, u32)>, EditError> {
    let mut out = Vec::new();
    let root = root_lists(entry)?;
    let name = root.atoms.get(1).and_then(|(_, n)| n.as_str());
    let name = symbol_id(name.unwrap_or("")).into_owned();
    for (range, node) in root.lists {
        if node.is("pin") {
            out.push((range, node, 0));
        } else if node.is("symbol") {
            let unit = symbol_id(node.arg_str(0).unwrap_or("")).into_owned();
            let (unit, _) = sub_symbol_unit(&unit, item_name(&name));
            let pins = inside(entry, &range)?.lists.into_iter();
            out.extend(pins.filter(|(_, n)| n.is("pin")).map(|(r, n)| (r, n, unit)));
        }
    }
    Ok(out)
}

fn item_name(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(_, name)| name)
}

/// The properties of a pin before and after its changes.
#[derive(Debug, Clone)]
pub(crate) struct Edited {
    pub was: Texts,
    pub now: Texts,
}

impl Edited {
    /// The same changes for another pin of the number, such as that of the other body style. What else it has stays.
    pub fn on(&self, mut texts: Texts) -> Texts {
        texts.retain(|k, _| self.now.contains_key(k) || !self.was.contains_key(k));
        let new = self.now.iter().filter(|(k, v)| self.was.get(*k) != Some(v));
        texts.extend(new.map(|(k, v)| (k.clone(), v.clone())));
        texts
    }

    /// A placed copy follows new defaults too. Preserve a conflicting value that KiCad would drop on load.
    fn copied(&self, copy: Texts) -> Texts {
        let mut updated = self.on(copy.clone());
        updated.extend(copy.into_iter().filter(|(k, v)| self.was.get(k) != Some(v)));
        updated
    }
}

/// Gives the pins of a library symbol new properties.
fn with_pins(entry: &str, new: &HashMap<String, Edited>) -> Result<String, EditError> {
    let mut edits = Edits::default();
    for (range, pin, _) in pins_of(entry)? {
        if let Some(edited) = pin.value("number").and_then(|n| new.get(n)) {
            let texts = edited.on(custom_properties(&pin));
            let pin = with_custom_properties(&entry[range.clone()], &texts)?;
            edits.put(&range, pin)?;
        }
    }
    Ok(edits.apply(entry))
}

/// The pins of one library symbol. Index ordinary numbers without expanding every stack in the file.
#[derive(Default)]
struct Pins {
    entries: Vec<(String, u32, Texts)>,
    numbers: HashMap<String, Vec<usize>>,
    stacks: Vec<usize>,
}

impl Pins {
    fn read(entry: &str) -> Result<Self, EditError> {
        let mut pins = Self::default();
        for (_, node, unit) in pins_of(entry)? {
            let Some(number) = node.value("number") else {
                continue;
            };
            let index = pins.entries.len();
            if number.starts_with('[') {
                pins.stacks.push(index);
            } else {
                pins.numbers
                    .entry(number.to_owned())
                    .or_default()
                    .push(index);
            }
            pins.entries
                .push((number.to_owned(), unit, custom_properties(&node)));
        }
        Ok(pins)
    }

    fn find(&self, asked: &str, units: impl Fn(u32) -> bool) -> Option<(String, Texts)> {
        let shown = |i: &usize| units(self.entries[*i].1);
        let direct = self
            .numbers
            .get(asked)
            .into_iter()
            .flatten()
            .copied()
            .find(shown);
        // The first matching pin in file order counts, including a stack with the same number.
        let earlier = self
            .stacks
            .iter()
            .copied()
            .take_while(|&i| direct.is_none_or(|d| i < d));
        let stack = earlier
            .filter(shown)
            .find(|&i| is_pin(&self.entries[i].0, asked));
        let (number, _, texts) = &self.entries[stack.or(direct)?];
        Some((number.clone(), texts.clone()))
    }
}

/// One library symbol. Read its pins only when a change names one of them.
struct Definition {
    range: Range<usize>,
    parent: Option<String>,
    pins: Option<Pins>,
}

/// The library symbols of a file by their names. The last of a name counts.
#[derive(Default)]
struct Definitions {
    symbols: HashMap<String, Definition>,
}

impl Definitions {
    fn read(text: &str, root: &RootLists<'_>) -> Result<Self, EditError> {
        let embedded = root.lists.iter().find(|(_, n)| n.is("lib_symbols"));
        let inside = embedded.map(|(range, _)| inside(text, range)).transpose()?;
        let lists = &inside.as_ref().unwrap_or(root).lists;
        let symbols = lists.iter().filter(|(_, n)| n.is("symbol"));
        let symbols = symbols.filter_map(|(range, n)| {
            let name = symbol_id(n.arg_str(0)?).into_owned();
            let parent = n.value("extends").map(str::to_owned);
            Some((
                name,
                Definition {
                    range: range.clone(),
                    parent,
                    pins: None,
                },
            ))
        });
        Ok(Self {
            symbols: symbols.collect(),
        })
    }

    /// The number of the pin `asked` as `symbol` writes it, with its properties, when one of `units` has it.
    fn pin(
        &mut self,
        text: &str,
        symbol: &str,
        asked: &str,
        units: impl Fn(u32) -> bool,
    ) -> Result<Option<(String, Texts)>, EditError> {
        let Some(def) = self.symbols.get_mut(symbol) else {
            return Ok(None);
        };
        let pins = match &def.pins {
            Some(pins) => pins,
            None => def.pins.insert(Pins::read(&text[def.range.clone()])?),
        };
        Ok(pins.find(asked, units))
    }
}

/// The labels, directives and pins of sheets by their ids, each with its place and its properties.
fn labels(
    text: &str,
    root: &RootLists<'_>,
    wanted: &HashSet<&str>,
) -> Result<HashMap<String, Vec<Label>>, EditError> {
    let version = file_version(&header(root, &["version"]));
    let mut out: HashMap<String, Vec<Label>> = HashMap::new();
    let mut add = |range: &Range<usize>, node: &Node<'_>| {
        if let Some(id) = node.value("uuid").filter(|id| wanted.contains(*id)) {
            let label = (range.clone(), custom_properties(node));
            out.entry(id.to_owned()).or_default().push(label);
        }
    };
    for (range, node) in &root.lists {
        match node.head() {
            Some(
                "label" | "global_label" | "hierarchical_label" | "directive_label"
                | "netclass_flag",
            ) => add(range, node),
            Some("sheet") => {
                let mut ids = node.children("pin").filter_map(|p| p.value("uuid"));
                if !ids.any(|id| wanted.contains(id)) {
                    continue;
                }
                if version < CUSTOM_PIN_PROPERTIES {
                    return Err(EditError::TooOld {
                        version,
                        needed: CUSTOM_PIN_PROPERTIES,
                    });
                }
                for (range, node) in inside(text, range)?.lists {
                    if node.is("pin") {
                        add(&range, &node);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

type Label = (Range<usize>, Texts);

/// The changes of one pin of a placed symbol.
struct PinWork {
    /// What the file has at the placed pin.
    placed: Texts,
    /// What the library symbol that the part uses has.
    used: Texts,
    library: Texts,
    was: Texts,
    own: Texts,
}

/// The changes of one placed symbol.
struct PartWork<'t> {
    range: Range<usize>,
    node: &'t Node<'t>,
    was: Texts,
    own: Texts,
    /// What the file has at the placed pins.
    placed: HashMap<&'t str, &'t Node<'t>>,
    pins: BTreeMap<String, PinWork>,
}

impl<'t> PartWork<'t> {
    fn new(node: &'t Node<'t>, range: Range<usize>) -> Self {
        let own = custom_properties(node);
        let placed = node
            .children("pin")
            .filter_map(|p| Some((p.arg_str(0)?, p)))
            .collect();
        Self {
            range,
            node,
            was: own.clone(),
            own,
            placed,
            pins: BTreeMap::new(),
        }
    }

    /// The pin that its library symbol writes as `number`, with the properties `used` there.
    fn pin(
        &mut self,
        text: &str,
        definitions: &mut Definitions,
        (number, used): (String, Texts),
    ) -> Result<&mut PinWork, EditError> {
        use std::collections::btree_map::Entry;
        let place = match self.pins.entry(number) {
            Entry::Occupied(known) => return Ok(known.into_mut()),
            Entry::Vacant(place) => place,
        };
        let number = place.key().as_str();
        let placed = custom_properties(self.placed[number]);
        let base = match own_definition(self.node) {
            None => None,
            Some(base) => {
                let pin = definitions.pin(text, &symbol_id(&base), number, |_| true)?;
                Some(pin.map(|(_, texts)| texts).unwrap_or_default())
            }
        };
        let sides = pin_sides(&placed, used.clone(), base.as_ref());
        Ok(place.insert(PinWork {
            placed,
            used,
            library: sides.library,
            was: sides.own.clone(),
            own: sides.own,
        }))
    }

    fn is_changed(&self) -> bool {
        self.own != self.was || self.pins.values().any(|p| p.own != p.was)
    }

    /// Writes the changes. Gives the name of the library symbol that the part got for itself.
    fn write(
        &self,
        text: &str,
        definitions: &Definitions,
        names: &mut Names,
        edits: &mut Edits,
    ) -> Result<Option<String>, EditError> {
        let mut symbol = text[self.range.clone()].to_owned();
        let changed = || self.pins.iter().filter(|(_, p)| p.own != p.was);
        let mut new_name = None;
        if changed().next().is_some() {
            let edited = |(number, pin): (&String, &PinWork)| {
                let now = in_force(&pin.library, &pin.own);
                let was = pin.used.clone();
                (number.clone(), Edited { was, now })
            };
            let now: HashMap<String, Edited> = changed().map(edited).collect();
            let used = definition_of(self.node);
            let Some(Definition { range, .. }) = definitions.symbols.get(&used) else {
                return Err(EditError::NotAsPlanned);
            };
            let entry = with_pins(&text[range.clone()], &now)?;
            let own = own_definition(self.node).is_some();
            if own && names.users.get(&used) == Some(&1) {
                edits.put(range, entry)?;
            } else {
                let library = symbol_id(self.node.value("lib_id").unwrap_or("")).into_owned();
                let name = names.free(item_name(&library));
                let entry = renamed(&entry, item_name(&used), &name)?;
                let entry = line_after(text, range.start, &entry);
                edits.put(&(range.end..range.end), entry)?;
                symbol = with_library_symbol(&symbol, &name)?;
                new_name = Some(name);
            }
            let mut pins = Edits::default();
            for (range, node) in root_lists(&symbol)?.lists {
                let number = node.arg_str(0).unwrap_or("");
                let Some((now, pin)) = now.get(number).zip(self.pins.get(number)) else {
                    continue;
                };
                if node.is("pin") {
                    let mut texts = now.now.clone();
                    texts.retain(|k, v| {
                        pin.placed.contains_key(k)
                            || pin.own.contains_key(k)
                            || now.was.get(k) != Some(v)
                    });
                    let new = with_custom_properties(&symbol[range.clone()], &texts)?;
                    pins.put(&range, new)?;
                }
            }
            symbol = pins.apply(&symbol);
        }
        if self.own != self.was {
            symbol = with_custom_properties(&symbol, &self.own)?;
        }
        edits.put(&self.range, symbol)?;
        Ok(new_name)
    }
}

/// The name of the library symbol that a placed symbol uses in its schematic.
fn definition_of(symbol: &Node<'_>) -> String {
    let id = symbol.value("lib_name").or_else(|| symbol.value("lib_id"));
    symbol_id(id.unwrap_or("")).into_owned()
}

/// The placed symbol `symbol` with the library symbol `name` for itself.
fn with_library_symbol(symbol: &str, name: &str) -> Result<String, EditError> {
    let lists = root_lists(symbol)?.lists;
    let place = |head: &str| lists.iter().find(|(_, n)| n.is(head)).map(|(r, _)| r);
    let new = format!("(lib_name {})", quote(name));
    let mut edits = Edits::default();
    if let Some(range) = place("lib_name") {
        edits.put(range, new)?;
    } else if let Some(range) = place("lib_id") {
        // On a line of its own when the id has one.
        let line = symbol[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let blank = &symbol[line..range.start];
        let between = if blank.trim().is_empty() && line > 0 {
            let above = &symbol[..line];
            let end = if above.ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            format!("{end}{blank}")
        } else {
            " ".to_owned()
        };
        edits.put(&(range.start..range.start), new + &between)?;
    }
    Ok(edits.apply(symbol))
}

/// The names of the library symbols in a schematic, and how many placed symbols use each.
struct Names {
    taken: BTreeSet<String>,
    users: HashMap<String, usize>,
}

impl Names {
    /// A name such as KiCad gives the second version of `item`.
    fn free(&mut self, item: &str) -> String {
        // One more number than there are names, so one is free.
        let name = (1..=self.taken.len() + 1)
            .map(|n| format!("{item}_{n}"))
            .find(|name| !self.taken.contains(name))
            .unwrap_or_default();
        self.taken.insert(name.clone());
        name
    }
}

/// The work on one file.
struct Work<'a> {
    changes: &'a [ElectricalChange],
    designs: &'a [String],
    out: ElectricalChanged,
}

impl<'a> Work<'a> {
    fn new(changes: &'a [ElectricalChange], designs: &'a [String]) -> Self {
        Self {
            changes,
            designs,
            out: ElectricalChanged::default(),
        }
    }

    /// Does to one object what a change says, and tells whether that is anything.
    fn take(&mut self, i: usize, own: &mut Texts, library: &Texts) -> bool {
        match self.changes[i].step(own, library) {
            Step::Already => self.out.already.push(i),
            Step::Changed(now) => self.conflict(i, ElectricalConflict::Changed { now }),
            Step::To(new) => {
                *own = new;
                self.out.changed.push(i);
                return true;
            }
        }
        false
    }

    fn conflict(&mut self, i: usize, why: ElectricalConflict) {
        self.out.conflicts.push((i, why));
    }

    fn refused(&self, i: usize, why: &str) -> EditError {
        let owner = &self.changes[i].owner;
        EditError::Refused(vec![(i, format!("{owner}: {why}"))])
    }

    /// Changes the pins of library symbols, in a library or in a schematic.
    fn library(&mut self, text: &str, root: &RootLists<'_>) -> Result<String, EditError> {
        let mut new: BTreeMap<String, HashMap<String, Edited>> = BTreeMap::new();
        let mut definitions = Definitions::read(text, root)?;
        for (i, change) in self.changes.iter().enumerate() {
            let PropertyOwner::LibraryPin { symbol, pin } = &change.owner else {
                continue;
            };
            let symbol = symbol_id(symbol).into_owned();
            let entry = definitions.symbols.get(&symbol);
            if let Some(parent) = entry.and_then(|def| def.parent.as_deref()) {
                let why = format!("its pins are those of {parent}: change them there");
                return Err(self.refused(i, &why));
            }
            let Some((number, there)) = definitions.pin(text, &symbol, pin, |_| true)? else {
                self.conflict(i, ElectricalConflict::NoOwner);
                continue;
            };
            let known = new.get(&symbol).and_then(|pins| pins.get(&number));
            let mut now = known.map_or(&there, |known| &known.now).clone();
            if self.take(i, &mut now, &Texts::new()) {
                let pins = new.entry(symbol).or_default();
                let was = there;
                pins.entry(number)
                    .or_insert_with(|| Edited {
                        was,
                        now: Texts::new(),
                    })
                    .now = now;
            }
        }
        if new.is_empty() {
            return Ok(text.to_owned());
        }
        let mut edits = Edits::default();
        for (symbol, pins) in &new {
            if let Some(Definition { range, .. }) = definitions.symbols.get(symbol) {
                edits.put(range, with_pins(&text[range.clone()], pins)?)?;
            }
        }
        let placed = root
            .lists
            .iter()
            .filter(|(_, n)| n.child("lib_id").is_some());
        let mut keep = Diagnostic::info(
            OWN_VALUES,
            "these parts have a copy of the library symbol for themselves and keep the values in it",
        );
        for (range, part) in placed {
            let used = definition_of(part);
            if own_definition(part).is_some_and(|base| new.contains_key(&*symbol_id(&base))) {
                let name = designator(part, self.designs);
                keep.items.extend(name.map(str::to_owned));
            }
            let Some(pins) = new.get(&used) else {
                continue;
            };
            // KiCad keeps a copy of the properties at each placed pin. An old copy would look like a value of its own.
            for (range, pin) in inside(text, range)?.lists {
                let number = pin.arg_str(0).unwrap_or("");
                if !pin.is("pin") {
                    continue;
                }
                if let Some(edit) = pins.get(number) {
                    let texts = edit.copied(custom_properties(&pin));
                    let new = with_custom_properties(&text[range.clone()], &texts)?;
                    edits.put(&range, new)?;
                }
            }
        }
        if !keep.items.is_empty() {
            self.out.diagnostics.push(keep);
        }
        Ok(edits.apply(text))
    }

    /// Labels include sheet pins, whose properties need a later file version.
    fn labels(
        &mut self,
        text: &str,
        root: &RootLists<'_>,
        edits: &mut Edits,
    ) -> Result<(), EditError> {
        let wanted: HashSet<_> = self
            .changes
            .iter()
            .filter_map(|c| match &c.owner {
                PropertyOwner::Label { id } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        if wanted.is_empty() {
            return Ok(());
        }
        let labels = labels(text, root, &wanted)?;
        let mut nets: BTreeMap<usize, Label> = BTreeMap::new();
        for (i, change) in self.changes.iter().enumerate() {
            let PropertyOwner::Label { id } = &change.owner else {
                continue;
            };
            match labels.get(id).map_or(&[][..], Vec::as_slice) {
                [] => self.conflict(i, ElectricalConflict::NoOwner),
                [label] => {
                    let (_, own) = nets.entry(label.0.start).or_insert_with(|| label.clone());
                    self.take(i, own, &Texts::new());
                }
                several => {
                    let ids = vec![id.clone(); several.len()];
                    self.conflict(i, ElectricalConflict::SeveralOwners(ids));
                }
            }
        }
        for (range, texts) in nets.values() {
            edits.put(range, with_custom_properties(&text[range.clone()], texts)?)?;
        }
        Ok(())
    }

    /// Changes placed symbols, their pins and labels.
    fn schematic(&mut self, text: &str, root: &RootLists<'_>) -> Result<String, EditError> {
        let mut edits = Edits::default();
        self.labels(text, root, &mut edits)?;
        let pin = |change: &ElectricalChange| matches!(change.owner, PropertyOwner::Pin { .. });
        let pins = self.changes.iter().any(pin);
        if !pins
            && !self
                .changes
                .iter()
                .any(|c| matches!(c.owner, PropertyOwner::Symbol { .. }))
        {
            return Ok(edits.apply(text));
        }
        let sheet = Sheet::of_designs(text, root, self.designs)?;
        let mut definitions = if pins {
            Definitions::read(text, root)?
        } else {
            Definitions::default()
        };
        let symbols = root.lists.iter().filter(|(_, n)| n.is("symbol"));
        let symbols: HashMap<_, _> = symbols.map(|(r, n)| (r.start, n)).collect();
        let mut parts: BTreeMap<usize, PartWork<'_>> = BTreeMap::new();
        for (i, change) in self.changes.iter().enumerate() {
            let (name, pin) = match &change.owner {
                PropertyOwner::Symbol { symbol } => (symbol, None),
                PropertyOwner::Pin { symbol, pin } => (symbol, Some(pin)),
                _ => continue,
            };
            let mut found = Vec::new();
            for part in sheet.placed(name) {
                let there = match pin {
                    None => None,
                    Some(pin) => {
                        // A part lists the pins of all its units, and only one unit shows this one.
                        let shown = |unit| unit == 0 || part.unit.is_none_or(|u| u == unit);
                        let used = definition_of(symbols[&part.range.start]);
                        let there = definitions.pin(text, &used, pin, shown)?;
                        if there.is_none() {
                            continue;
                        }
                        there
                    }
                };
                found.push((part, there));
            }
            if found.len() > 1 {
                let ids = found.iter().map(|(part, _)| part.id.to_owned()).collect();
                self.conflict(i, ElectricalConflict::SeveralOwners(ids));
                continue;
            }
            let Some((part, there)) = found.pop() else {
                self.conflict(i, ElectricalConflict::NoOwner);
                continue;
            };
            let work = parts
                .entry(part.index)
                .or_insert_with(|| PartWork::new(symbols[&part.range.start], part.range));
            let Some(there) = there else {
                self.take(i, &mut work.own, &Texts::new());
                continue;
            };
            if !work.placed.contains_key(there.0.as_str()) {
                let why =
                    "the placed symbol does not list it: save the schematic in KiCad 11 first";
                return Err(self.refused(i, why));
            }
            let pin = work.pin(text, &mut definitions, there)?;
            self.take(i, &mut pin.own, &pin.library);
        }
        let mut names = Names {
            taken: definitions.symbols.keys().cloned().collect(),
            users: HashMap::new(),
        };
        if pins {
            for symbol in symbols.values() {
                *names.users.entry(definition_of(symbol)).or_default() += 1;
            }
        }
        for (index, work) in parts.iter().filter(|(_, work)| work.is_changed()) {
            let copy = work.write(text, &definitions, &mut names, &mut edits)?;
            let told = copy.map(|name| {
                let message = format!(
                    "KiCad keeps the properties of the pins of one part in a copy of its library symbol. It is {name}"
                );
                let about = designator(work.node, self.designs).unwrap_or("");
                Diagnostic::info(OWN_SYMBOL, message).about(about)
            });
            self.out.diagnostics.extend(told);
            let shared = sheet.shared(*index, "properties");
            self.out.diagnostics.extend(shared);
        }
        Ok(edits.apply(text))
    }

    /// Makes all changes in the text of a file.
    fn run(&mut self, text: &str) -> Result<String, EditError> {
        let root = root_lists(text)?;
        let head = root.atoms.first().and_then(|(_, n)| n.as_str());
        let pins = self.changes.iter().any(|c| {
            matches!(
                c.owner,
                PropertyOwner::Pin { .. } | PropertyOwner::LibraryPin { .. }
            )
        });
        let needed = if pins {
            CUSTOM_PIN_PROPERTIES
        } else {
            CUSTOM_PROPERTIES
        };
        let version = file_version(&header(&root, &["version"]));
        let is_library = head == Some("kicad_symbol_lib");
        if !is_library {
            check_root(&root, "kicad_sch")?;
        }
        if version < needed {
            return Err(EditError::TooOld { version, needed });
        }
        let is_default = |c: &ElectricalChange| matches!(c.owner, PropertyOwner::LibraryPin { .. });
        if !is_library && !self.changes.iter().any(is_default) {
            return self.schematic(text, &root);
        }
        let new = self.library(text, &root)?;
        if is_library {
            for (i, change) in self.changes.iter().enumerate() {
                if !is_default(change) {
                    self.conflict(i, ElectricalConflict::NoOwner);
                }
            }
            return Ok(new);
        }
        if self.changes.iter().all(is_default) {
            return Ok(new);
        }
        // A combined change sees the updated defaults and their new byte ranges.
        self.schematic(&new, &root_lists(&new)?)
    }
}

/// Sets electrical properties in the text of a `.kicad_sch` or `.kicad_sym` file. The rest of the text stays as it is, byte
/// for byte.
///
/// Each change is for one property of one object and stands for itself: what was changed meanwhile stays and is a conflict,
/// and all others are made. Properties of others, and those of later versions, stay.
///
/// KiCad 11.0.0-rc1 takes the properties of a placed pin from the library symbol in the schematic. So a part whose pin gets
/// a value of its own also gets a copy of that symbol for itself, as in KiCad, and a diagnostic says so.
///
/// ```
/// use ecad_model::electrical::{Property, Value};
/// use kicad_tools::edit::{ElectricalChange, PropertyOwner, change_electrical};
///
/// let sheet = std::fs::read_to_string("tests/fixtures/electrical/main.kicad_sch")?;
/// let change = ElectricalChange {
///     owner: PropertyOwner::Label { id: "00000000-0000-4000-8000-000000000101".into() },
///     property: Property::AllowableNoiseV,
///     value: Some(Value::Number(0.15)),
///     meta: None,
///     was: None,
/// };
/// let result = change_electrical(&sheet, &[change])?;
/// assert!(result.text.contains(r#"(custom_property "em.v1.allowable_noise_v" "0.15")"#));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
/// When the text is no schematic and no symbol library, or is of a version without custom properties
/// ([`EditError::TooOld`]). [`EditError::Refused`] when a value is none of its property, the property cannot be on
/// its object, or KiCad has no place for it there.
pub fn change_electrical(
    text: &str,
    changes: &[ElectricalChange],
) -> Result<ElectricalChanged, EditError> {
    change_electrical_of(text, changes, &[])
}

/// [`change_electrical`] for the designators of placed symbols and their pins in the given designs.
/// As in [`super::change_fields_of`], pass the root sheet IDs from [`super::design_ids`]. All designators
/// count if the list is empty or no symbol has an instance in those designs. UUIDs and library
/// names are independent of the design. All instances of a symbol still share its properties.
///
/// # Errors
/// As [`change_electrical`].
pub fn change_electrical_of(
    text: &str,
    changes: &[ElectricalChange],
    designs: &[String],
) -> Result<ElectricalChanged, EditError> {
    let faults = changes.iter().enumerate();
    let faults: Vec<_> = faults.filter_map(|(i, c)| Some((i, c.fault()?))).collect();
    if !faults.is_empty() {
        return Err(EditError::Refused(faults));
    }
    let mut work = Work::new(changes, designs);
    let new = work.run(text)?;
    let mut out = work.out;
    out.changed.sort_unstable();
    out.already.sort_unstable();
    out.conflicts.sort_by_key(|(i, _)| *i);
    // Read again, every change has to be there. The last one for a property counts.
    let mut last: HashMap<(&PropertyOwner, Property), &ElectricalChange> = HashMap::new();
    for change in out.changed.iter().map(|i| &changes[*i]) {
        last.insert((&change.owner, change.property), change);
    }
    let made: Vec<_> = last.into_values().cloned().collect();
    let mut again = Work::new(&made, designs);
    if !made.is_empty() {
        again.run(&new)?;
        if again.out.already.len() != made.len() {
            return Err(EditError::NotAsPlanned);
        }
    }
    out.text = new;
    Ok(out)
}
