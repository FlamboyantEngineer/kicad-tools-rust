//! Values and other fields of the parts on a schematic sheet.

use std::collections::BTreeSet;
use std::ops::Range;

use ecad_model::Diagnostic;

use super::editor::{check_root, header, inside};
use super::{EditError, FieldChange, FieldConflict, FieldsChanged};
use crate::sch::{field_value, file_version, instance_references, property_parts, symbol_id};
use crate::sexpr::{Node, RootLists, root_lists};
use crate::write::patch::{Edits, line_after};
use crate::write::{KICAD_7, hidden_field, quote};

/// Diagnostic code for a part that shares its symbol with others, as on a sheet that is used more than once.
const SHARED: &str = "kicad.edit.shared-part";
/// Diagnostic code for values that the root sheet of a KiCad 6 schematic repeats.
const ROOT_SHEET: &str = "kicad.edit.values-in-root-sheet";

/// The first file version in which the sheets keep the data of their instances themselves.
const OWN_INSTANCES: u32 = 20_221_018;

/// A text of a part.
struct Field {
    name: String,
    text: String,
    /// The strings in the file that have it. None for a new field.
    at: Vec<Range<usize>>,
    changed: bool,
}

/// A symbol on the sheet, or what the root sheet of KiCad 6 says about one on another sheet.
struct Part {
    /// The list of the symbol. `None` for one on another sheet.
    range: Option<Range<usize>>,
    id: String,
    lib_id: String,
    unit: Option<u32>,
    /// The designator that the symbol shows, and those of its instances.
    designators: BTreeSet<String>,
    shown: String,
    fields: Vec<Field>,
    /// Highest field number in the original symbol, before KiCad 7.
    last_id: Option<usize>,
    /// Where a new field goes, and its place on the sheet.
    end: usize,
    place: String,
    /// Whether the root sheet can have other values for it.
    elsewhere: bool,
}

/// A symbol that [`Sheet::placed`] found.
pub(super) struct PlacedPart<'s> {
    /// Its place among the symbols.
    pub index: usize,
    /// Its list in the text.
    pub range: Range<usize>,
    pub id: &'s str,
    pub unit: Option<u32>,
}

pub(super) struct Sheet<'t> {
    text: &'t str,
    version: u32,
    parts: Vec<Part>,
}

/// A missing unit defaults to one. Invalid numbers cannot distinguish two parts.
fn unit(node: &Node<'_>) -> Option<u32> {
    match node.child("unit") {
        None => Some(1),
        Some(n) => n.arg_str(0)?.parse().ok().filter(|&u| u > 0),
    }
}

/// The path and the designator of each place of a symbol, in all projects.
fn instances<'n>(symbol: &'n Node<'_>) -> impl Iterator<Item = (&'n str, &'n str)> {
    let lists = symbol.child("instances").into_iter();
    let projects = lists.flat_map(|i| i.children("project"));
    let paths = projects.flat_map(|p| p.children("path"));
    paths.filter_map(|p| Some((p.arg_str(0)?, p.value("reference")?)))
}

/// An instance path starts with the UUID of its design's root sheet.
fn in_design(path: &str, designs: &[String]) -> bool {
    let root = path.split('/').find(|id| !id.is_empty());
    root.is_some_and(|root| designs.iter().any(|d| d == root))
}

/// A diagnostic about a placed symbol should name it in the design being edited.
pub(super) fn designator<'n>(symbol: &'n Node<'n>, designs: &[String]) -> Option<&'n str> {
    if !designs.is_empty()
        && let Some((_, name)) = instances(symbol).find(|(path, _)| in_design(path, designs))
    {
        return Some(name);
    }
    instance_references(symbol).next()
}

/// The root IDs for [`change_fields_of`], [`super::change_electrical_of`] and [`exclude_from_simulation_of`].
/// As for [`crate::project_files`], `name` names the project or a root sheet, and
/// `project` is the optional content of the `.kicad_pro`. Only root sheets are loaded.
/// A non-nil ID in the project overrides the one in the sheet.
pub fn design_ids<B: AsRef<[u8]>>(
    name: &str,
    project: Option<&[u8]>,
    mut load: impl FnMut(&str) -> Option<B>,
) -> Vec<String> {
    let (listed, own) = crate::project::roots_in(name, project);
    let mut ids = Vec::new();
    let mut found = false;
    for root in listed {
        if let Some(bytes) = load(&root.file) {
            found = true;
            ids.extend(
                root.uuid
                    .or_else(|| sheet_id(&String::from_utf8_lossy(bytes.as_ref()))),
            );
        }
    }
    if !found {
        let [root] = own;
        if let Some(bytes) = load(&root.file) {
            ids.extend(sheet_id(&String::from_utf8_lossy(bytes.as_ref())));
        }
    }
    ids
}

/// The id of a schematic sheet. That of a root sheet is the first one in the paths of all parts of its design.
pub fn sheet_id(text: &str) -> Option<String> {
    let root = root_lists(text).ok()?;
    check_root(&root, "kicad_sch").ok()?;
    root.lists
        .iter()
        .filter(|(_, n)| n.is("uuid"))
        .find_map(|(_, n)| n.arg_str(0))
        .map(str::to_owned)
}

impl<'t> Sheet<'t> {
    pub(super) fn of_designs(
        text: &'t str,
        root: &RootLists<'_>,
        designs: &[String],
    ) -> Result<Self, EditError> {
        check_root(root, "kicad_sch")?;
        let version = file_version(&header(root, &["version"]));
        let mut out = Self {
            text,
            version,
            parts: Vec::new(),
        };
        // A copied sheet may still list only its former projects. In that case all names count.
        let symbols = || root.lists.iter().filter(|(_, n)| n.is("symbol"));
        let scoped = !designs.is_empty()
            && symbols().any(|(_, node)| instances(node).any(|(path, _)| in_design(path, designs)));
        let designs = if scoped { designs } else { &[] };
        for (range, node) in symbols() {
            let part = out.symbol(range, node, designs)?;
            out.parts.push(part);
        }
        for (range, node) in &root.lists {
            if node.is("symbol_instances") {
                out.root_instances(range)?;
            }
        }
        Ok(out)
    }

    /// The text of a property as the reader has it.
    fn read(&self, name: &str, raw: &str) -> String {
        field_value(name, raw, self.version)
    }

    fn symbol(
        &self,
        range: &Range<usize>,
        node: &Node<'_>,
        designs: &[String],
    ) -> Result<Part, EditError> {
        let (mut fields, mut end) = (Vec::new(), None);
        let mut last_id = None;
        let mut place = String::new();
        for (range, node) in inside(self.text, range)?.lists {
            if node.is("at") {
                let atoms = inside(self.text, &range)?.atoms;
                let xy = atoms.iter().skip(1).take(2);
                let xy: Vec<_> = xy.map(|(r, _)| &self.text[r.clone()]).collect();
                place = xy.join(" ");
            }
            if !node.is("property") {
                continue;
            }
            if self.version < KICAD_7 {
                last_id = last_id.max(node.value("id").and_then(|id| id.parse().ok()));
            }
            let Some((private, name, raw)) = property_parts(&node) else {
                continue;
            };
            let atoms = inside(self.text, &range)?.atoms;
            // The keyword and the name come first, with `private` between them.
            let value = atoms.get(2 + usize::from(private));
            fields.push(Field {
                name: name.to_owned(),
                text: self.read(name, raw),
                at: value.map(|(r, _)| r.clone()).into_iter().collect(),
                changed: false,
            });
            end = Some(range.end);
        }
        let shown = fields.iter().find(|f| f.name == "Reference");
        let mut shown = shown.map(|f| f.text.clone()).unwrap_or_default();
        let mut designators: BTreeSet<_> = instances(node)
            .filter(|(path, _)| designs.is_empty() || in_design(path, designs))
            .map(|(_, name)| self.read("", name))
            .collect();
        // The field shows the designator of the project that saved the sheet last.
        if designs.is_empty() || designators.is_empty() {
            designators.insert(shown.clone());
        } else if !designators.contains(&shown)
            && let Some(first) = designators.first()
        {
            shown.clone_from(first);
        }
        Ok(Part {
            range: Some(range.clone()),
            id: node.value("uuid").unwrap_or("").to_owned(),
            lib_id: symbol_id(node.value("lib_id").unwrap_or("")).into_owned(),
            unit: unit(node),
            designators,
            shown,
            fields,
            last_id,
            end: end.unwrap_or(range.end - 1),
            place,
            elsewhere: self.version < OWN_INSTANCES && node.child("instances").is_none(),
        })
    }

    /// The list of all parts in the root sheet of KiCad 6. Its values go before those of the symbols.
    fn root_instances(&mut self, range: &Range<usize>) -> Result<(), EditError> {
        for (range, node) in inside(self.text, range)?.lists {
            let id = node.arg_str(0).and_then(|path| path.rsplit('/').next());
            let (Some(id), true) = (id, node.is("path")) else {
                continue;
            };
            let mut fields = Vec::new();
            for (range, item) in inside(self.text, &range)?.lists {
                let name = match item.head() {
                    Some("value") => "Value",
                    Some("footprint") => "Footprint",
                    _ => continue,
                };
                let atoms = inside(self.text, &range)?.atoms;
                if let Some((range, raw)) = atoms.get(1) {
                    fields.push(Field {
                        name: name.to_owned(),
                        text: self.read(name, raw.as_str().unwrap_or("")),
                        at: vec![range.clone()],
                        changed: false,
                    });
                }
            }
            let designator = self.read("", node.value("reference").unwrap_or(""));
            let here = self
                .parts
                .iter_mut()
                .find(|p| p.range.is_some() && p.id == id);
            let Some(part) = here else {
                self.parts.push(Part {
                    range: None,
                    id: id.to_owned(),
                    lib_id: String::new(),
                    unit: unit(&node),
                    designators: [designator.clone()].into(),
                    shown: designator,
                    fields,
                    last_id: None,
                    end: 0,
                    place: String::new(),
                    elsewhere: false,
                });
                continue;
            };
            part.elsewhere = false;
            part.designators.insert(designator);
            for new in fields {
                match part.fields.iter_mut().find(|f| f.name == new.name) {
                    Some(field) => {
                        if !new.text.is_empty() {
                            field.text = new.text;
                        }
                        field.at.extend(new.at);
                    }
                    None => part.fields.push(new),
                }
            }
        }
        Ok(())
    }

    /// The symbols on the sheet that `name` names, of one part or of several.
    pub(super) fn placed(&self, name: &str) -> Vec<PlacedPart<'_>> {
        let found = match self.part(name) {
            Ok(found) => found,
            Err(FieldConflict::SeveralParts(ids)) => {
                let parts = self.parts.iter().enumerate();
                let same = parts.filter(|(_, p)| ids.contains(&p.id));
                same.map(|(i, _)| i).collect()
            }
            Err(_) => Vec::new(),
        };
        let placed = |index| {
            let part: &Part = self.parts.get(index)?;
            Some(PlacedPart {
                index,
                range: part.range.clone()?,
                id: &part.id,
                unit: part.unit,
            })
        };
        found.into_iter().filter_map(placed).collect()
    }

    /// Says when a symbol stands for several parts, so that a change of its `what` is for all of them.
    pub(super) fn shared(&self, part: usize, what: &str) -> Option<Diagnostic> {
        let part = self.parts.get(part)?;
        if part.designators.len() < 2 {
            return None;
        }
        let names: Vec<&str> = part.designators.iter().map(String::as_str).collect();
        let message = format!(
            "{} are one symbol on this sheet, so their {what} are the same",
            names.join(", ")
        );
        let shared = Diagnostic::info(SHARED, message);
        Some(names.into_iter().fold(shared, Diagnostic::about))
    }

    /// The symbols of a part: one, or one for each of its units on the sheet.
    fn part(&self, name: &str) -> Result<Vec<usize>, FieldConflict> {
        let find = |is: &dyn Fn(&Part) -> bool| -> Vec<usize> {
            let parts = self.parts.iter().enumerate();
            let found = parts.filter(|(_, p)| !name.is_empty() && is(p));
            found.map(|(i, _)| i).collect()
        };
        // Units have one library symbol and a number each. Others only share a designator, such as `R?`.
        let one = |found: &[usize]| {
            let parts = || found.iter().map(|i| &self.parts[*i]);
            let symbols: BTreeSet<_> = parts().map(|p| &p.lib_id).collect();
            let units: BTreeSet<_> = parts().filter_map(|p| p.unit).collect();
            found.len() == 1 || symbols.len() == 1 && units.len() == found.len()
        };
        let here = |p: &Part| p.range.is_some();
        let searches: [&dyn Fn(&Part) -> bool; 5] = [
            &|p| here(p) && p.designators.contains(name),
            // Instances in other projects can have the name of a part of this one.
            &|p| here(p) && p.shown == name,
            &|p| here(p) && p.id == name,
            &|p| p.shown == name,
            &|p| p.id == name,
        ];
        let mut several = None;
        for search in searches {
            let found = find(search);
            if found.is_empty() {
                continue;
            }
            if one(&found) {
                return Ok(found);
            }
            several.get_or_insert(found);
        }
        Err(several.map_or(FieldConflict::NoPart, |found| {
            FieldConflict::SeveralParts(found.iter().map(|i| self.parts[*i].id.clone()).collect())
        }))
    }

    /// Makes one change. Gives whether a field is new, or `None` when there is nothing to do.
    fn change(&mut self, change: &FieldChange) -> Result<Option<bool>, FieldConflict> {
        let found = self.part(&change.part)?;
        let fixed = |name: &str| change.field.eq_ignore_ascii_case(name);
        if change.field.is_empty() || fixed("Reference") || fixed("Designator") {
            return Err(FieldConflict::Fixed);
        }
        let places: Vec<Option<usize>> = found
            .iter()
            .map(|i| {
                let fields = &self.parts[*i].fields;
                let named = |is: &dyn Fn(&str) -> bool| fields.iter().position(|f| is(&f.name));
                named(&|name| name == change.field).or_else(|| named(&fixed))
            })
            .collect();
        let new = std::iter::zip(&found, &places).any(|(i, at)| {
            // The root sheet has a value and a footprint only for what is on another one.
            at.is_none() && self.parts[*i].range.is_none()
        });
        if new {
            return Err(FieldConflict::NoPart);
        }
        let texts: Vec<Option<&str>> = std::iter::zip(&found, &places)
            .map(|(i, at)| Some(self.parts[*i].fields[(*at)?].text.as_str()))
            .collect();
        // What was planned already: another one had the same idea, or it is the second try.
        if texts.iter().all(|text| *text == Some(change.text.as_str())) {
            return Ok(None);
        }
        if let Some(was) = &change.was
            && let Some(now) = texts.iter().find(|now| now.unwrap_or("") != was)
        {
            let now = now.map(str::to_owned);
            return Err(FieldConflict::Changed { now });
        }
        let mut added = false;
        for (part, place) in std::iter::zip(found, places) {
            let fields = &mut self.parts[part].fields;
            if let Some(field) = place.and_then(|i| fields.get_mut(i)) {
                field.text.clone_from(&change.text);
                field.changed = true;
            } else {
                fields.push(Field {
                    name: change.field.clone(),
                    text: change.text.clone(),
                    at: Vec::new(),
                    changed: true,
                });
                added = true;
            }
        }
        Ok(Some(added))
    }

    /// The text with the changed fields.
    fn finish(&self) -> Result<String, EditError> {
        let mut edits = Edits::default();
        for part in &self.parts {
            let mut new = String::new();
            let mut last_id = part.last_id;
            for field in part.fields.iter().filter(|f| f.changed) {
                for range in &field.at {
                    edits.put(range, quote(&field.text))?;
                }
                if field.at.is_empty() {
                    let id = match last_id {
                        Some(last) => last.checked_add(1).ok_or(EditError::NotAsPlanned)?,
                        None => part.fields.len(),
                    };
                    last_id = Some(id);
                    let place = &part.place;
                    let field = hidden_field(self.version, id, &field.name, &field.text, place);
                    new.push_str(&line_after(self.text, part.end, &field));
                }
            }
            if !new.is_empty() {
                edits.put(&(part.end..part.end), new)?;
            }
        }
        Ok(edits.apply(self.text))
    }

    /// What to know about the parts whose fields changed.
    fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut out = Vec::new();
        let mut elsewhere = 0;
        for (index, part) in self.parts.iter().enumerate() {
            let changed = |f: &Field| f.changed;
            if !part.fields.iter().any(changed) {
                continue;
            }
            let of_root = |f: &Field| matches!(f.name.as_str(), "Value" | "Footprint");
            elsewhere +=
                u32::from(part.elsewhere && part.fields.iter().filter(|f| changed(f)).any(of_root));
            out.extend(self.shared(index, "fields"));
        }
        if elsewhere > 0 {
            let message = "KiCad 6 keeps values and footprints in the root sheet too, and takes those: make the same \
                           changes there";
            out.push(Diagnostic::warning(ROOT_SHEET, message).times(elsewhere));
        }
        out
    }
}

/// Sets fields of the parts in the text of a `.kicad_sch` file. The rest of the text stays as it is, byte for byte.
///
/// Each change stands for itself: what was changed meanwhile stays and is a conflict, and all others are made. A part
/// with several units on the sheet gets the text on all of them. On a sheet that is used more than once the parts of all its
/// places share their fields, which the diagnostics say. What a variant has in place of a field stays.
///
/// The root sheet of a KiCad 6 schematic repeats the value and the footprint of every part and goes before the other sheets. So
/// it takes these two for all parts.
///
/// ```
/// use kicad_tools::edit::{FieldChange, change_fields};
///
/// let sheet = std::fs::read_to_string("docs/samples/sensor-module.kicad_sch")?;
/// let change = FieldChange {
///     part: "C1".into(),
///     field: "MPN".into(),
///     text: "PART-1".into(),
///     ..FieldChange::default()
/// };
/// let result = change_fields(&sheet, &[change])?;
/// assert_eq!(result.added, [0]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
/// When the text is not a KiCad schematic, a field has no name, or a name or a text has a line break, a NUL
/// character, or something that KiCad reads as another character, such as `{slash}`.
pub fn change_fields(text: &str, changes: &[FieldChange]) -> Result<FieldsChanged, EditError> {
    change_fields_of(text, changes, &[])
}

/// [`change_fields`] where only the designators count that the parts have in some designs, each named by the
/// ID of its root sheet (see [`design_ids`]). A sheet also keeps those of other projects that it was copied from or is shared with, and
/// another part can have the same one there. They count when no part is in one of the designs.
///
/// # Errors
/// As [`change_fields`].
pub fn change_fields_of(
    text: &str,
    changes: &[FieldChange],
    designs: &[String],
) -> Result<FieldsChanged, EditError> {
    let mut sheet = Sheet::of_designs(text, &root_lists(text)?, designs)?;
    let whole = |t: &str| !t.contains(['\0', '\r', '\n']);
    let bad = changes.iter().enumerate().filter(|(_, c)| {
        !whole(&c.field) || !whole(&c.text) || sheet.read(&c.field, &c.text) != c.text
    });
    let bad: Vec<_> = bad
        .map(|(i, c)| {
            let why = "a field cannot hold this name or text";
            (i, format!("{} of {}: {why}", c.field, c.part))
        })
        .collect();
    if !bad.is_empty() {
        return Err(EditError::Refused(bad));
    }
    let mut out = FieldsChanged::default();
    for (i, change) in changes.iter().enumerate() {
        match sheet.change(change) {
            Ok(Some(added)) => {
                out.changed.push(i);
                out.added.extend(added.then_some(i));
            }
            Ok(None) => out.already.push(i),
            Err(why) => out.conflicts.push((i, why)),
        }
    }
    if out.changed.is_empty() {
        out.bytes = text.as_bytes().to_vec();
        return Ok(out);
    }
    out.bytes = sheet.finish()?.into_bytes();
    out.diagnostics = sheet.diagnostics();
    Ok(out)
}

/// The first file version in which a symbol says whether the circuit simulation leaves it out.
const EXCLUDES: u32 = 20_231_120;

/// Takes parts out of the circuit simulation, or back in, in the text of a `.kicad_sch` file: each change is a designator or
/// `uuid` and whether the simulation leaves the part out. The rest of the text stays as it is, byte for byte, and all units of a
/// part change together. The result has the same form as that of [`change_fields`].
///
/// # Errors
/// When the text is not a KiCad schematic, and [`EditError::TooOld`] for a file from before KiCad 8.
pub fn exclude_from_simulation(
    text: &str,
    changes: &[(String, bool)],
) -> Result<FieldsChanged, EditError> {
    exclude_from_simulation_of(text, changes, &[])
}

/// [`exclude_from_simulation`] for the designators of the given designs, as in [`change_fields_of`].
///
/// # Errors
/// As [`exclude_from_simulation`].
pub fn exclude_from_simulation_of(
    text: &str,
    changes: &[(String, bool)],
    designs: &[String],
) -> Result<FieldsChanged, EditError> {
    let sheet = Sheet::of_designs(text, &root_lists(text)?, designs)?;
    if sheet.version < EXCLUDES {
        return Err(EditError::TooOld {
            version: sheet.version,
            needed: EXCLUDES,
        });
    }
    let mut out = FieldsChanged::default();
    let mut edits = Edits::default();
    let mut done = BTreeSet::new();
    for (i, (name, exclude)) in changes.iter().enumerate() {
        let parts = match sheet.part(name) {
            Ok(parts) => parts,
            Err(why) => {
                out.conflicts.push((i, why));
                continue;
            }
        };
        let mut is_changed = false;
        for part in parts {
            let Some(range) = sheet.parts.get(part).and_then(|p| p.range.clone()) else {
                continue;
            };
            if !done.insert(part) {
                continue;
            }
            let lists = inside(text, &range)?.lists;
            let own = lists.iter().find(|(_, n)| n.is("exclude_from_sim"));
            let now = own.is_some_and(|(_, n)| n.arg_str(0) != Some("no"));
            if now == *exclude {
                continue;
            }
            let new = format!("(exclude_from_sim {})", if *exclude { "yes" } else { "no" });
            match (own, lists.iter().find(|(_, n)| n.is("unit") || n.is("at"))) {
                (Some((range, _)), _) => edits.put(range, new)?,
                (None, Some((before, _))) => {
                    let line = line_after(text, before.end, &new);
                    edits.put(&(before.end..before.end), line)?;
                }
                (None, None) => continue,
            }
            is_changed = true;
            out.diagnostics
                .extend(sheet.shared(part, "part in the simulation"));
        }
        if is_changed {
            out.changed.push(i);
        } else {
            out.already.push(i);
        }
    }
    out.bytes = edits.apply(text).into_bytes();
    Ok(out)
}
