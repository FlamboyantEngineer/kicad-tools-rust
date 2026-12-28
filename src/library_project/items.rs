//! Copying, moving, renaming and deleting symbols and footprints in libraries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::library::{
    LibraryError, LibraryKind, SymbolCopy, TableRow, copy_symbol, put_table_row, remove_symbol,
    rename_footprint, rename_symbol,
};
use crate::sch::{normalize_ids, symbol_id};
use crate::sexpr::{parse, root_lists};
use crate::write::quote;

use super::changes::ChangeSet;
use super::compare::write_plain;
use super::tables::{ResolvedRow, pick};
use super::uses::{Notes, Uses};
use super::{EditOptions, LibraryEdit, LibraryProjectError as Error, LibraryWorkspace, good_name};

/// The most symbols of which each is derived from the next. More is a circle.
const MAX_PARENTS: usize = 100;

/// An item of a library and where it goes. Libraries are named as the project's tables list them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemMove {
    /// The library that has it.
    pub library: String,
    /// Its name there.
    pub name: String,
    /// The library it goes to, which may be the same.
    pub to_library: String,
    /// Its name there.
    pub to_name: String,
}

/// One item and where it goes.
struct Step<'a> {
    from: PathBuf,
    name: &'a str,
    to: Option<Target<'a>>,
}

/// Where an item goes.
struct Target<'a> {
    library: PathBuf,
    real: Option<PathBuf>,
    nickname: &'a str,
    name: &'a str,
}

/// The items of a change, and how to know them in a project.
#[derive(Default)]
struct Steps<'a> {
    all: Vec<Step<'a>>,
    /// The items by the library's place, or by its name when that is not known.
    wanted: BTreeMap<(PathBuf, String), usize>,
    by_name: BTreeSet<(String, String)>,
}

impl<'a> Steps<'a> {
    fn add(
        &mut self,
        row: &ResolvedRow,
        name: &'a str,
        changes: &ChangeSet<'_>,
        to: Option<Target<'a>>,
    ) -> Result<(), Error> {
        let from = row.place(changes)?;
        let real = row.real.clone().unwrap_or_default();
        let key = (real, name.to_owned());
        self.wanted.entry(key).or_insert(self.all.len());
        self.by_name.insert((row.row.name.clone(), name.to_owned()));
        self.all.push(Step { from, name, to });
        Ok(())
    }

    fn of(&self, library: Option<&PathBuf>, item: &str) -> Option<&Step<'a>> {
        let key = (library?.clone(), item.to_owned());
        self.all.get(*self.wanted.get(&key)?)
    }

    fn fits(&self, row: &ResolvedRow, item: &str) -> bool {
        self.of(row.real.as_ref(), item).is_some()
            || (row.path.is_none()
                && self
                    .by_name
                    .contains(&(row.row.name.clone(), item.to_owned())))
    }
}

impl<'f> LibraryWorkspace<'f> {
    /// Copies items to other libraries or names. With `update_uses` the designs use the copies from then on.
    ///
    /// # Errors
    /// When an item is missing or its new name taken, a derived symbol would come under another parent, a design
    /// with unsaved changes would have to follow, and as [`Self::ready`].
    pub fn copy_items(
        &self,
        kind: LibraryKind,
        items: &[ItemMove],
        update_uses: bool,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        self.transfer(kind, items, true, update_uses, options)
    }

    /// Moves items to other libraries or names, which is how to rename one. With `update_uses` the designs
    /// follow; without it they lose the items.
    ///
    /// # Errors
    /// As [`Self::copy_items`].
    pub fn move_items(
        &self,
        kind: LibraryKind,
        items: &[ItemMove],
        update_uses: bool,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        self.transfer(kind, items, false, update_uses, options)
    }

    /// Deletes items, each a library and a name in it.
    ///
    /// # Errors
    /// When one is missing, designs still use it or that cannot be told, unless `options` ignore that, and as
    /// [`Self::ready`].
    pub fn delete_items(
        &self,
        kind: LibraryKind,
        items: &[(&str, &str)],
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let mut changes = self.changes();
        let known = self.rows_in(Some(self.folder()), kind, &changes)?;
        let mut steps = Steps::default();
        for (library, name) in items {
            steps.add(pick(&known, library)?, name, &changes, None)?;
        }
        if steps.all.is_empty() {
            return Err(Error::NoItems);
        }
        if !options.ignore_uses {
            self.refuse_used(kind, &|r, item| steps.fits(r, item))?;
        }
        self.carry_out(kind, &steps.all, false, &mut changes)?;
        self.ready(changes, options)
    }

    fn transfer(
        &self,
        kind: LibraryKind,
        items: &[ItemMove],
        copy: bool,
        update_uses: bool,
        options: EditOptions,
    ) -> Result<LibraryEdit<'f>, Error> {
        let mut changes = self.changes();
        let known = self.rows_in(Some(self.folder()), kind, &changes)?;
        let mut steps = Steps::default();
        for item in items {
            let row = pick(&known, &item.library)?;
            row.place(&changes)?;
            let target = pick(&known, &item.to_library)?;
            let to = Target {
                library: target.place(&changes)?,
                real: target.real.clone(),
                nickname: &item.to_library,
                name: good_name(&item.to_name)?,
            };
            steps.add(row, &item.name, &changes, Some(to))?;
        }
        if steps.all.is_empty() {
            return Err(Error::NoItems);
        }
        if !update_uses {
            self.carry_out(kind, &steps.all, copy, &mut changes)?;
            return self.ready(changes, options);
        }
        let fits = |r: &ResolvedRow, item: &str| steps.fits(r, item);
        self.refuse_unsaved(kind, &fits)?;
        let uses = self.uses_in(kind, &changes, &fits)?;
        self.carry_out(kind, &steps.all, copy, &mut changes)?;
        let mut notes = Notes::default();
        let count = self.follow_items(kind, &steps, &uses, &mut changes, &mut notes)?;
        notes.not_searched(uses.missed);
        let mut edit = self.ready(changes, options)?;
        edit.diagnostics.splice(0..0, notes.list());
        edit.files_with_uses = Some(count);
        Ok(edit)
    }

    /// Gives the designs the new ids. A project that uses an item gets the library it went to.
    fn follow_items(
        &self,
        kind: LibraryKind,
        steps: &Steps<'_>,
        uses: &Uses,
        changes: &mut ChangeSet<'f>,
        notes: &mut Notes,
    ) -> Result<usize, Error> {
        let mut contexts = self.contexts(kind, changes)?;
        for of in &uses.all {
            let item = of.link.id.split_once(':').map_or("", |(_, i)| i);
            let step = steps.of(of.library.as_ref(), item);
            let to = step.and_then(|s| s.to.as_ref());
            let context = of.project.and_then(|at| contexts.get_mut(at));
            let (Some(to), Some(context)) = (to, context) else {
                continue;
            };
            let Some(project) = &context.project else {
                continue;
            };
            let listed = |r: &ResolvedRow| !r.is_table && r.real == to.real;
            if context.rows.iter().any(listed) {
                continue;
            }
            let table = project.join(kind.table_name());
            let row = TableRow::new(to.nickname, Self::uri_of(&to.library, false, project));
            let clash = context.rows.iter().any(|r| r.row.name == to.nickname);
            let text = changes.text(&table)?;
            let new = put_table_row(text.as_deref(), kind, &row);
            let new = new.map_err(|e| Error::library(table.display(), e))?;
            let (Some(new), false) = (new, clash) else {
                return Err(Error::OtherLibrary {
                    project: project.clone(),
                    name: to.nickname.to_owned(),
                });
            };
            changes.write(&table, new);
            context.rows = self.rows_in(Some(project), kind, changes)?;
        }
        let new_id = |r: &ResolvedRow, item: &str, rows: &[ResolvedRow]| {
            let to = steps.of(r.real.as_ref(), item)?.to.as_ref()?;
            let mut rows = rows.iter().filter(|r| !r.is_table);
            let row = rows.find(|r| r.real == to.real);
            Some(row.map(|r| format!("{}:{}", r.row.name, to.name)))
        };
        self.follow(kind, changes, &contexts, &new_id, notes)
    }

    fn carry_out(
        &self,
        kind: LibraryKind,
        steps: &[Step<'_>],
        copy: bool,
        changes: &mut ChangeSet<'f>,
    ) -> Result<(), Error> {
        match kind {
            LibraryKind::Symbol => self.symbols(steps, copy, changes),
            LibraryKind::Footprint => footprints(steps, copy, changes),
        }
    }

    /// The library that has a symbol: the file, or in a folder of KiCad's own the symbol's file.
    fn source(&self, changes: &ChangeSet<'f>, library: &Path, name: &str) -> Result<String, Error> {
        if self.is_folder(library) {
            changes.needs_text(&library.join(format!("{}.kicad_sym", good_name(name)?)))
        } else {
            changes.needs_text(library)
        }
    }

    /// The steps with the number of symbols each is derived from. A symbol that others are derived from goes
    /// first where it is added, and last where it goes.
    fn in_order<'s, 'a>(
        &self,
        steps: &'s [Step<'a>],
        changes: &ChangeSet<'f>,
    ) -> Result<Vec<&'s Step<'a>>, Error> {
        let mut known: BTreeMap<&Path, BTreeMap<String, String>> = BTreeMap::new();
        let mut order = Vec::new();
        for step in steps {
            let library = step.from.as_path();
            let is_new = !known.contains_key(library);
            let known = known.entry(library).or_default();
            if self.is_folder(library) {
                let mut name = step.name.to_owned();
                for _ in 0..MAX_PARENTS {
                    if known.contains_key(&name) {
                        break;
                    }
                    let Ok(text) = self.source(changes, library, &name) else {
                        break;
                    };
                    let Some(base) = bases(&text, library)?.remove(&*symbol_id(&name)) else {
                        break;
                    };
                    known.insert(name, base.clone());
                    name = base;
                }
            } else if is_new {
                *known = bases(&self.source(changes, library, step.name)?, library)?;
            }
            let mut deep = 0;
            let mut name = step.name;
            while let Some(base) = known.get(name).filter(|_| deep < MAX_PARENTS) {
                deep += 1;
                name = base;
            }
            order.push((deep, step));
        }
        order.sort_by_key(|(deep, _)| *deep);
        Ok(order.into_iter().map(|(_, step)| step).collect())
    }

    fn symbols(
        &self,
        steps: &[Step<'_>],
        copy: bool,
        changes: &mut ChangeSet<'f>,
    ) -> Result<(), Error> {
        let order = self.in_order(steps, changes)?;
        // The new names of what was added, by its old place and the library it is in now.
        let mut added: BTreeMap<(&Path, &str, &Path), &str> = BTreeMap::new();
        for step in &order {
            let Some(to) = &step.to else { continue };
            let (from, name, target) = (step.from.as_path(), step.name, to.library.as_path());
            if self.is_folder(target) {
                return Err(Error::FolderOfSymbols(target.to_owned()));
            }
            let mut text = self.source(changes, from, name)?;
            let failed = |e| Error::library(name, e);
            let new = if !copy && from == target {
                rename_symbol(&text, name, to.name)
            } else {
                if let Some(base) = bases(&text, from)?.remove(&*symbol_id(name)) {
                    match added.get(&(from, base.as_str(), target)) {
                        Some(new) if *new != base => {
                            text = with_parent(&text, name, new).map_err(failed)?;
                        }
                        None if from != target => self.same_parent(changes, from, target, &base)?,
                        _ => {}
                    }
                }
                added.insert((from, name, target), to.name);
                copy_symbol(&SymbolCopy {
                    from: &text,
                    name,
                    into: Some(&self.source(changes, target, to.name)?),
                    new_name: to.name,
                })
            };
            changes.write(target, new.map_err(failed)?);
        }
        for step in order.iter().rev() {
            let (from, name) = (&step.from, step.name);
            if copy || step.to.as_ref().is_some_and(|to| to.library == *from) {
                continue;
            }
            if self.is_folder(from) {
                return Err(Error::FolderOfSymbols(from.clone()));
            }
            let new = remove_symbol(&self.source(changes, from, name)?, name);
            changes.write(from, new.map_err(|e| Error::library(name, e))?);
        }
        Ok(())
    }

    /// Refuses another symbol by the name of a parent: what is derived from it would become another part.
    fn same_parent(
        &self,
        changes: &ChangeSet<'f>,
        from: &Path,
        to: &Path,
        name: &str,
    ) -> Result<(), Error> {
        let read = |library: &Path, name: &str| {
            let text = self.source(changes, library, name)?;
            let mut root = parse(&text).map_err(|e| Error::library(library.display(), e))?;
            normalize_ids(&mut root);
            let name = &*symbol_id(name);
            let found = root
                .children("symbol")
                .filter(|s| s.arg_str(0) == Some(name));
            Ok::<_, Error>(found.last().map(|s| {
                let mut out = String::new();
                write_plain(s, &mut out);
                (out, s.value("extends").map(str::to_owned))
            }))
        };
        let mut name = name.to_owned();
        for _ in 0..MAX_PARENTS {
            // A parent that is not there is for the copy to report.
            let (Some((ours, base)), Some((theirs, _))) = (read(from, &name)?, read(to, &name)?)
            else {
                return Ok(());
            };
            if ours != theirs {
                return Err(Error::OtherParent {
                    library: to.to_owned(),
                    name,
                });
            }
            let Some(base) = base else { return Ok(()) };
            name = base;
        }
        Ok(())
    }
}

/// The symbol a derived one is derived from.
fn bases(text: &str, library: &Path) -> Result<BTreeMap<String, String>, Error> {
    let mut root = parse(text).map_err(|e| Error::library(library.display(), e))?;
    normalize_ids(&mut root);
    let symbols = root.children("symbol");
    Ok(symbols
        .filter_map(|s| Some((s.arg_str(0)?.to_owned(), s.value("extends")?.to_owned())))
        .collect())
}

/// `text` with another symbol for `name` to be derived from.
fn with_parent(text: &str, name: &str, parent: &str) -> Result<String, LibraryError> {
    let missing = || LibraryError::Missing(name.to_owned());
    let mut symbols = root_lists(text)?.lists.into_iter();
    let named = |id: &str| symbol_id(id) == symbol_id(name);
    let symbol = symbols.rfind(|(_, n)| n.is("symbol") && n.arg_str(0).is_some_and(named));
    let (symbol, _) = symbol.ok_or_else(missing)?;
    let mut inner = root_lists(&text[symbol.clone()])?.lists.into_iter();
    let place = inner.find(|(_, n)| n.is("extends"));
    let (place, _) = place.ok_or_else(missing)?;
    Ok(format!(
        "{}(extends {}){}",
        &text[..symbol.start + place.start],
        quote(parent),
        &text[symbol.start + place.end..]
    ))
}

fn footprints(steps: &[Step<'_>], copy: bool, changes: &mut ChangeSet<'_>) -> Result<(), Error> {
    let file = |library: &Path, name: &str| library.join(format!("{name}.kicad_mod"));
    for step in steps {
        let from = file(&step.from, good_name(step.name)?);
        let text = changes.needs_text(&from)?;
        if let Some(target) = &step.to {
            let to = file(&target.library, target.name);
            if changes.exists(&to) {
                return Err(Error::Exists(to));
            }
            let new = rename_footprint(&text, target.name);
            let new = new.map_err(|e| Error::library(from.display(), e))?;
            changes.write(&to, new);
        }
        if !copy {
            changes.delete(&from);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_are_no_file_names_are_refused() {
        assert!(good_name("R_0603 1.6x0.8").is_ok());
        for bad in ["", " ", "a/b", "a:b", "..\\x", "a\n"] {
            assert!(good_name(bad).is_err(), "{bad:?}");
        }
    }
}
