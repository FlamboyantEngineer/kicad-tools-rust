//! The files that library maintenance looks at: on disk, or given as texts.

use std::collections::BTreeMap;
use std::io;
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};

/// What is at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A file.
    File,
    /// A folder.
    Folder,
    /// A link, where links are not followed.
    Link,
    /// Something else, such as a device, which may have no end.
    Other,
}

/// The files of projects and libraries, by their full paths. [`Disk`] has those of this computer; a map of
/// paths and bytes is one too, for a program that holds them in memory, as on the web. In a map, paths
/// can start at `/` even on Windows, where a full path on disk needs a drive or share.
///
/// ```
/// use std::collections::BTreeMap;
/// use std::path::PathBuf;
/// use kicad_tools::library::LibraryKind;
/// use kicad_tools::library_project::{KicadPlaces, LibraryWorkspace};
///
/// let table = r#"(fp_lib_table (lib (name "parts")(type "KiCad")(uri "${KIPRJMOD}/p.pretty")))"#;
/// let files = BTreeMap::from([
///     (PathBuf::from("/demo/fp-lib-table"), table.as_bytes().to_vec()),
///     (PathBuf::from("/demo/p.pretty/R.kicad_mod"), b"(footprint \"R\")".to_vec()),
/// ]);
/// let project = LibraryWorkspace::new(&files, "/demo", KicadPlaces::default());
/// let library = project.library(LibraryKind::Footprint, "parts")?;
/// assert_eq!(library, PathBuf::from("/demo/p.pretty"));
/// # Ok::<(), kicad_tools::library_project::LibraryProjectError>(())
/// ```
pub trait LibraryFiles: std::fmt::Debug {
    /// Whether this path names a place independently of the current folder or drive.
    fn is_full(&self, path: &Path) -> bool {
        path.is_absolute() || (cfg!(target_family = "wasm") && path.has_root())
    }

    /// The bytes of a file, `None` when there is none.
    ///
    /// # Errors
    /// When the file is there and cannot be read.
    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;

    /// What is at a path, or where a link there leads. `None` when nothing is.
    fn kind(&self, path: &Path) -> Option<EntryKind>;

    /// What is in a folder, by full paths. Links are not followed.
    ///
    /// # Errors
    /// When the folder is missing or cannot be read.
    fn list(&self, folder: &Path) -> io::Result<Vec<(PathBuf, EntryKind)>>;

    /// The path without links, as far as it is there.
    fn real(&self, path: &Path) -> PathBuf {
        path.to_owned()
    }

    /// Whether a path is a link itself, be it one to nothing.
    fn is_link(&self, _path: &Path) -> bool {
        false
    }

    /// Whether a file is protected from writing.
    fn is_read_only(&self, _path: &Path) -> bool {
        false
    }
}

/// The files of this computer.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Disk;

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::filetype_is_file,
    reason = "a device or a pipe is told apart: reading it may not end"
)]
fn kind_of(kind: std::fs::FileType) -> EntryKind {
    if kind.is_symlink() {
        EntryKind::Link
    } else if kind.is_dir() {
        EntryKind::Folder
    } else if kind.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

#[cfg(not(target_family = "wasm"))]
impl LibraryFiles for Disk {
    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn kind(&self, path: &Path) -> Option<EntryKind> {
        Some(kind_of(std::fs::metadata(path).ok()?.file_type()))
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<(PathBuf, EntryKind)>> {
        let entries = folder.read_dir()?.flatten();
        let entries = entries.filter_map(|e| Some((e.path(), kind_of(e.file_type().ok()?))));
        Ok(entries.collect())
    }

    fn real(&self, path: &Path) -> PathBuf {
        for up in path.ancestors() {
            let Ok(found) = up.canonicalize() else {
                continue;
            };
            // Windows gives a form that not every program reads.
            let found = found
                .to_str()
                .map(|p| PathBuf::from(&*crate::paths::without_prefix(p)))
                .unwrap_or(found);
            return match path.strip_prefix(up) {
                // Joining nothing would add a separator, which makes a file a folder.
                Ok(rest) if !rest.as_os_str().is_empty() => found.join(rest),
                _ => found,
            };
        }
        path.to_owned()
    }

    fn is_link(&self, path: &Path) -> bool {
        path.is_symlink()
    }

    fn is_read_only(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly())
    }
}

/// The entries at or below `path`, in order.
fn below<'m>(
    files: &'m BTreeMap<PathBuf, Vec<u8>>,
    path: &'m Path,
) -> impl Iterator<Item = &'m PathBuf> {
    files
        .range::<Path, _>((Bound::Included(path), Bound::Unbounded))
        .map(|(file, _)| file)
        .take_while(move |file| file.starts_with(path))
}

impl LibraryFiles for BTreeMap<PathBuf, Vec<u8>> {
    fn is_full(&self, path: &Path) -> bool {
        path.has_root()
    }

    fn read(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(self.get(path).cloned())
    }

    fn kind(&self, path: &Path) -> Option<EntryKind> {
        if self.contains_key(path) {
            return Some(EntryKind::File);
        }
        below(self, path).next().map(|_| EntryKind::Folder)
    }

    fn list(&self, folder: &Path) -> io::Result<Vec<(PathBuf, EntryKind)>> {
        let mut out: Vec<(PathBuf, EntryKind)> = Vec::new();
        for file in below(self, folder) {
            let Ok(inside) = file.strip_prefix(folder) else {
                continue;
            };
            let mut parts = inside.components();
            let Some(first) = parts.next() else { continue };
            let path = folder.join(first);
            if out.last().is_none_or(|(last, _)| *last != path) {
                let kind = match parts.next() {
                    Some(_) => EntryKind::Folder,
                    None => EntryKind::File,
                };
                out.push((path, kind));
            }
        }
        if out.is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(out)
    }
}

/// The path without `.` and `..`, as far as its text tells.
pub(crate) fn plain(path: &Path) -> PathBuf {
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

/// Whether a path has this ending, in the letters given.
pub(crate) fn ends_with(path: &Path, ending: &str) -> bool {
    path.extension().is_some_and(|e| e == ending)
}

/// The sheets and boards of a design.
pub(crate) fn is_design(path: &Path) -> bool {
    ends_with(path, "kicad_sch") || ends_with(path, "kicad_pcb")
}

#[cfg(test)]
mod tests {
    use super::EntryKind::{File, Folder};
    use super::*;

    #[test]
    fn paths_lose_their_dots() {
        assert_eq!(plain(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
        assert_eq!(plain(Path::new("/../a")), Path::new("/../a"));
    }

    #[test]
    fn given_texts_have_folders() {
        let files: BTreeMap<_, _> = ["/p/a", "/p/l.pretty/x", "/p/l.pretty/y", "/p/z", "/q"]
            .map(|p| (PathBuf::from(p), Vec::new()))
            .into();
        let list = files.list(Path::new("/p")).unwrap();
        let expected = [("/p/a", File), ("/p/l.pretty", Folder), ("/p/z", File)];
        assert_eq!(list, expected.map(|(p, k)| (PathBuf::from(p), k)));
        assert_eq!(files.kind(Path::new("/p/l.pretty")), Some(Folder));
        assert_eq!(files.kind(Path::new("/p/l")), None);
        assert!(files.list(Path::new("/r")).is_err());
    }
}
