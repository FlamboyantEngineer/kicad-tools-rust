//! Changes to several files that are made together or not at all, with a backup to go back to.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value as Json, json};

use super::super::ApiError;
use super::{digest, invalid};

/// The folder in the project's folder that holds the backups, one folder each.
pub(super) const BACKUPS: &str = "library-backups";

/// What the files will be. Reading through it sees the changes made so far.
#[derive(Default)]
pub(super) struct Changes {
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    folders: BTreeSet<PathBuf>,
}

fn failed(path: &Path, e: &std::io::Error) -> ApiError {
    invalid(format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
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

impl Changes {
    pub(super) fn bytes(&self, path: &Path) -> Result<Option<Vec<u8>>, ApiError> {
        match self.files.get(path) {
            Some(new) => Ok(new.clone()),
            None => read(path),
        }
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
        self.files.iter().map(what).chain(folders).collect()
    }

    /// Makes the changes and returns the name of the backup of what was there. When one fails, those
    /// before it are undone.
    pub(super) fn apply(self, project: &Path, title: &str) -> Result<String, ApiError> {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let seconds = since.map_or(0, |d| d.as_secs());
        let all = project.join(BACKUPS);
        fs::create_dir_all(&all).map_err(|e| failed(&all, &e))?;
        let (name, backup) = (0..)
            .map(|n| format!("{seconds}-{n}"))
            .map(|name| (all.join(&name), name))
            .find_map(|(folder, name)| match fs::create_dir(&folder) {
                Ok(()) => Some(Ok((name, folder))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(failed(&folder, &e))),
            })
            .expect("the numbers do not end")?;

        let mut before = Vec::new();
        let mut entries = Vec::new();
        for (i, (path, new)) in self.files.iter().enumerate() {
            let old = read(path)?;
            let kept = old.as_ref().map(|_| i.to_string());
            if let (Some(old), Some(kept)) = (&old, &kept) {
                let to = backup.join(kept);
                fs::write(&to, old).map_err(|e| failed(&to, &e))?;
            }
            entries.push(json!({ "path": path, "before": kept,
                "after": new.as_deref().map(digest) }));
            before.push((path, old));
        }
        let about = json!({ "title": title, "time": seconds, "files": entries });
        let to = backup.join("backup.json");
        fs::write(&to, format!("{about:#}\n")).map_err(|e| failed(&to, &e))?;

        for folder in &self.folders {
            fs::create_dir_all(folder).map_err(|e| failed(folder, &e))?;
        }
        for (i, (path, new)) in self.files.iter().enumerate() {
            let Err(e) = put(path, new.as_deref()) else {
                continue;
            };
            let mut stuck = Vec::new();
            for (path, old) in &before[..i] {
                if put(path, old.as_deref()).is_err() {
                    stuck.push(path.display().to_string());
                }
            }
            let undone = if stuck.is_empty() {
                "nothing was changed".to_owned()
            } else {
                format!("could not undo {}; the backup is {name}", stuck.join(", "))
            };
            return Err(invalid(format!("{}: {e}; {undone}", path.display())));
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
}

/// Writes a file in one go, or removes it.
fn put(path: &Path, new: Option<&[u8]>) -> std::io::Result<()> {
    let Some(new) = new else {
        return match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let new_file = path.with_file_name(name);
    fs::write(&new_file, new)?;
    if let Ok(old) = fs::metadata(path) {
        let _ = fs::set_permissions(&new_file, old.permissions());
    }
    fs::rename(&new_file, path).inspect_err(|_| {
        let _ = fs::remove_file(&new_file);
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

/// The changes that bring back the files of a backup. A file that is no longer as the change left it
/// is an error, unless `force`.
pub(super) fn restore(project: &Path, name: &str, force: bool) -> Result<Changes, ApiError> {
    let known = backups(project);
    if !known.iter().any(|b| b["backup"] == name) {
        return Err(invalid(format!("there is no backup {name}")));
    }
    let backup = project.join(BACKUPS).join(name);
    let about = about(&backup)?;
    let mut changes = Changes::default();
    for file in about["files"].as_array().into_iter().flatten() {
        let path = PathBuf::from(file["path"].as_str().unwrap_or_default());
        let now = read(&path)?;
        let left = file["after"].as_str();
        if !force && now.as_deref().map(digest).as_deref() != left {
            return Err(invalid(format!(
                "{} changed after that backup: force brings back the old file all the same",
                path.display()
            )));
        }
        match file["before"].as_str() {
            Some(kept) => {
                let from = backup.join(kept);
                let old = read(&from)?;
                let old = old.ok_or_else(|| invalid(format!("{} is missing", from.display())))?;
                changes.write(&path, old);
            }
            None => changes.delete(&path),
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
        assert!(restore(&folder.0, &id, false).is_err());
        assert!(restore(&folder.0, "../x", true).is_err());
        let back = restore(&folder.0, &id, true).unwrap();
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

    #[test]
    fn paths_lose_their_dots() {
        assert_eq!(plain(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(plain(Path::new("/../a")), Path::new("/../a"));
    }
}
