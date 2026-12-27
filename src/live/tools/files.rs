//! The backups of the tools that change files, and their answers about files.

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::library_project::{
    Backups, ChangeKind, ChangeSet, Disk, LibraryFiles as _, LibraryProjectError, RestoreOptions,
};

pub(super) use crate::library_project::{inside, plain};

/// The folder in the project's folder that holds the backups, one folder each.
const BACKUPS: &str = "library-backups";

fn of(project: &Path) -> Backups {
    Backups::new(project, project.join(BACKUPS))
}

/// The path with its links followed, as far as it is there.
pub(super) fn real(path: &Path) -> PathBuf {
    Disk.real(&plain(path))
}

/// Makes the changes, all or none, and returns the name of the backup of what was there.
pub(super) fn apply(
    changes: ChangeSet<'_>,
    project: &Path,
    title: &str,
) -> Result<String, LibraryProjectError> {
    let name = changes.apply(title, Some(&of(project)))?;
    Ok(name.unwrap_or_default())
}

/// What happens to each file, for the answer.
pub(super) fn summary(changes: &ChangeSet<'_>) -> Json {
    let rows = changes.summary().into_iter().map(|(path, change)| {
        let change = match change {
            ChangeKind::Added => "added",
            ChangeKind::Changed => "changed",
            ChangeKind::Deleted => "deleted",
        };
        json!({ "file": path, "change": change })
    });
    rows.collect()
}

/// The backups of a project, the newest first.
pub(super) fn backups(project: &Path) -> Vec<Json> {
    let all = of(project).list().into_iter();
    all.map(|b| json!({ "backup": b.name, "of": b.title, "time": b.time, "files": b.files }))
        .collect()
}

/// The changes that bring back the files of a backup.
pub(super) fn restore(
    project: &Path,
    name: &str,
    force: bool,
    outside: bool,
) -> Result<ChangeSet<'static>, LibraryProjectError> {
    of(project).restore(name, RestoreOptions { force, outside })
}
