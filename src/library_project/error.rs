//! Why libraries of a project could not be changed.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::library::LibraryError;

use super::LibraryUse;

/// How many reasons and places an error names.
const NAMED: usize = 5;

/// Why the libraries of a project could not be searched or changed. Nothing was changed, except as
/// [`Self::NotWritten`] says.
#[derive(Debug)]
#[non_exhaustive]
pub enum LibraryProjectError {
    /// The project's folder is not a full path, so it has no place for tables.
    NoProject,
    /// The places have no folder for the global table.
    NoGlobalTable,
    /// There is no project at a place that was given.
    NoProjectIn(PathBuf),
    /// No table lists the library.
    NotListed {
        /// The library's name.
        name: String,
        /// The tables that could not be read, each with the reason. One of them may list it.
        unread: Vec<(String, String)>,
    },
    /// The name is that of a table of libraries.
    IsTable(String),
    /// The address of the library has unknown variables.
    UnknownPlace(String),
    /// A library or a file is not there.
    Missing(PathBuf),
    /// No library of the kind is at the place.
    NoLibrary(PathBuf),
    /// Something is at the place already.
    Exists(PathBuf),
    /// Another library has the name.
    NameTaken(String),
    /// Another project that uses the item has another library of the name.
    OtherLibrary {
        /// The project's folder.
        project: PathBuf,
        /// The library's name.
        name: String,
    },
    /// The text is no name for a library or an item.
    BadName(String),
    /// The path does not end as a library of the kind does.
    WrongEnding {
        /// The path.
        path: PathBuf,
        /// The ending it needs, without the dot.
        wanted: &'static str,
    },
    /// Nothing was given to change.
    NoItems,
    /// The library is a folder with a file for each symbol, as KiCad's own are.
    FolderOfSymbols(PathBuf),
    /// The library's folder holds another folder.
    FolderInside(PathBuf),
    /// The library is empty, so there is nothing to move.
    Empty,
    /// The library a derived symbol would go to has another symbol by the name of its parent.
    OtherParent {
        /// The library.
        library: PathBuf,
        /// The parent's name.
        name: String,
    },
    /// Designs still use what would go.
    StillUsed(Vec<LibraryUse>),
    /// Something could not be searched, so what would go may still be used.
    MayBeUsed(Vec<String>),
    /// The libraries of a table may still be used, and it could not be read.
    TableUnread {
        /// The table's name.
        name: String,
        /// Why it could not be read.
        why: String,
    },
    /// A design with unsaved changes uses what gets another name.
    Unsaved {
        /// The design's file.
        file: PathBuf,
        /// The id it uses.
        id: String,
    },
    /// The change is to the global library table, and that was not allowed.
    GlobalTable,
    /// The file or folder came with KiCad.
    CameWithKicad(PathBuf),
    /// The file or folder is far from the project, and that was not allowed.
    Outside {
        /// The file or folder.
        path: PathBuf,
        /// The folder that changes are allowed in.
        allowed: PathBuf,
    },
    /// The name of a file that has to change is not UTF-8.
    NameNotUtf8(PathBuf),
    /// A file that has to change is protected from writing.
    ReadOnly(PathBuf),
    /// A design that has to change is open in another program.
    Locked {
        /// The design's file.
        path: PathBuf,
        /// The file that says so.
        lock: PathBuf,
    },
    /// A file that has to change is a link to nothing.
    LinkToNothing(PathBuf),
    /// A file has two names here, and would change in two ways.
    TwoWays(PathBuf),
    /// There is a folder where a file has to be written.
    IsFolder(PathBuf),
    /// A file that should be a text is none.
    NotText(PathBuf),
    /// A file changed after it was read.
    ChangedOnDisk(PathBuf),
    /// A library or a table could not be read or changed.
    Library {
        /// The file or the item.
        of: String,
        /// The reason.
        source: LibraryError,
    },
    /// A file or folder could not be read or made.
    Io {
        /// The file or folder.
        path: PathBuf,
        /// The reason.
        source: io::Error,
    },
    /// A file could not be written. Those before it were put back.
    NotWritten {
        /// The file or folder.
        path: PathBuf,
        /// The reason.
        source: io::Error,
        /// The files that could not be put back either.
        stuck: Vec<PathBuf>,
        /// The backup that has the old ones, when one was made and is needed.
        backup: Option<String>,
    },
    /// There is no backup of the name.
    NoBackup(String),
    /// The backup's list of files is damaged or was tampered with; holds what is wrong.
    BadBackup(String),
    /// The backup changes a file outside the project's folder.
    BackupOutside {
        /// The file or folder.
        path: PathBuf,
        /// The project's folder.
        project: PathBuf,
    },
    /// A file changed after the backup.
    ChangedSinceBackup(PathBuf),
}

impl LibraryProjectError {
    pub(super) fn library(of: impl fmt::Display, source: impl Into<LibraryError>) -> Self {
        Self::Library {
            of: of.to_string(),
            source: source.into(),
        }
    }

    pub(super) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for LibraryProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProject => f.write_str("the project's folder is not a full path"),
            Self::NoGlobalTable => f.write_str(
                "the folder of KiCad's settings is not known, so there is no global table",
            ),
            Self::NoProjectIn(path) => write!(f, "no project in {}", path.display()),
            Self::NotListed { name, unread } => {
                write!(
                    f,
                    "neither the project's nor the global table lists a library {name}"
                )?;
                for (table, why) in unread.iter().take(NAMED) {
                    write!(f, "; the table {table} could not be read: {why}")?;
                }
                Ok(())
            }
            Self::IsTable(name) => write!(f, "{name} is a table of libraries, not a library"),
            Self::UnknownPlace(name) => write!(f, "the address of {name} has unknown variables"),
            Self::Missing(path) => write!(f, "{} is missing", path.display()),
            Self::NoLibrary(path) => write!(f, "there is no library {}", path.display()),
            Self::Exists(path) => write!(f, "{} exists already", path.display()),
            Self::NameTaken(name) => write!(f, "there is a library {name} already"),
            Self::OtherLibrary { project, name } => {
                write!(f, "{} has another library named {name}", project.display())
            }
            Self::BadName(name) => write!(f, "{name:?} is no name for a library or an item"),
            Self::WrongEnding { path, wanted } => {
                write!(f, "{} is not a .{wanted}", path.display())
            }
            Self::NoItems => f.write_str("items is empty"),
            Self::FolderOfSymbols(path) => write!(
                f,
                "{} is a folder; only .kicad_sym files can be changed",
                path.display()
            ),
            Self::FolderInside(path) => {
                write!(f, "{} is a folder in the library", path.display())
            }
            Self::Empty => f.write_str("the library is empty: create one at the new place"),
            Self::OtherParent { library, name } => write!(
                f,
                "{} has another symbol {name}, which it would be derived from: copy {name} as well in the same call, under a name of its own",
                library.display()
            ),
            Self::StillUsed(uses) => {
                let some: Vec<_> = uses.iter().take(NAMED).map(LibraryUse::to_string).collect();
                write!(
                    f,
                    "it is still used in {} places, such as {}",
                    uses.len(),
                    some.join(", ")
                )
            }
            Self::MayBeUsed(why) => {
                let some: Vec<_> = why.iter().take(NAMED).map(String::as_str).collect();
                write!(
                    f,
                    "cannot tell whether it is still used: {}",
                    some.join("; ")
                )
            }
            Self::TableUnread { name, why } => write!(
                f,
                "cannot tell whether its libraries are still used: the table {name} could not be read: {why}"
            ),
            Self::Unsaved { file, id } => write!(
                f,
                "{} uses {id}, and the design has unsaved changes: save it first",
                file.display()
            ),
            Self::GlobalTable => {
                f.write_str("this changes the global library table, which counts for all projects")
            }
            Self::CameWithKicad(path) => write!(
                f,
                "{} came with KiCad and stays as it is: copy the item to a library of your own",
                path.display()
            ),
            Self::Outside { path, allowed } => {
                write!(f, "{} is outside {}", path.display(), allowed.display())
            }
            Self::NameNotUtf8(path) => write!(
                f,
                "{} has to change, and its name is not UTF-8: rename it first",
                path.display()
            ),
            Self::ReadOnly(path) => {
                write!(f, "{} has to change, and it is read-only", path.display())
            }
            Self::Locked { path, lock } => write!(
                f,
                "{} is open in an editor ({}): close it first",
                path.display(),
                lock.display()
            ),
            Self::LinkToNothing(path) => write!(f, "{} is a link to nothing", path.display()),
            Self::TwoWays(path) => write!(
                f,
                "{} would change in two ways, by two names",
                path.display()
            ),
            Self::IsFolder(path) => write!(f, "{} is a folder", path.display()),
            Self::NotText(path) => write!(f, "{} is not text", path.display()),
            Self::ChangedOnDisk(path) => write!(
                f,
                "{} changed on disk in the meantime: nothing was changed",
                path.display()
            ),
            Self::Library { of, source } => write!(f, "{of}: {source}"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::NotWritten {
                path,
                source,
                stuck,
                backup,
            } => {
                write!(f, "{}: {source}; ", path.display())?;
                if stuck.is_empty() {
                    return f.write_str("nothing was changed");
                }
                let stuck: Vec<_> = stuck.iter().map(|p| p.display().to_string()).collect();
                write!(f, "could not undo {}", stuck.join(", "))?;
                match backup {
                    Some(name) => write!(f, "; the backup is {name}"),
                    None => Ok(()),
                }
            }
            Self::NoBackup(name) => write!(f, "there is no backup {name}"),
            Self::BadBackup(why) => f.write_str(why),
            Self::BackupOutside { path, project } => write!(
                f,
                "{} is outside {}, or this project was copied or moved after that backup",
                path.display(),
                project.display()
            ),
            Self::ChangedSinceBackup(path) => {
                write!(f, "{} changed after that backup", path.display())
            }
        }
    }
}

impl std::error::Error for LibraryProjectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Library { source, .. } => Some(source),
            Self::Io { source, .. } | Self::NotWritten { source, .. } => Some(source),
            _ => None,
        }
    }
}
