//! Puts a changed file in the place of the old one, and keeps the version of the user.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::EditError;

/// What happens to the version that the user left when a file is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Keep {
    /// It stays beside the file, with `.bak` after its name, or `.2.bak` and so on when there is another backup.
    /// Edits in a row have one, from before the first of them.
    #[default]
    Beside,
    /// It is gone, such as in a folder under version control.
    Nothing,
}

/// What this program wrote to a file.
struct Wrote {
    content: u64,
    /// Where the file is as it was before the first of the edits in a row.
    backup: PathBuf,
}

/// The files this program changed. Edits of one file come from many places, each with only the path
/// at hand, and none may take the last one's work for the user's.
static WROTE: Mutex<BTreeMap<PathBuf, Wrote>> = Mutex::new(BTreeMap::new());

fn content(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// The file that a link stands for, so that the link stays one.
fn real(path: &Path) -> PathBuf {
    let link = fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let real = link.then(|| fs::canonicalize(path).ok()).flatten();
    real.unwrap_or_else(|| path.to_owned())
}

/// One name for all spellings of a path.
fn key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = path.to_owned().into_os_string();
    name.push(".");
    name.push(end);
    name.into()
}

/// Where the user's version of a file goes, and whether it is there already.
struct Backup {
    path: PathBuf,
    kept: bool,
}

impl Backup {
    /// The backup for the file at `path`, which holds `bytes`. When this program wrote them, it is
    /// the one from before. Else it is the first name that is free or has these very bytes: no
    /// earlier backup is ever replaced.
    fn of(path: &Path, bytes: &[u8]) -> Self {
        let wrote = WROTE.lock().unwrap_or_else(PoisonError::into_inner);
        let before = wrote.get(&key(path));
        let before = before.filter(|w| w.content == content(bytes) && w.backup.is_file());
        if let Some(before) = before {
            return Self {
                path: before.backup.clone(),
                kept: true,
            };
        }
        drop(wrote);
        let mut number = 1_u32;
        loop {
            let name = match number {
                1 => beside(path, "bak"),
                n => beside(path, &format!("{n}.bak")),
            };
            match fs::symlink_metadata(&name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Self {
                        path: name,
                        kept: false,
                    };
                }
                Ok(meta)
                    if meta.is_file()
                        && meta.len() == bytes.len() as u64
                        && fs::read(&name).is_ok_and(|b| b == bytes) =>
                {
                    return Self {
                        path: name,
                        kept: true,
                    };
                }
                _ => number += 1,
            }
        }
    }

    /// Keeps the file at `path`, which holds `bytes`, under the backup's name.
    fn keep(&self, path: &Path, bytes: &[u8], stage: &Path) -> io::Result<()> {
        // A second name for the same data needs no room and cannot be left half written.
        if fs::hard_link(path, &self.path).is_ok() {
            // Whoever saved it last may not have flushed it, and this may not be allowed to.
            if let Ok(file) = File::options().write(true).open(&self.path) {
                file.sync_all()?;
            }
            return Ok(());
        }
        // Some file systems have no such names.
        let copy = stage.join("original");
        write_through(&copy, bytes, None)?;
        fs::rename(&copy, &self.path)
    }
}

/// Where the file at `path` is, or will be with the next edit, as the user left it.
pub(super) fn backup(path: &Path) -> PathBuf {
    let path = &real(path);
    match fs::read(path) {
        Ok(bytes) => Backup::of(path, &bytes).path,
        Err(_) => beside(path, "bak"),
    }
}

/// Writes a new file, and returns when its data is on the disk: a rename can get there first, and
/// a power cut would then leave a name without its data.
fn write_through(
    path: &Path,
    bytes: &[u8],
    permissions: Option<fs::Permissions>,
) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    if let Some(permissions) = permissions {
        fs::set_permissions(path, permissions)?;
    }
    file.sync_all()
}

/// Fails when an editor of KiCad has the design at `path` open: it would write its own version back.
fn closed(path: &Path) -> Result<(), EditError> {
    let lock = crate::files::lock_file(path);
    match lock.try_exists() {
        Ok(false) => Ok(()),
        Ok(true) => Err(EditError::Open { lock }),
        Err(e) => Err(EditError::Io(lock, e)),
    }
}

/// Puts `new` in the place of `old`, and keeps the version of the user as `keep` says. Gives where that is.
pub(super) fn replace(
    path: &Path,
    old: &str,
    new: &str,
    keep: Keep,
) -> Result<Option<PathBuf>, EditError> {
    closed(path)?;
    let path = &real(path);
    closed(path)?;
    let (old, new) = (old.as_bytes(), new.as_bytes());
    let failed = |e| EditError::Io(path.clone(), e);
    let permissions = fs::metadata(path).map_err(failed)?.permissions();
    if permissions.readonly() {
        return Err(EditError::ReadOnly(path.clone()));
    }
    // Own the staging directory exclusively so two edits cannot share scratch files.
    let stage = beside(path, "editing");
    fs::create_dir(&stage).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => EditError::Busy {
            staging: stage.clone(),
        },
        _ => EditError::Io(stage.clone(), e),
    })?;
    let written = stage.join("document");
    let swap = || {
        write_through(&written, new, Some(permissions)).map_err(failed)?;
        // Someone may have saved while this was at work.
        if fs::read(path).map_err(failed)? != old {
            return Err(EditError::Changed(path.clone()));
        }
        let backup = match keep {
            Keep::Beside => Some(Backup::of(path, old)),
            Keep::Nothing => None,
        };
        let made = backup.as_ref().filter(|b| !b.kept);
        if let Some(backup) = made {
            backup.keep(path, old, &stage).map_err(failed)?;
        }
        // Windows can allow a read but refuse replacement while an editor has the file open.
        if let Err(error) = fs::rename(&written, path) {
            if let Some(backup) = made {
                fs::remove_file(&backup.path).map_err(failed)?;
            }
            return Err(failed(error));
        }
        let Some(backup) = backup else {
            return Ok(None);
        };
        let wrote = Wrote {
            content: content(new),
            backup: backup.path.clone(),
        };
        let mut all = WROTE.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(key(path), wrote);
        Ok(Some(backup.path))
    };
    let done = swap();
    // What is left of a failed edit.
    let _ = fs::remove_file(&written);
    let _ = fs::remove_file(stage.join("original"));
    let _ = fs::remove_dir(&stage);
    done
}
