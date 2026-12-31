//! New hierarchical sheets, and copies of whole ones.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::super::geometry::{Motion, point, try_transform};
use super::super::proto::Message;
use super::super::{ApiError, Schematic, Sheet, item_id, nm, vector};
use super::files::{inside, plain, real};
use super::items::types;
use super::step::{on_document, vector_nm};
use super::symbols::{Placed, reference, set_field, split_reference, with_library_ids};
use super::{Step, invalid};

/// A sheet with a file of its own.
#[derive(Debug, Clone, Copy)]
pub struct NewSheet<'a> {
    /// Its name.
    pub name: &'a str,
    /// A `.kicad_sch` file that is not there yet, from the project's folder.
    pub file: &'a str,
    /// The place of its symbol.
    pub at: [i64; 2],
}

/// What a copy has that is not as in the first sheet.
#[derive(Debug, Clone, Default)]
pub struct CopyOptions<'a> {
    /// Added to the number of each reference, such as 100: `R5` becomes `R105`. Without it, the next hundred
    /// that is free.
    pub reference_offset: Option<u32>,
    /// New texts for labels and sheet pins, by their text.
    pub rename_nets: BTreeMap<&'a str, &'a str>,
}

/// What [`copy_sheet`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct CopiedSheet {
    /// Whether the schematic was changed: not in a dry run.
    pub applied: bool,
    /// The symbol of the new sheet.
    pub sheet: Option<Message>,
    /// How many items it holds.
    pub items: usize,
    /// The new references by the old ones.
    pub references: BTreeMap<String, String>,
}

/// The sheet that a new symbol on `parent` stands for.
pub(super) fn below(
    schematic: &Schematic,
    parent: &Sheet,
    symbol: &Message,
) -> Result<Sheet, ApiError> {
    let path = format!("{}/{}", parent.path, item_id(symbol));
    let sheet = schematic.sheets()?.into_iter().find(|s| s.path == path);
    sheet.ok_or_else(|| invalid("KiCad does not list the new sheet"))
}

/// The sheets' files, for the checks a new sheet or a change of a file needs.
pub(in crate::live) struct SheetFiles {
    folder: PathBuf,
    /// Each sheet's file from the project's folder, or an absolute path outside of it.
    of: Vec<PathBuf>,
    /// The files that this call gives to new sheets.
    new: BTreeSet<String>,
}

impl SheetFiles {
    pub(in crate::live) fn new(schematic: &Schematic, sheets: &[Sheet]) -> Self {
        let folder = plain(&schematic.folder());
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut of = Vec::new();
        for sheet in sheets {
            // A sheet's file is named from its parent's folder.
            folders.truncate(sheet.depth);
            let base = folders.last().cloned().unwrap_or_default();
            let name = sheet.file.replace('\\', "/");
            let file = match name.strip_prefix("${KIPRJMOD}/") {
                Some(inside) => plain(Path::new(inside)),
                None => plain(&folder.join(base).join(&name)),
            };
            let file = match file.strip_prefix(&folder) {
                Ok(inside) => inside.to_owned(),
                Err(_) => file,
            };
            folders.push(file.parent().map(PathBuf::from).unwrap_or_default());
            of.push(file);
        }
        Self {
            folder,
            of,
            new: BTreeSet::new(),
        }
    }

    /// The file of a sheet.
    pub(in crate::live) fn path(&self, sheet: usize) -> PathBuf {
        self.folder.join(&self.of[sheet])
    }

    /// What two names of one file have in common. Case does not count, as on Windows and macOS.
    fn key(&self, path: &Path) -> String {
        real(&self.folder.join(path))
            .to_string_lossy()
            .to_lowercase()
    }

    /// What the file of a sheet has in common with other names of it.
    #[cfg(feature = "live-tools")]
    pub(in crate::live) fn key_of(&self, sheet: usize) -> String {
        self.key(&self.of[sheet])
    }

    pub(super) fn same(&self, one: usize, other: usize) -> bool {
        self.key(&self.of[one]) == self.key(&self.of[other])
    }

    /// Whether other sheets use the same file.
    pub(in crate::live) fn is_shared(&self, sheet: usize) -> bool {
        (0..self.of.len()).any(|s| s != sheet && self.same(s, sheet))
    }

    /// Checks that a new sheet below `parent` can have this file, named from the project's folder, and
    /// returns the name for its symbol, from the parent's folder. KiCad gives a sheet whose file
    /// another one uses an empty page of its own, and saving it would overwrite that file.
    pub(in crate::live) fn new_file(
        &mut self,
        parent: usize,
        given: &str,
    ) -> Result<String, ApiError> {
        let name = given.replace('\\', "/");
        let mut parts = Path::new(&name).components();
        let below = |c| matches!(c, Component::Normal(_) | Component::CurDir);
        if name.is_empty() || !parts.all(below) {
            return Err(invalid(format!(
                "{name} is not a path inside the project's folder"
            )));
        }
        let path = self.folder.join(plain(Path::new(&name)));
        let ends = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("kicad_sch"));
        if !ends || name.ends_with('/') {
            return Err(invalid(format!("{given} is not a .kicad_sch file")));
        }
        if !inside(&self.folder, &path) {
            return Err(invalid(format!(
                "{given} is outside the project's folder: a link leads there"
            )));
        }
        // A link that leads nowhere counts as well.
        let there = |path: &Path| {
            !std::fs::symlink_metadata(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        };
        let key = self.key(&path);
        if there(&path) || self.of.iter().any(|f| self.key(f) == key) {
            return Err(invalid(format!(
                "{given} exists already: a new sheet needs a new file"
            )));
        }
        let file = path.strip_prefix(&self.folder).unwrap_or(&path);
        let from = self.of[parent].parent().unwrap_or(Path::new(""));
        if from.is_absolute() {
            return Err(invalid("the parent sheet's file is outside the project"));
        }
        // The same name from the parent's folder: it is not clear which one is meant.
        let other = self.folder.join(from).join(&name);
        if !from.as_os_str().is_empty() && !file.starts_with(from) && there(&other) {
            return Err(invalid(format!(
                "{given} is named from the project's folder, and {} has a file of that name: \
                 a new sheet needs a new file",
                from.display()
            )));
        }
        if !self.new.insert(key) {
            return Err(invalid(format!("{given} is given twice")));
        }
        Ok(from_folder(from, file))
    }
}

/// How a file is named from a folder, both of them named from the project's folder.
fn from_folder(folder: &Path, file: &Path) -> String {
    let text = |c: Component| c.as_os_str().to_string_lossy().into_owned();
    let (folder, file): (Vec<_>, Vec<_>) = (
        folder.components().map(text).collect(),
        file.components().map(text).collect(),
    );
    let common = folder.iter().zip(&file).take_while(|(a, b)| a == b).count();
    let up = vec!["..".to_owned(); folder.len() - common];
    [up, file[common..].to_vec()].concat().join("/")
}

/// Checks the name of a new sheet below `parent`. The names of the sheets are in the names of the nets,
/// so two of one name would join their nets by name.
pub(in crate::live) fn sheet_name(
    sheets: &[Sheet],
    parent: &Sheet,
    name: &str,
) -> Result<(), ApiError> {
    if name.trim().is_empty() || name.contains(|c: char| c == '/' || c.is_control()) {
        return Err(invalid(format!(
            "{name:?} is not a sheet's name: it is empty or has a slash or a line break"
        )));
    }
    let below = |s: &Sheet| {
        let rest = s.path.strip_prefix(&*parent.path);
        rest.and_then(|r| r.strip_prefix('/'))
            .is_some_and(|r| !r.contains('/'))
    };
    if sheets.iter().any(|s| below(s) && s.name == name) {
        return Err(invalid(format!(
            "there is a sheet {name} below {} already",
            parent.names
        )));
    }
    Ok(())
}

/// Says that a second undo step failed after the first one was made, and takes the new sheet away
/// again. When KiCad may have made the change all the same, the sheet stays: it may hold the parts.
pub(in crate::live) fn without_sheet(on: &Schematic, id: &str, e: ApiError) -> ApiError {
    if e.is_uncertain() {
        return e;
    }
    match on.commit("Remove the empty sheet", |s| s.delete(&[id])) {
        Ok(()) => e,
        Err(more) => invalid(format!("{e}; the new, empty sheet is still there: {more}")),
    }
}

pub(in crate::live) fn sheet_symbol(
    name: &str,
    file: &str,
    [x, y]: [i64; 2],
    [w, h]: [i64; 2],
) -> Message {
    let field = |text: &str, y: i64, vertical: &str| {
        Message::new("schematic.types.SchematicField")
            .with("text.text", text)
            .with("text.position", vector_nm([x, y]))
            .with("text.attributes.size", vector(1.27, 1.27))
            .with("text.attributes.horizontal_alignment", "HA_LEFT")
            .with("text.attributes.vertical_alignment", vertical)
            .with("text.attributes.visible", true)
            .with("visible", true)
    };
    Message::new("schematic.types.SheetSymbol")
        .with("position", vector_nm([x, y]))
        .with("size", vector_nm([w, h]))
        .with("border_stroke.width.value_nm", nm(0.1524))
        .with("border_stroke.style", "SLS_SOLID")
        .with(
            "name_field",
            field(name, y - 700_000, "VA_BOTTOM").with("name", "Sheetname"),
        )
        .with(
            "filename_field",
            field(file, y + h + 600_000, "VA_TOP").with("name", "Sheetfile"),
        )
}

/// The largest number to add to a reference.
#[cfg(feature = "live-tools")]
pub(in crate::live) const MAX_OFFSET: u32 = 1_000_000_000;

/// `R5` as `R105`.
fn shifted(reference: &str, offset: u32) -> Option<String> {
    let (prefix, number) = split_reference(reference)?;
    Some(format!("{prefix}{}", number.saturating_add(offset)))
}

/// The number to add to references so that none is used twice.
pub(in crate::live) fn offset(
    asked: Option<u32>,
    references: &[&str],
    taken: &BTreeSet<&str>,
) -> Result<u32, ApiError> {
    let real = || references.iter().filter(|r| !r.starts_with('#'));
    let free = |offset: u32| {
        let new = real().filter_map(|r| shifted(r, offset));
        new.into_iter().all(|r| !taken.contains(r.as_str()))
    };
    match asked {
        Some(offset) if free(offset) => Ok(offset),
        Some(offset) => Err(invalid(format!(
            "with the offset {offset} a reference would be used twice"
        ))),
        None => Ok((1..1000)
            .map(|n| n * 100)
            .find(|n| free(*n))
            .unwrap_or(100_000)),
    }
}

/// Copies a sheet and all it holds into a new sheet, in two undo steps: the sheet, then what is on it. Power
/// symbols get the next free numbers.
///
/// # Errors
/// For a root sheet and one that has sheets inside, when a name, a file or a reference is in use or no
/// label has a name that is to change, and as [`Document::commit`](super::super::Document::commit).
pub fn copy_sheet(
    schematic: &Schematic,
    source: &str,
    new: &NewSheet,
    options: &CopyOptions,
    step: &Step,
) -> Result<CopiedSheet, ApiError> {
    let placed = Placed::read(schematic.clone())?;
    let source = placed.sheet(Some(source))?;
    let from = &placed.sheets[source];
    if from.depth == 0 {
        return Err(invalid("a root sheet cannot be copied"));
    }
    if placed
        .sheets
        .iter()
        .any(|s| s.depth > from.depth && s.path.starts_with(&from.path))
    {
        return Err(invalid(format!(
            "{} has sheets inside; copy those one by one",
            from.names
        )));
    }
    let NewSheet { name, file, at } = *new;
    let [x, y] = on_document("the place of the new sheet", at)?;
    let (parent, own) = from.path.rsplit_once('/').unwrap_or_default();
    let parent = placed.sheets.iter().find(|s| s.path == parent);
    let parent = parent.ok_or_else(|| invalid("the sheet has no parent"))?;
    sheet_name(&placed.sheets, parent, name)?;
    let above = placed.sheets.iter().position(|s| s.path == parent.path);
    let mut files = SheetFiles::new(schematic, &placed.sheets);
    let file = files.new_file(above.unwrap_or(0), file)?;
    let mut symbol = schematic
        .items_by_id(&[own])?
        .pop()
        .ok_or_else(|| invalid("KiCad does not give the sheet's symbol"))?;
    let [ox, oy] = symbol.message("position").map(point).unwrap_or_default();
    let shift = [x - ox, y - oy];
    let motion = Motion {
        center: [0, 0],
        angle: 0.0,
        shift,
    };
    try_transform(&mut symbol, &motion)?;
    symbol.clear("id").clear("path").clear("page_number");
    symbol
        .set("name_field.text.text", name)
        .set("filename_field.text.text", file);
    let rename = &options.rename_nets;
    if let Some((old, _)) = rename.iter().find(|(_, new)| new.trim().is_empty()) {
        return Err(invalid(format!("rename_nets gives {old} no name")));
    }
    let mut unused: BTreeSet<&str> = rename.keys().copied().collect();
    let mut renamed = |old: &str| {
        unused.remove(old);
        rename.get(old).copied()
    };
    for pin in symbol.messages_mut("pins") {
        pin.clear("id");
        // The pin goes with the hierarchical label of its name.
        if let Some(new) = renamed(pin.text("text.text")) {
            pin.set("text.text", new);
        }
    }

    let on_source: Vec<_> = placed
        .symbols
        .iter()
        .filter(|(s, _)| *s == source)
        .map(|(_, s)| s)
        .collect();
    let mut highest = placed.highest();
    let taken: BTreeSet<_> = placed.symbols.iter().map(|(_, s)| reference(s)).collect();
    let on_it: Vec<_> = on_source.iter().map(|s| reference(s)).collect();
    let offset = offset(options.reference_offset, &on_it, &taken)?;
    let types: Vec<_> = types(&[], false)?
        .into_iter()
        .filter(|t| !["KOT_SCH_GROUP", "KOT_SCH_SHEET"].contains(t))
        .collect();
    let mut items = schematic.on(from).items(&types)?;
    with_library_ids(schematic, &mut items)?;
    let mut references = BTreeMap::new();
    for item in &mut items {
        item.clear("id");
        match item.kind() {
            "SchematicSymbolInstance" => {
                item.clear("path");
                let old = reference(item).to_owned();
                let new = match split_reference(&old) {
                    Some((prefix, _)) if prefix.starts_with('#') => {
                        let next = highest.entry(prefix.to_owned()).or_insert(0);
                        *next = next.saturating_add(1);
                        format!("{prefix}{next:02}")
                    }
                    _ => {
                        let new = shifted(&old, offset).unwrap_or_else(|| old.clone());
                        references.insert(old, new.clone());
                        new
                    }
                };
                set_field(item, "Reference", Some(&new))?;
            }
            "LocalLabel" | "GlobalLabel" | "HierarchicalLabel" => {
                if let Some(new) = renamed(item.text("text.text")) {
                    item.set("text.text", new);
                }
            }
            _ => {}
        }
    }
    if !unused.is_empty() {
        let unused: Vec<_> = unused.into_iter().collect();
        return Err(invalid(format!(
            "rename_nets: {} has no label {}",
            from.names,
            unused.join(" ")
        )));
    }
    let made = step.make(schematic, "Copy sheet", || {
        schematic.on(parent).create(&[symbol])
    })?;
    let mut report = CopiedSheet {
        applied: false,
        sheet: None,
        items: items.len(),
        references,
    };
    if step.dry_run {
        return Ok(report);
    }
    let made = made.into_iter().next();
    let made = made.ok_or_else(|| invalid("KiCad does not give the new sheet"))?;
    let filled = below(schematic, parent, &made).and_then(|sheet| {
        schematic
            .on(&sheet)
            .commit("Copy sheet: contents", |s| s.create(&items))
    });
    if let Err(e) = filled {
        // An empty sheet is not what was asked for.
        return Err(without_sheet(schematic, item_id(&made), e));
    }
    report.applied = true;
    report.sheet = Some(made);
    Ok(report)
}
