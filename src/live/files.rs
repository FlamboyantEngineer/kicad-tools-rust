//! Changes to several files that are made together or not at all, with a backup to go back to.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value as Json, json};

use super::ApiError;
use super::ops::invalid;

/// A short text that differs when the bytes do.
pub(super) fn digest(bytes: &[u8]) -> String {
    let add = |hash: u64, byte: &u8| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    format!("{:016x}", bytes.iter().fold(0xcbf2_9ce4_8422_2325, add))
}

/// The folder in the project's folder that holds the backups, one folder each.
pub(super) const BACKUPS: &str = "library-backups";

/// What the files will be. Reading through it sees the changes made so far.
#[derive(Default)]
pub(super) struct Changes {
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    folders: BTreeSet<PathBuf>,
    /// Folders to remove at the end when they are empty.
    gone: BTreeSet<PathBuf>,
    /// What the files on disk were when they were read: `None` for one that was not there.
    seen: RefCell<BTreeMap<PathBuf, Option<String>>>,
}

fn failed(path: &Path, e: &std::io::Error) -> ApiError {
    invalid(format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(path, &e)),
    }
}

/// The path without `.` and `..`, as far as its text tells.
pub(super) fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The path with its links followed, as far as it is there.
pub(super) fn real(path: &Path) -> PathBuf {
    let path = plain(path);
    for there in path.ancestors() {
        if let (Ok(found), Ok(rest)) = (fs::canonicalize(there), path.strip_prefix(there)) {
            // Joining nothing would add a separator, which makes a file a folder.
            return if rest.as_os_str().is_empty() {
                found
            } else {
                found.join(rest)
            };
        }
    }
    path
}

/// Whether a file is in the project's folder, by its path and where links lead.
pub(super) fn inside(project: &Path, path: &Path) -> bool {
    plain(path).starts_with(plain(project)) && real(path).starts_with(real(project))
}

impl Changes {
    pub(super) fn bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
        if let Some(new) = self.files.get(path) {
            return Ok(new.clone());
        }
        let now = read(path)?;
        let mut seen = self.seen.borrow_mut();
        seen.entry(path.to_owned())
            .or_insert_with(|| now.as_deref().map(digest));
        Ok(now)
    }

    /// The text of a file, `None` when there is none.
    pub(super) fn text(&self, path: &Path) -> Result<Option<String>, ApiError> {
        let read = |bytes| {
            String::from_utf8(bytes).map_err(|_| invalid(format!("{} is not text", path.display())))
        };
        self.bytes(path)?.map(read).transpose()
    }

    pub(super) fn write(&mut self, path: &Path, new: impl Into<Vec<u8>>) {
        self.files.insert(path.to_owned(), Some(new.into()));
    }

    pub(super) fn delete(&mut self, path: &Path) {
        self.files.insert(path.to_owned(), None);
    }

    /// Makes an empty folder.
    pub(super) fn folder(&mut self, path: &Path) {
        self.folders.insert(path.to_owned());
    }

    /// Removes a folder after the files, when nothing is left in it.
    pub(super) fn remove_folder(&mut self, path: &Path) {
        self.gone.insert(path.to_owned());
    }

    /// The folders to make and to remove.
    pub(super) fn all_folders(&self) -> impl Iterator<Item = &PathBuf> {
        self.folders.iter().chain(&self.gone)
    }

    /// Takes over the folders of other changes, at the places `real` gives.
    pub(super) fn follow(&mut self, other: &Self, real: impl Fn(&Path) -> PathBuf) {
        let at = |all: &BTreeSet<PathBuf>| all.iter().map(|f| real(f)).collect();
        self.folders = at(&other.folders);
        self.gone = at(&other.gone);
    }

    /// Takes over what `path` was when `other` read it, for the same file by the name `to`.
    pub(super) fn follow_file(&mut self, other: &Self, path: &Path, to: &Path) {
        if let Some(seen) = other.seen.borrow().get(path) {
            let mut known = self.seen.borrow_mut();
            known.entry(to.to_owned()).or_insert_with(|| seen.clone());
        }
    }

    /// Whether there is a file or folder, or will be.
    pub(super) fn exists(&self, path: &Path) -> bool {
        match self.files.get(path) {
            Some(new) => new.is_some(),
            None => {
                path.exists()
                    || self.folders.contains(path)
                    || self
                        .files
                        .iter()
                        .any(|(p, new)| new.is_some() && p.starts_with(path))
            }
        }
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.files.keys()
    }

    /// What happens to each file, for the answer.
    pub(super) fn summary(&self) -> Json {
        let what = |(path, new): (&PathBuf, &Option<Vec<u8>>)| {
            let change = match new {
                None => "deleted",
                Some(_) if path.exists() => "changed",
                Some(_) => "added",
            };
            json!({ "file": path, "change": change })
        };
        let folders = self.folders.iter();
        let folders = folders.map(|f| json!({ "file": f, "change": "added" }));
        let gone = self.gone.iter().filter(|f| f.exists());
        let gone = gone.map(|f| json!({ "file": f, "change": "deleted" }));
        self.files
            .iter()
            .map(what)
            .chain(folders)
            .chain(gone)
            .collect()
    }

    /// Makes the changes and returns the name of the backup of what was there. When one fails, those
    /// before it are undone. Nothing is written when a file is protected or not as it was read.
    pub(super) fn apply(self, project: &Path, title: &str) -> Result<String, ApiError> {
        let mut before = Vec::new();
        for (path, new) in &self.files {
            let target = target(path, new.is_some())?;
            let old = read(&target)?;
            let seen = self.seen.borrow();
            if seen
                .get(path)
                .is_some_and(|seen| *seen != old.as_deref().map(digest))
            {
                return Err(invalid(format!(
                    "{} changed on disk in the meantime: nothing was changed",
                    path.display()
                )));
            }
            before.push((target, old));
        }

        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let seconds = since.map_or(0, |d| d.as_secs());
        let all = project.join(BACKUPS);
        fs::create_dir_all(&all).map_err(|e| failed(&all, &e))?;
        let (name, backup) = (0..)
            .map(|n| format!("{seconds}-{n}"))
            .map(|name| (all.join(&name), name))
            .find_map(|(folder, name)| match fs::create_dir(&folder) {
                Ok(()) => Some(Ok((name, folder))),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(failed(&folder, &e))),
            })
            .expect("the numbers do not end")?;
        let kept = self.back_up(project, &backup, title, seconds, &before);
        if let Err(e) = kept {
            let _ = fs::remove_dir_all(&backup);
            return Err(e);
        }

        let mut made = Vec::new();
        let mut done = self.folders.iter().try_for_each(|folder| {
            new_folders(folder, &mut made);
            fs::create_dir_all(folder).map_err(|e| (folder, e))
        });
        let mut count = 0;
        if done.is_ok() {
            for ((path, new), (target, _)) in self.files.iter().zip(&before) {
                if let (Some(_), Some(folder)) = (new, target.parent()) {
                    new_folders(folder, &mut made);
                }
                if let Err(e) = put(target, new.as_deref()) {
                    done = Err((path, e));
                    break;
                }
                count += 1;
            }
        }
        if let Err((path, e)) = done {
            let mut stuck = Vec::new();
            for (target, old) in &before[..count] {
                if put(target, old.as_deref()).is_err() {
                    stuck.push(target.display().to_string());
                }
            }
            // The deepest first; one that is not empty stays.
            made.sort();
            for folder in made.iter().rev() {
                let _ = fs::remove_dir(folder);
            }
            let undone = if stuck.is_empty() {
                let _ = fs::remove_dir_all(&backup);
                "nothing was changed".to_owned()
            } else {
                format!("could not undo {}; the backup is {name}", stuck.join(", "))
            };
            return Err(invalid(format!("{}: {e}; {undone}", path.display())));
        }
        // The deepest first; one that is not empty stays.
        for folder in self.gone.iter().rev() {
            let _ = fs::remove_dir(folder);
        }
        // A library folder goes with its last footprint.
        for (path, new) in &self.files {
            if let (None, Some(folder)) = (new, path.parent())
                && !self.folders.contains(folder)
                && folder.extension().is_some_and(|e| e == "pretty")
            {
                // Fails when it is not empty.
                let _ = fs::remove_dir(folder);
            }
        }
        Ok(name)
    }

    /// Copies the old files into the folder of a backup and lists them there. Files in the project's
    /// folder are named from it, so that the backup stays right in a project that is moved or copied.
    fn back_up(
        &self,
        project: &Path,
        backup: &Path,
        title: &str,
        seconds: u64,
        before: &[(PathBuf, Option<Vec<u8>>)],
    ) -> Result<(), ApiError> {
        let project = plain(project);
        let named = |path: &Path| {
            let path = plain(path);
            match path.strip_prefix(&project) {
                Ok(within) => (within.to_owned(), false),
                Err(_) => (path, true),
            }
        };
        let mut entries = Vec::new();
        for (i, ((path, new), (_, old))) in self.files.iter().zip(before).enumerate() {
            let kept = old.as_ref().map(|_| i.to_string());
            if let (Some(old), Some(kept)) = (old, &kept) {
                let to = backup.join(kept);
                fs::write(&to, old).map_err(|e| failed(&to, &e))?;
            }
            let (path, outside) = named(path);
            entries.push(json!({ "path": path, "outside": outside, "before": kept,
                "after": new.as_deref().map(digest) }));
        }
        // The folders that the changes make, and those they remove.
        let mut made: Vec<_> = Vec::new();
        for folder in &self.folders {
            new_folders(folder, &mut made);
        }
        for (new, (target, _)) in self.files.values().zip(before) {
            if let (Some(_), Some(folder)) = (new, target.parent()) {
                new_folders(folder, &mut made);
            }
        }
        made.sort();
        made.dedup();
        let made = made.iter().map(|f| (f, true));
        let gone = self.gone.iter().filter(|f| f.is_dir()).map(|f| (f, false));
        let folders: Vec<_> = made
            .chain(gone)
            .map(|(folder, made)| {
                let (path, outside) = named(folder);
                json!({ "path": path, "outside": outside, "made": made })
            })
            .collect();
        let about =
            json!({ "title": title, "time": seconds, "files": entries, "folders": folders });
        let to = backup.join("backup.json");
        fs::write(&to, format!("{about:#}\n")).map_err(|e| failed(&to, &e))
    }
}

/// The file to write or remove for `path`: where a link leads for writing, the link itself for
/// removing. A folder and a file that is protected from writing are errors.
fn target(path: &Path, write: bool) -> Result<PathBuf, ApiError> {
    let link = fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    if link && !write {
        return Ok(path.to_owned());
    }
    let target = if link {
        fs::canonicalize(path).map_err(|e| failed(path, &e))?
    } else {
        path.to_owned()
    };
    match fs::metadata(&target) {
        Ok(m) if m.is_dir() => Err(invalid(format!("{} is a folder", path.display()))),
        Ok(m) if m.permissions().readonly() => Err(invalid(format!(
            "{} is read-only: nothing was changed",
            path.display()
        ))),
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

fn about(backup: &Path) -> Result<Json, ApiError> {
    let path = backup.join("backup.json");
    let text = read(&path)?.ok_or_else(|| invalid(format!("{} is missing", path.display())))?;
    serde_json::from_slice(&text).map_err(|e| invalid(format!("{}: {e}", path.display())))
}

/// The backups of a project, the newest first.
pub(super) fn backups(project: &Path) -> Vec<Json> {
    let entries = fs::read_dir(project.join(BACKUPS)).into_iter().flatten();
    let mut out: Vec<_> = entries
        .flatten()
        .filter_map(|e| {
            let about = about(&e.path()).ok()?;
            Some(json!({
                "backup": e.file_name().to_string_lossy(),
                "of": about["title"],
                "time": about["time"],
                "files": about["files"].as_array().map_or(0, Vec::len),
            }))
        })
        .collect();
    out.sort_by_key(|b| {
        let id = b["backup"].as_str().unwrap_or_default().to_owned();
        let number = id.split_once('-').and_then(|(_, n)| n.parse::<u64>().ok());
        std::cmp::Reverse((b["time"].as_u64(), number))
    });
    out
}

/// Where a file of a backup belongs, and whether that is certainly in this project's folder.
fn place(project: &Path, file: &Json) -> Result<(PathBuf, bool), ApiError> {
    let given = file["path"].as_str().unwrap_or_default();
    let path = Path::new(given);
    let wrong = || invalid(format!("the backup names no file with {given:?}"));
    if path.is_absolute() {
        // Backups made before names were relative have the project's own files like this too.
        let path = plain(path);
        let known = inside(project, &path);
        return Ok((path, known));
    }
    let normal = path.components().all(|c| matches!(c, Component::Normal(_)));
    if given.is_empty() || !normal || file["outside"] == true {
        return Err(wrong());
    }
    let path = plain(project).join(path);
    let known = inside(project, &path);
    Ok((path, known))
}

/// The changes that bring back the files of a backup. A file that is no longer as the change left it
/// is an error, unless `force`. So is one outside the project's folder, which in a project that was
/// copied belongs to the first one, unless `force` or `outside`.
pub(super) fn restore(
    project: &Path,
    name: &str,
    force: bool,
    outside: bool,
) -> Result<Changes, ApiError> {
    let known = backups(project);
    if !known.iter().any(|b| b["backup"] == name) {
        return Err(invalid(format!("there is no backup {name}")));
    }
    let backup = project.join(BACKUPS).join(name);
    let about = about(&backup)?;
    let mut changes = Changes::default();
    let allowed = |path: &Path, within: bool| {
        if within || force || outside {
            return Ok(());
        }
        Err(invalid(format!(
            "{} is outside {}, or this project was copied or moved after that backup: outside brings \
             back the old file there all the same",
            path.display(),
            project.display()
        )))
    };
    for file in about["files"].as_array().into_iter().flatten() {
        let (path, within) = place(project, file)?;
        allowed(&path, within)?;
        let now = changes.bytes(&path)?;
        let left = file["after"].as_str();
        if !force && now.as_deref().map(digest).as_deref() != left {
            return Err(invalid(format!(
                "{} changed after that backup: force brings back the old file all the same",
                path.display()
            )));
        }
        match &file["before"] {
            Json::Null => changes.delete(&path),
            kept => {
                let kept = kept.as_str().unwrap_or_default();
                if kept.is_empty() || !kept.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid(format!("the backup keeps no file as {kept:?}")));
                }
                let from = backup.join(kept);
                let old = read(&from)?;
                let old = old.ok_or_else(|| invalid(format!("{} is missing", from.display())))?;
                changes.write(&path, old);
            }
        }
    }
    for folder in about["folders"].as_array().into_iter().flatten() {
        let (path, within) = place(project, folder)?;
        allowed(&path, within)?;
        if folder["made"] == true {
            changes.remove_folder(&path);
        } else if !path.exists() {
            changes.folder(&path);
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut changes = Changes::default();
        changes.write(&at("a"), "new");
        changes.write(&at("sub/b"), "b");
        changes.delete(&at("l.pretty/f"));
        assert_eq!(changes.text(&at("a")).unwrap().unwrap(), "new");
        assert!(changes.exists(&at("sub")) && !changes.exists(&at("l.pretty/f")));
        assert_eq!(fs::read(at("a")).unwrap(), b"old");
        let id = changes.apply(&folder.0, "first").unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), b"new");
        assert!(at("sub/b").exists() && !at("l.pretty").exists());
        assert_eq!(backups(&folder.0)[0]["of"], "first");

        fs::write(at("a"), "newer").unwrap();
        assert!(restore(&folder.0, &id, false, false).is_err());
        assert!(restore(&folder.0, "../x", true, false).is_err());
        let back = restore(&folder.0, &id, true, false).unwrap();
        let second = back.apply(&folder.0, "back").unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), b"old");
        assert_eq!(fs::read(at("l.pretty/f")).unwrap(), b"print");
        assert!(!at("sub/b").exists());
        assert_ne!(id, second);
        assert_eq!(backups(&folder.0)[0]["backup"], json!(second));
    }

    #[test]
    fn a_failure_undoes_what_was_done() {
        let folder = Folder::new("fail");
        let at = |name: &str| folder.0.join(name);
        fs::write(at("a"), "old").unwrap();
        let mut changes = Changes::default();
        changes.write(&at("a"), "new");
        changes.write(&at("b"), "new");
        // Short enough to look for, too long to write.
        changes.write(&at(&"c".repeat(253)), "c");
        let error = changes.apply(&folder.0, "x").err().unwrap().to_string();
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
        let mut changes = Changes::default();
        changes.write(&at("first/a"), "new");
        let id = changes.apply(&at("first"), "t").unwrap();
        let kept = format!("library-backups/{id}");
        fs::create_dir_all(at("second").join(&kept)).unwrap();
        for file in ["a", &format!("{kept}/0"), &format!("{kept}/backup.json")] {
            fs::copy(at("first").join(file), at("second").join(file)).unwrap();
        }
        let back = restore(&at("second"), &id, false, false).unwrap();
        back.apply(&at("second"), "back").unwrap();
        assert_eq!(
            (text("first/a"), text("second/a")),
            ("new".into(), "old".into())
        );
        fs::rename(at("first"), at("moved")).unwrap();
        let back = restore(&at("moved"), &id, false, false).unwrap();
        back.apply(&at("moved"), "back").unwrap();
        assert_eq!(text("moved/a"), "old");
        assert!(!at("first").exists());
    }

    /// KT-TOOLS-7.7
    #[test]
    fn a_backup_from_elsewhere_stays_in_the_project() {
        let folder = Folder::new("hostile");
        let at = |name: &str| folder.0.join(name);
        fs::create_dir_all(at("p/library-backups/1-0")).unwrap();
        fs::write(at("p/library-backups/1-0/0"), "taken").unwrap();
        fs::write(at("secret"), "secret").unwrap();
        let far = at("far").to_string_lossy().into_owned();
        let dots = at("p/../far").to_string_lossy().into_owned();
        let open = |path: &str, before: &str, force: bool| {
            let files = json!([{ "path": path, "before": before, "after": null }]);
            let about = json!({ "title": "t", "time": 1, "files": files });
            fs::write(at("p/library-backups/1-0/backup.json"), about.to_string()).unwrap();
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
        let mut changes = Changes::default();
        let text = changes.text(&a).unwrap().unwrap();
        changes.write(&a, text + " mine");
        fs::write(&a, "one theirs").unwrap();
        let error = changes.apply(&folder.0, "t").unwrap_err().to_string();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(fs::read(&a).unwrap(), b"one theirs");
        assert!(backups(&folder.0).is_empty(), "nothing was done");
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
        let mut changes = Changes::default();
        changes.write(&at("a"), "new");
        changes.apply(&folder.0, "t").unwrap();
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
            let mut changes = Changes::default();
            changes.write(&at("a"), "new");
            changes.write(&at(wrong), "new");
            changes.folder(&at("d/e"));
            assert!(changes.apply(&folder.0, "t").is_err(), "{wrong}");
            assert_eq!(fs::read(at("a")).unwrap(), b"old");
            assert!(!at("d").exists() && backups(&folder.0).is_empty());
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
        let mut changes = Changes::default();
        changes.write(&at("p/lib"), "new");
        let id = changes.apply(&at("p"), "t").unwrap();
        assert!(is_link("p/lib"));
        assert_eq!(fs::read(at("shared")).unwrap(), b"new");
        // Another project may use what the link leads to.
        assert!(restore(&at("p"), &id, false, false).is_err());
        let back = restore(&at("p"), &id, true, false).unwrap();
        back.apply(&at("p"), "back").unwrap();
        assert!(is_link("p/lib"));
        assert_eq!(fs::read(at("shared")).unwrap(), b"old");
        let mut changes = Changes::default();
        changes.write(&at("p/broken"), "new");
        assert!(changes.apply(&at("p"), "t").is_err());
        assert!(is_link("p/broken"));
    }

    #[test]
    fn paths_lose_their_dots() {
        assert_eq!(plain(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(plain(Path::new("/../a")), Path::new("/../a"));
    }
}
