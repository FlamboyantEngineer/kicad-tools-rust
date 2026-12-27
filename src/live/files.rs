//! The backups of what changes files of a project, and its errors.

use std::path::{Path, PathBuf};

use super::ApiError;
use crate::library::LibraryError;
use crate::library_project::{
    Backups, ChangeSet, Disk, LibraryFiles as _, LibraryProjectError, RestoreOptions,
};

pub(super) use crate::library_project::{inside, plain};

impl From<LibraryError> for ApiError {
    fn from(e: LibraryError) -> Self {
        Self::Invalid(e.to_string())
    }
}

/// The error with the argument of the tools that allows what was refused.
impl From<LibraryProjectError> for ApiError {
    fn from(e: LibraryProjectError) -> Self {
        use LibraryProjectError as E;
        let shown = |path: &Path| path.display().to_string();
        let hint = match &e {
            E::Exists(path) => return Self::Exists(path.clone()),
            E::NoLibrary(path) => return Self::not_found("library", shown(path)),
            E::NoBackup(name) => return Self::not_found("backup", name),
            E::Io { path, source } => return Self::io(path, source),
            E::NotWritten { path, source, .. } => {
                let (path, kind, why) = (path.clone(), source.kind(), e.to_string());
                let reason = why.strip_prefix(&format!("{}: ", shown(&path)));
                let reason = reason.unwrap_or(&why).to_owned();
                return Self::Io { path, kind, reason };
            }
            E::StillUsed(_) | E::MayBeUsed(_) | E::TableUnread { .. } => {
                ". ignore_uses goes on all the same"
            }
            E::GlobalTable => ": scope global allows it",
            E::Outside { .. } => ": outside allows it",
            E::BackupOutside { .. } => ": outside brings back the old file there all the same",
            E::ChangedSinceBackup(_) => ": force brings back the old file all the same",
            _ => "",
        };
        Self::Invalid(format!("{e}{hint}"))
    }
}

/// The folder in the project's folder that holds the backups, one folder each.
const BACKUPS: &str = "library-backups";

/// The backups of a project.
pub(super) fn backups(project: &Path) -> Backups {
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
    let name = changes.apply(title, Some(&backups(project)))?;
    Ok(name.unwrap_or_default())
}

/// The changes that bring back the files of a backup.
pub(super) fn restore(
    project: &Path,
    name: &str,
    force: bool,
    outside: bool,
) -> Result<ChangeSet<'static>, LibraryProjectError> {
    backups(project).restore(name, RestoreOptions { force, outside })
}
