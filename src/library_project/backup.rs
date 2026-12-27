//! Making the changes on disk, the backups of what was there, and bringing it back.

use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::Json;

use super::LibraryProjectError as Error;
use super::changes::{ChangeSet, digest};
use super::files::{Disk, LibraryFiles, plain};

/// The list of the files in the folder of a backup.
const LIST: &str = "backup.json";

fn read(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    Disk.read(path).map_err(|e| Error::io(path, e))
}

/// Removing `..` after a link can change which project a backup belongs to.
/// Compare the directories before looking at a file, which may itself be a link.
fn backup_path(path: &Path) -> Result<PathBuf, Error> {
    if let Some(up) = path
        .ancestors()
        .find(|p| p.components().next_back() == Some(Component::ParentDir))
        && Disk.real(up) != Disk.real(&plain(up))
    {
        let why = format!("{} changes place when removing ..", path.display());
        return Err(Error::BadBackup(why));
    }
    Ok(plain(path))
}

/// A workspace resolves its root, but callers may use a link or a Windows short name.
/// Strip only a project prefix so a link outside the project pointing in cannot pass for a local file.
fn project_name<'p>(path: &'p Path, project: &Path, real: &Path) -> Option<&'p Path> {
    path.strip_prefix(project)
        .or_else(|_| path.strip_prefix(real))
        .ok()
}

/// Whether a file is in the project's folder, by its path and where links lead.
pub(crate) fn inside(project: &Path, path: &Path) -> bool {
    let (project, path) = (plain(project), plain(path));
    let real = Disk.real(&project);
    project_name(&path, &project, &real).is_some() && Disk.real(&path).starts_with(real)
}

/// Where the old files of changes are kept: a folder with one folder for each backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backups {
    project: PathBuf,
    folder: PathBuf,
}

/// One backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    /// The name of its folder, to restore it by.
    pub name: String,
    /// What the change was called.
    pub title: String,
    /// When it was made, in seconds since 1970.
    pub time: u64,
    /// How many files it has.
    pub files: usize,
}

/// What a restore may do that it otherwise refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestoreOptions {
    /// Bring back files that changed after the backup, which loses those changes, and files outside the
    /// project's folder.
    pub force: bool,
    /// Bring back files outside the project's folder. In a project that was copied they belong to the
    /// first one.
    pub outside: bool,
}

/// What a file on disk was and where it is.
struct Old {
    /// The file to write or remove.
    target: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl Backups {
    /// The backups of the project in the folder `project`, kept in `folder`. That is any folder, such as
    /// `library-backups` in the project's. Files of the project are named from the project's folder, so that a
    /// backup stays right in a project that is moved or copied with it.
    pub fn new(project: impl Into<PathBuf>, folder: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            folder: folder.into(),
        }
    }

    /// The backups, the newest first. A folder that holds none is left out.
    pub fn list(&self) -> Vec<Backup> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten();
        let mut out: Vec<_> = entries
            .flatten()
            .filter_map(|e| {
                let about = about(&e.path()).ok()?;
                Some(Backup {
                    name: e.file_name().to_string_lossy().into_owned(),
                    title: text(&about, "title").unwrap_or_default().to_owned(),
                    time: about.get("time").and_then(Json::as_f64).unwrap_or(0.0) as u64,
                    files: list(&about, "files").len(),
                })
            })
            .collect();
        out.sort_by_key(|b| {
            let number = b.name.split_once('-');
            let number = number.and_then(|(_, n)| n.parse::<u64>().ok());
            std::cmp::Reverse((b.time, number))
        });
        out
    }

    /// The changes that bring back the files of a backup, to apply as any others.
    ///
    /// # Errors
    /// When there is no such backup or it is damaged, when a file is no longer as the change left it, and when
    /// one is outside the project's folder. `options` allows the last two.
    pub fn restore(
        &self,
        name: &str,
        options: RestoreOptions,
    ) -> Result<ChangeSet<'static>, Error> {
        let project = backup_path(&self.project)?;
        if !self.list().iter().any(|b| b.name == name) {
            return Err(Error::NoBackup(name.to_owned()));
        }
        let backup = self.folder.join(name);
        let about = about(&backup)?;
        let mut changes = ChangeSet::new(&Disk);
        let allowed = |path: &Path, within: bool| {
            if within || options.force || options.outside {
                return Ok(());
            }
            Err(Error::BackupOutside {
                path: path.to_owned(),
                project: self.project.clone(),
            })
        };
        for file in list(&about, "files") {
            let (path, within) = Self::place(&project, file)?;
            allowed(&path, within)?;
            let now = changes.bytes(&path)?;
            if !options.force && now.as_deref().map(digest).as_deref() != text(file, "after") {
                return Err(Error::ChangedSinceBackup(path));
            }
            if matches!(file.get("before"), None | Some(Json::Null)) {
                changes.delete(&path);
                continue;
            }
            let kept = text(file, "before").unwrap_or_default();
            if kept.is_empty() || !kept.bytes().all(|b| b.is_ascii_digit()) {
                let why = format!("the backup keeps no file as {kept:?}");
                return Err(Error::BadBackup(why));
            }
            let from = backup.join(kept);
            let old = read(&from)?;
            changes.write(&path, old.ok_or(Error::Missing(from))?);
        }
        for folder in list(&about, "folders") {
            let (path, within) = Self::place(&project, folder)?;
            allowed(&path, within)?;
            if is_true(folder, "made") {
                changes.remove_folder(&path);
            } else if !path.exists() {
                changes.make_folder(&path);
            }
        }
        Ok(changes)
    }

    /// Where a file of a backup belongs, and whether that is certainly in this project's folder.
    fn place(project: &Path, file: &Json) -> Result<(PathBuf, bool), Error> {
        let given = text(file, "path").unwrap_or_default();
        let path = Path::new(given);
        if path.is_absolute() {
            // Backups made before names were relative have the project's own files like this too.
            let path = backup_path(path)?;
            let known = inside(project, &path);
            return Ok((path, known));
        }
        let normal = path.components().all(|c| matches!(c, Component::Normal(_)));
        if given.is_empty() || !normal || is_true(file, "outside") {
            let why = format!("the backup names no file with {given:?}");
            return Err(Error::BadBackup(why));
        }
        let path = project.join(path);
        let known = inside(project, &path);
        Ok((path, known))
    }

    /// Copies the old files into a new folder and lists them there. Returns its name.
    fn keep(&self, changes: &ChangeSet<'_>, title: &str, before: &[Old]) -> Result<String, Error> {
        let project = backup_path(&self.project)?;
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let seconds = since.map_or(0, |d| d.as_secs());
        fs::create_dir_all(&self.folder).map_err(|e| Error::io(&self.folder, e))?;
        let (name, backup) = (0..)
            .map(|n| format!("{seconds}-{n}"))
            .map(|name| (self.folder.join(&name), name))
            .find_map(|(folder, name)| match fs::create_dir(&folder) {
                Ok(()) => Some(Ok((name, folder))),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(Error::io(folder, e))),
            })
            .expect("the numbers do not end")?;
        match Self::fill(&project, changes, &backup, title, seconds, before) {
            Ok(()) => Ok(name),
            Err(e) => {
                let _ = fs::remove_dir_all(&backup);
                Err(e)
            }
        }
    }

    fn fill(
        project: &Path,
        changes: &ChangeSet<'_>,
        backup: &Path,
        title: &str,
        seconds: u64,
        before: &[Old],
    ) -> Result<(), Error> {
        let real = Disk.real(project);
        let named = |path: &Path| {
            let path = backup_path(path)?;
            let (path, outside) = match project_name(&path, project, &real) {
                Some(within) => (within, false),
                None => (&*path, true),
            };
            let name = path.to_str();
            let name = name.ok_or_else(|| Error::NameNotUtf8(path.to_owned()))?;
            Ok::<_, Error>(format!(
                "\"path\": {}, \"outside\": {outside}",
                quoted(name)
            ))
        };
        let mut files = Vec::new();
        for (i, ((path, new), old)) in changes.files.iter().zip(before).enumerate() {
            let mut kept = "null".to_owned();
            if let Some(old) = &old.bytes {
                let to = backup.join(i.to_string());
                fs::write(&to, old).map_err(|e| Error::io(to, e))?;
                kept = format!("\"{i}\"");
            }
            let after = new.as_deref().map(digest);
            let after = after.map_or("null".to_owned(), |d| quoted(&d));
            let name = named(path)?;
            files.push(format!("{name}, \"before\": {kept}, \"after\": {after}"));
        }
        // The folders that the changes make, and those they remove.
        let mut made: Vec<_> = Vec::new();
        for folder in &changes.folders {
            new_folders(folder, &mut made);
        }
        for (new, old) in changes.files.values().zip(before) {
            if let (Some(_), Some(folder)) = (new, old.target.parent()) {
                new_folders(folder, &mut made);
            }
        }
        made.sort();
        made.dedup();
        let made = made.iter().map(|f| (f, true));
        let gone = changes.gone.iter().filter(|f| f.is_dir());
        let folders = made.chain(gone.map(|f| (f, false)));
        let folders = folders.map(|(f, made)| Ok(format!("{}, \"made\": {made}", named(f)?)));
        let folders = folders.collect::<Result<Vec<_>, Error>>()?;
        let mut about = format!("{{\n  \"title\": {},\n  \"time\": {seconds}", quoted(title));
        for (key, rows) in [("files", files), ("folders", folders)] {
            let _ = write!(about, ",\n  \"{key}\": [");
            for (i, row) in rows.iter().enumerate() {
                let comma = if i == 0 { "" } else { "," };
                let _ = write!(about, "{comma}\n    {{ {row} }}");
            }
            about += "\n  ]";
        }
        about += "\n}\n";
        let to = backup.join(LIST);
        fs::write(&to, about).map_err(|e| Error::io(to, e))
    }
}

/// A text as JSON has it.
fn quoted(text: &str) -> String {
    let mut out = "\"".to_owned();
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn text<'j>(of: &'j Json, key: &str) -> Option<&'j str> {
    of.get(key).and_then(Json::as_str)
}

fn list<'j>(of: &'j Json, key: &str) -> &'j [Json] {
    of.get(key).map(Json::as_array).unwrap_or_default()
}

fn is_true(of: &Json, key: &str) -> bool {
    matches!(of.get(key), Some(Json::Bool(true)))
}

/// The list of a backup.
fn about(backup: &Path) -> Result<Json, Error> {
    let path = backup.join(LIST);
    let bytes = read(&path)?.ok_or_else(|| Error::Missing(path.clone()))?;
    let read = std::str::from_utf8(&bytes).ok().and_then(Json::parse);
    read.ok_or_else(|| Error::BadBackup(format!("{}: not valid JSON", path.display())))
}

impl ChangeSet<'_> {
    /// Makes the changes to the files on disk, all or none: when one fails, those before it are undone.
    /// Nothing is written when a file is protected or not as it was read. With `backups`, the old files are
    /// kept there first, under `title`; returns the name of that backup.
    ///
    /// # Errors
    /// As said, and when the old files cannot be kept.
    pub fn apply(self, title: &str, backups: Option<&Backups>) -> Result<Option<String>, Error> {
        let mut before = Vec::new();
        for (path, new) in &self.files {
            let target = target(path, new.is_some())?;
            let bytes = read(&target)?;
            let seen = self.seen.borrow();
            let seen = seen.get(path);
            if seen.is_some_and(|seen| *seen != bytes.as_deref().map(digest)) {
                return Err(Error::ChangedOnDisk(path.clone()));
            }
            before.push(Old { target, bytes });
        }
        let name = backups.map(|b| b.keep(&self, title, &before)).transpose()?;

        let mut made = Vec::new();
        let mut done = self.folders.iter().try_for_each(|folder| {
            new_folders(folder, &mut made);
            fs::create_dir_all(folder).map_err(|e| (folder, e))
        });
        let mut count = 0;
        if done.is_ok() {
            for ((path, new), old) in self.files.iter().zip(&before) {
                if let (Some(_), Some(folder)) = (new, old.target.parent()) {
                    new_folders(folder, &mut made);
                }
                if let Err(e) = put(&old.target, new.as_deref()) {
                    done = Err((path, e));
                    break;
                }
                count += 1;
            }
        }
        if let Err((path, source)) = done {
            let undo = before.into_iter().take(count);
            let stuck = undo.filter(|old| put(&old.target, old.bytes.as_deref()).is_err());
            let stuck: Vec<_> = stuck.map(|old| old.target).collect();
            // The deepest first; one that is not empty stays.
            made.sort();
            for folder in made.iter().rev() {
                let _ = fs::remove_dir(folder);
            }
            if let (Some(name), Some(backups), true) = (&name, backups, stuck.is_empty()) {
                let _ = fs::remove_dir_all(backups.folder.join(name));
            }
            return Err(Error::NotWritten {
                path: path.clone(),
                source,
                backup: name.filter(|_| !stuck.is_empty()),
                stuck,
            });
        }
        // The deepest first; one that is not empty stays.
        for folder in self.gone.iter().rev() {
            let _ = fs::remove_dir(folder);
        }
        // A library folder goes with its last footprint.
        for (path, new) in &self.files {
            if let (None, Some(folder)) = (new, path.parent())
                && !self.folders.contains(folder)
                && super::files::ends_with(folder, "pretty")
            {
                // Fails when it is not empty.
                let _ = fs::remove_dir(folder);
            }
        }
        Ok(name)
    }
}

/// The file to write or remove for `path`: where a link leads for writing, the link itself for
/// removing. A folder and a file that is protected from writing are errors.
fn target(path: &Path, write: bool) -> Result<PathBuf, Error> {
    let link = path.is_symlink();
    if link && !write {
        return Ok(path.to_owned());
    }
    let target = if link {
        fs::canonicalize(path).map_err(|e| Error::io(path, e))?
    } else {
        path.to_owned()
    };
    match fs::metadata(&target) {
        Ok(m) if m.is_dir() => Err(Error::IsFolder(path.to_owned())),
        Ok(m) if m.permissions().readonly() => Err(Error::ReadOnly(path.to_owned())),
        _ => Ok(target),
    }
}

/// Adds the folders that would have to be made for `folder`.
fn new_folders(folder: &Path, made: &mut Vec<PathBuf>) {
    let missing = folder.ancestors().take_while(|f| !f.exists());
    made.extend(missing.map(Path::to_owned));
}

/// How many names are tried for the temporary file beside the one to write.
const TEMPORARY_NAMES: u32 = 1000;

/// Writes a file in one go, or removes it. A reader sees the old text or the new one, and no other
/// file in the folder is touched.
fn put(path: &Path, new: Option<&[u8]>) -> std::io::Result<()> {
    let Some(new) = new else {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut n = 0;
    let (temporary, mut file) = loop {
        let mut name = std::ffi::OsString::from(".");
        name.push(path.file_name().unwrap_or_default());
        name.push(format!(".{}-{n}.tmp", std::process::id()));
        let temporary = path.with_file_name(name);
        // Never a file that is there already.
        match fs::File::create_new(&temporary) {
            Ok(file) => break (temporary, file),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && n < TEMPORARY_NAMES => n += 1,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(new).and_then(|()| file.sync_all());
    drop(file);
    let written = written.and_then(|()| {
        if let Ok(old) = fs::metadata(path) {
            // The new text matters more than its permissions.
            let _ = fs::set_permissions(&temporary, old.permissions());
        }
        fs::rename(&temporary, path)
    });
    written.inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(project: &Path) -> Backups {
        Backups::new(project, project.join("kept"))
    }

    fn apply(changes: ChangeSet<'_>, project: &Path, title: &str) -> Result<String, Error> {
        let name = changes.apply(title, Some(&kept(project)))?;
        Ok(name.expect("a backup"))
    }

    fn restore(
        project: &Path,
        name: &str,
        force: bool,
        outside: bool,
    ) -> Result<ChangeSet<'static>, Error> {
        kept(project).restore(name, RestoreOptions { force, outside })
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("kicad-tools-files-{}-{name}", std::process::id());
            let folder = std::env::temp_dir().join(name);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn changes_are_backed_up_and_brought_back() {
        let folder = Folder::new("back");
        let at = |name: &str| folder.0.join(name);
        fs::write(at("a"), "old").unwrap();
        fs::create_dir(at("l.pretty")).unwrap();
        fs::write(at("l.pretty/f"), "print").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("a"), "new");
        changes.write(&at("sub/b"), "b");
        changes.delete(&at("l.pretty/f"));
        assert_eq!(changes.text(&at("a")).unwrap().unwrap(), "new");
        assert!(changes.exists(&at("sub")) && !changes.exists(&at("l.pretty/f")));
        assert_eq!(fs::read(at("a")).unwrap(), b"old");
        let id = apply(changes, &folder.0, "first").unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), b"new");
        assert!(at("sub/b").exists() && !at("l.pretty").exists());
        assert_eq!(kept(&folder.0).list()[0].title, "first");

        fs::write(at("a"), "newer").unwrap();
        assert!(restore(&folder.0, &id, false, false).is_err());
        assert!(restore(&folder.0, "../x", true, false).is_err());
        let back = restore(&folder.0, &id, true, false).unwrap();
        let second = apply(back, &folder.0, "back").unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), b"old");
        assert_eq!(fs::read(at("l.pretty/f")).unwrap(), b"print");
        assert!(!at("sub/b").exists());
        assert_ne!(id, second);
        assert_eq!(kept(&folder.0).list()[0].name, second);
    }

    #[test]
    fn a_failure_undoes_what_was_done() {
        let folder = Folder::new("fail");
        let at = |name: &str| folder.0.join(name);
        fs::write(at("a"), "old").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("a"), "new");
        changes.write(&at("b"), "new");
        // Short enough to look for, too long to write.
        changes.write(&at(&"c".repeat(253)), "c");
        let error = apply(changes, &folder.0, "x").err().unwrap().to_string();
        assert!(error.contains("nothing was changed"), "{error}");
        assert_eq!(fs::read(at("a")).unwrap(), b"old");
        assert!(!at("b").exists());
    }

    /// KT-TOOLS-7.7
    #[test]
    fn a_backup_belongs_to_the_folder_it_is_in() {
        let folder = Folder::new("copied");
        let at = |name: &str| folder.0.join(name);
        let text = |name: &str| fs::read_to_string(at(name)).unwrap();
        fs::create_dir(at("first")).unwrap();
        fs::write(at("first/a"), "old").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("first/a"), "new");
        let id = apply(changes, &at("first"), "t").unwrap();
        let kept = format!("kept/{id}");
        fs::create_dir_all(at("second").join(&kept)).unwrap();
        for file in ["a", &format!("{kept}/0"), &format!("{kept}/backup.json")] {
            fs::copy(at("first").join(file), at("second").join(file)).unwrap();
        }
        let back = restore(&at("second"), &id, false, false).unwrap();
        apply(back, &at("second"), "back").unwrap();
        assert_eq!(
            (text("first/a"), text("second/a")),
            ("new".into(), "old".into())
        );
        fs::rename(at("first"), at("moved")).unwrap();
        let back = restore(&at("moved"), &id, false, false).unwrap();
        apply(back, &at("moved"), "back").unwrap();
        assert_eq!(text("moved/a"), "old");
        assert!(!at("first").exists());
    }

    /// KT-LIBPROJ-3.2, KT-TOOLS-7.7
    #[cfg(any(unix, windows))]
    #[test]
    fn a_project_alias_keeps_backup_names_relative() {
        let folder = Folder::new("alias");
        let project = folder.0.join("project");
        fs::create_dir(&project).unwrap();
        let real = Disk.real(&project);
        #[cfg(windows)]
        let alias = project.canonicalize().unwrap();
        #[cfg(unix)]
        let alias = {
            let alias = folder.0.join("alias");
            std::os::unix::fs::symlink(&project, &alias).unwrap();
            alias
        };
        assert_ne!(alias, real);
        let file = real.join("new/sub");
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&file, "new");
        let id = apply(changes, &alias, "add").unwrap();
        let manifest = about(&kept(&alias).folder.join(&id)).unwrap();
        for (key, expected) in [("files", "new/sub"), ("folders", "new")] {
            let entry = &list(&manifest, key)[0];
            assert_eq!(Path::new(text(entry, "path").unwrap()), Path::new(expected));
            assert!(!is_true(entry, "outside"));
        }
        // An absolute entry made under the real name is local too.
        assert!(inside(&alias, &file));
        #[cfg(unix)]
        {
            let other = folder.0.join("other");
            std::os::unix::fs::symlink(&project, &other).unwrap();
            assert!(!inside(&alias, &other.join("new/sub")));
            std::os::unix::fs::symlink(&folder.0, real.join("out")).unwrap();
            assert!(!inside(&alias, &real.join("out/away")));
        }
        let back = restore(&alias, &id, false, false).unwrap();
        back.apply("back", None).unwrap();
        assert!(!real.join("new").exists());
    }

    /// KT-LIBPROJ-3.2, KT-TOOLS-7.7
    #[cfg(unix)]
    #[test]
    fn a_parent_after_a_link_cannot_switch_projects() {
        let folder = Folder::new("parent-link");
        let at = |name: &str| folder.0.join(name);
        fs::create_dir_all(at("a/board")).unwrap();
        fs::create_dir_all(at("b/sub")).unwrap();
        fs::create_dir(at("b/board")).unwrap();
        std::os::unix::fs::symlink(at("b/sub"), at("a/link")).unwrap();
        let ambiguous = at("a/link/../board");
        let ordinary = at("b/sub/../board");
        fs::write(at("a/board/table"), "new").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("b/board/table"), "new");
        let id = apply(changes, &ordinary, "add").unwrap();
        assert!(restore(&ordinary, &id, false, false).is_ok());
        for force in [false, true] {
            let result = restore(&ambiguous, &id, force, false);
            assert!(matches!(result, Err(Error::BadBackup(_))));
        }
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&ambiguous.join("table"), "changed");
        let result = apply(changes, &ordinary, "edit");
        assert!(matches!(result, Err(Error::BadBackup(_))));
        for name in ["a/board/table", "b/board/table"] {
            assert_eq!(fs::read(at(name)).unwrap(), b"new");
        }
    }

    /// KT-TOOLS-7.7
    #[test]
    fn a_backup_from_elsewhere_stays_in_the_project() {
        let folder = Folder::new("hostile");
        let at = |name: &str| folder.0.join(name);
        fs::create_dir_all(at("p/kept/1-0")).unwrap();
        fs::write(at("p/kept/1-0/0"), "taken").unwrap();
        fs::write(at("secret"), "secret").unwrap();
        let far = at("far").to_string_lossy().into_owned();
        let dots = at("p/../far").to_string_lossy().into_owned();
        let open = |path: &str, before: &str, force: bool| {
            let (path, before) = (quoted(path), quoted(before));
            let file = format!("{{\"path\": {path}, \"before\": {before}, \"after\": null}}");
            let about = format!("{{\"title\": \"t\", \"time\": 1, \"files\": [{file}]}}");
            fs::write(at("p/kept/1-0/backup.json"), about).unwrap();
            restore(&at("p"), "1-0", force, false)
        };
        for path in [far.as_str(), &dots] {
            assert!(open(path, "0", false).is_err(), "{path}");
            // The caller checks this path.
            let all = open(path, "0", true).unwrap();
            assert_eq!(all.paths().collect::<Vec<_>>(), [&at("far")]);
        }
        for force in [false, true] {
            for path in ["../far", "", ".", "a/../../far"] {
                assert!(open(path, "0", force).is_err(), "{path}");
            }
            for kept in ["../../../secret", "", "0/x"] {
                assert!(open("x", kept, force).is_err(), "{kept}");
            }
            assert!(open("x", "0", force).is_ok());
        }
    }

    /// KT-TOOLS-7.6
    #[test]
    fn a_file_that_changed_in_between_is_not_overwritten() {
        let folder = Folder::new("stale");
        let a = folder.0.join("a");
        fs::write(&a, "one").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        let text = changes.text(&a).unwrap().unwrap();
        changes.write(&a, text + " mine");
        fs::write(&a, "one theirs").unwrap();
        let error = apply(changes, &folder.0, "t").unwrap_err().to_string();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(fs::read(&a).unwrap(), b"one theirs");
        assert!(kept(&folder.0).list().is_empty(), "nothing was done");
    }

    /// KT-TOOLS-7.6
    #[test]
    fn nothing_beside_the_file_is_touched() {
        let folder = Folder::new("beside");
        let at = |name: &str| folder.0.join(name);
        fs::write(at("a"), "old").unwrap();
        fs::write(at("a.new"), "someone's").unwrap();
        let taken = format!(".a.{}-0.tmp", std::process::id());
        fs::write(at(&taken), "someone's").unwrap();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("a"), "new");
        apply(changes, &folder.0, "t").unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), b"new");
        for name in ["a.new", &taken] {
            assert_eq!(fs::read(at(name)).unwrap(), b"someone's", "{name}");
        }
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 4);
    }

    /// KT-TOOLS-7.6
    #[test]
    fn protected_files_and_folders_stop_the_change_before_it_starts() {
        let folder = Folder::new("protected");
        let at = |name: &str| folder.0.join(name);
        for name in ["a", "b"] {
            fs::write(at(name), "old").unwrap();
        }
        let mut rights = fs::metadata(at("b")).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(at("b"), rights).unwrap();
        fs::create_dir(at("c")).unwrap();
        for wrong in ["b", "c"] {
            let mut changes = ChangeSet::new(&Disk);
            changes.write(&at("a"), "new");
            changes.write(&at(wrong), "new");
            changes.make_folder(&at("d/e"));
            assert!(apply(changes, &folder.0, "t").is_err(), "{wrong}");
            assert_eq!(fs::read(at("a")).unwrap(), b"old");
            assert!(!at("d").exists() && kept(&folder.0).list().is_empty());
        }
    }

    /// KT-TOOLS-7.6
    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link() {
        use std::os::unix::fs::symlink;
        let folder = Folder::new("link");
        let at = |name: &str| folder.0.join(name);
        fs::create_dir(at("p")).unwrap();
        fs::write(at("shared"), "old").unwrap();
        symlink("../shared", at("p/lib")).unwrap();
        symlink("nowhere", at("p/broken")).unwrap();
        let is_link = |name: &str| fs::symlink_metadata(at(name)).unwrap().is_symlink();
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("p/lib"), "new");
        let id = apply(changes, &at("p"), "t").unwrap();
        assert!(is_link("p/lib"));
        assert_eq!(fs::read(at("shared")).unwrap(), b"new");
        // Another project may use what the link leads to.
        assert!(restore(&at("p"), &id, false, false).is_err());
        let back = restore(&at("p"), &id, true, false).unwrap();
        apply(back, &at("p"), "back").unwrap();
        assert!(is_link("p/lib"));
        assert_eq!(fs::read(at("shared")).unwrap(), b"old");
        let mut changes = ChangeSet::new(&Disk);
        changes.write(&at("p/broken"), "new");
        assert!(apply(changes, &at("p"), "t").is_err());
        assert!(is_link("p/broken"));
    }
}
