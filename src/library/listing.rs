//! A library in the table of a project: how its place is written, and under which nickname it is listed.

use crate::files::{file_name, stem};
use crate::paths::{expand, is_full, without_prefix};
use crate::sch::normalize_path;

use super::{LibraryError, LibraryKind, TableRow, put_table_row, table_rows};

/// Where a project and a library are. Both paths have `/` or `\` between folders and start at the same place:
/// at the root of the file system, or at a folder that both are in, such as an opened workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryPlace<'a> {
    /// The project's folder.
    pub project: &'a str,
    /// The library: a `.kicad_sym` file or a `.pretty` folder. It need not exist.
    pub library: &'a str,
    /// The full path of the folder that the other two start at, to know a library that a table names by its
    /// full path. `None` when they are full paths, or when the files are not on a disk.
    pub root: Option<&'a str>,
}

/// What [`list_library`] found or added.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Listed {
    /// The name that symbols and footprints of the library are used by, as in `Parts:R_0603`.
    pub nickname: String,
    /// The table's new text. `None` when it lists the library already.
    pub table: Option<String>,
    /// The table lists the library in a row that is switched off, so KiCad does not find what is in it. Clear
    /// [`TableRow::disabled`] with [`change_table_row`](super::change_table_row) to have it loaded.
    pub disabled: bool,
    /// Nicknames of rows that may be this library too: its path ends in what they have after a variable that
    /// is not known.
    pub unclear: Vec<String>,
}

/// `path` as seen from `folder`, with `/`. Both start at the same place.
///
/// ```
/// use kicad_tools::library::relative_path;
///
/// assert_eq!(relative_path("boards/demo", "boards/lib/Parts.kicad_sym"), "../lib/Parts.kicad_sym");
/// ```
pub fn relative_path(folder: &str, path: &str) -> String {
    let (folder, path) = (normalize_path(folder), normalize_path(path));
    let from: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    let to: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // The last part is the file, which is never a folder to go through.
    let folders = to.len().saturating_sub(1);
    let shared = from.iter().zip(&to[..folders]).take_while(|(a, b)| a == b);
    let shared = shared.count();
    let mut out = vec![".."; from.len() - shared];
    out.extend(&to[shared..]);
    out.join("/")
}

/// The place of a library as a project's table has it: from the project's folder, so that both can move
/// together. A full path more than two folders up from the project, or on another drive, stays one.
///
/// ```
/// use kicad_tools::library::library_uri;
///
/// assert_eq!(library_uri("demo", "demo/lib/A.kicad_sym"), "${KIPRJMOD}/lib/A.kicad_sym");
/// assert_eq!(library_uri("/w/demo", "/usr/share/A.kicad_sym"), "/usr/share/A.kicad_sym");
/// ```
pub fn library_uri(project: &str, library: &str) -> String {
    let library = plain(library);
    let project = plain(project);
    let inside = relative_path(&project, &library);
    if is_full(&library) {
        let up = inside.split('/').take_while(|s| *s == "..").count();
        let depth = |path: &str| path.split('/').filter(|s| !s.is_empty()).count();
        // What two paths on a share have in common starts with the server and its name.
        let base = match () {
            () if library.starts_with("//") => 2,
            () if library.starts_with('/') => 0,
            () => 1,
        };
        if up > 2 || depth(&project) - up <= base {
            return library;
        }
    }
    format!("${{KIPRJMOD}}/{inside}")
}

fn plain(path: &str) -> String {
    let path = without_prefix(path);
    // Folding the empty parts would take the start of a network path away.
    let share = path.starts_with(r"\\") || path.starts_with("//");
    let clean = normalize_path(&path);
    if share {
        format!("//{}", clean.trim_start_matches('/'))
    } else {
        clean
    }
}

impl LibraryPlace<'_> {
    /// A path of these from the root of the file system, or from where they start.
    fn full(&self, path: &str) -> String {
        let path = plain(path);
        match self.root {
            Some(root) if !is_full(&path) => plain(&format!("{}/{path}", plain(root))),
            _ => path,
        }
    }

    /// The library's place for a new row. Paths below the opened folder stay so however deep they are.
    fn uri(&self) -> String {
        if is_full(&plain(self.project)) == is_full(&plain(self.library)) {
            library_uri(self.project, self.library)
        } else {
            library_uri(&self.full(self.project), &self.full(self.library))
        }
    }

    /// Whether the place `uri` of a table is the library: by its path to the letter, or but for case. `None`
    /// when a variable is not known.
    fn is(&self, uri: &str, variables: &dyn Fn(&str) -> Option<String>) -> Option<Same> {
        let project = self.full(self.project);
        let uri = expand(uri, |name| match name {
            "KIPRJMOD" if project.is_empty() => Some(".".to_owned()),
            "KIPRJMOD" => Some(project.clone()),
            _ => variables(name),
        })?;
        let (uri, library) = (self.full(&uri), self.full(self.library));
        Some(if uri == library {
            Same::Exactly
        } else if uri.eq_ignore_ascii_case(&library) {
            Same::ButForCase
        } else {
            Same::No
        })
    }

    /// Whether the library's path ends in what follows the last variable of `uri`, in any case.
    fn ends_like(&self, uri: &str) -> bool {
        let rest = uri.rsplit(['}', ')']).next().unwrap_or_default();
        let rest = plain(rest).to_lowercase();
        let rest = rest.trim_matches('/');
        let library = self.full(self.library).to_lowercase();
        let before = library.trim_end_matches('/').strip_suffix(rest);
        !rest.is_empty() && before.is_some_and(|b| b.is_empty() || b.ends_with('/'))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Same {
    Exactly,
    ButForCase,
    No,
}

/// Finds the library `at` in the table of a project, or adds it under a nickname that is free: the name of
/// its file, with `_2`, `_3` and so on when that is taken. `table` is the text of the table
/// ([`LibraryKind::table_name`] in the project's folder), `None` when there is none.
///
/// A library is known however the table writes its place: with `${KIPRJMOD}` or `$(KIPRJMOD)`, by its full
/// path, or with another variable that `variables` has a value for. Where case alone differs, it counts as the
/// same when no other row fits better. A row that is switched off counts when no other row has the library, and
/// [`Listed::disabled`] says so.
///
/// # Errors
/// When `table` is not a table of this kind, or the library has no name.
///
/// # Examples
///
/// ```
/// use kicad_tools::library::{LibraryKind, LibraryPlace, list_library};
///
/// let at = LibraryPlace {
///     project: "demo",
///     library: "lib/Parts.kicad_sym",
///     root: Some("/home/me/work"),
/// };
/// let listed = list_library(None, LibraryKind::Symbol, &at, |_| None)?;
/// assert_eq!(listed.nickname, "Parts");
/// let table = listed.table.expect("a new table");
/// assert!(table.contains("${KIPRJMOD}/../lib/Parts.kicad_sym"));
///
/// let again = list_library(Some(&table), LibraryKind::Symbol, &at, |_| None)?;
/// assert_eq!((again.nickname.as_str(), again.table), ("Parts", None));
/// # Ok::<(), kicad_tools::library::LibraryError>(())
/// ```
pub fn list_library(
    table: Option<&str>,
    kind: LibraryKind,
    at: &LibraryPlace<'_>,
    variables: impl Fn(&str) -> Option<String>,
) -> Result<Listed, LibraryError> {
    let rows = table.map_or(Ok(Vec::new()), |text| table_rows(text, kind))?;
    let same: Vec<_> = rows.iter().map(|r| at.is(&r.uri, &variables)).collect();
    let file = file_name(at.library.trim_end_matches(['/', '\\']));
    let unclear = rows.iter().zip(&same);
    let unclear = unclear.filter(|(row, same)| same.is_none() && at.ends_like(&row.uri));
    let unclear = unclear.map(|(row, _)| row.name.clone()).collect();
    let find = |wanted: Same, disabled: bool| {
        let mut rows = rows.iter().zip(&same);
        rows.find(|(row, same)| **same == Some(wanted) && row.disabled == disabled)
    };
    let found = find(Same::Exactly, false)
        .or_else(|| find(Same::ButForCase, false))
        .or_else(|| find(Same::Exactly, true))
        .or_else(|| find(Same::ButForCase, true));
    if let Some((row, _)) = found {
        return Ok(Listed {
            nickname: row.name.clone(),
            table: None,
            disabled: row.disabled,
            unclear,
        });
    }
    let name = stem(file);
    if name.is_empty() {
        return Err(LibraryError::NoName);
    }
    let taken = |name: &str| rows.iter().any(|r| r.name == name);
    // One more than the rows there are, so one of the names is free.
    let others = (2..=rows.len() + 2).map(|i| format!("{name}_{i}"));
    let mut names = std::iter::once(name.to_owned()).chain(others);
    let nickname = names.find(|n| !taken(n)).ok_or(LibraryError::NoName)?;
    let row = TableRow::new(nickname.as_str(), at.uri());
    let table = put_table_row(table, kind, &row)?;
    Ok(Listed {
        nickname,
        table,
        disabled: false,
        unclear,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[(&str, &str)]) -> String {
        let rows = rows.iter().map(|(name, uri)| {
            let uri = uri.replace('\\', r"\\");
            format!("  (lib (name \"{name}\")(type \"KiCad\")(uri \"{uri}\")(options \"\")(descr \"\"))\n")
        });
        format!(
            "(sym_lib_table\n  (version 7)\n{})\n",
            rows.collect::<String>()
        )
    }

    fn listed(uri: &str, at: &LibraryPlace<'_>) -> Listed {
        let text = table(&[("other", "${KIPRJMOD}/other.kicad_sym"), ("own", uri)]);
        let value = |name: &str| (name == "PARTS").then(|| "/work/lib".to_owned());
        list_library(Some(&text), LibraryKind::Symbol, at, value).unwrap()
    }

    /// KT-TABLE-4.1
    #[test]
    fn a_library_keeps_its_nickname_however_its_place_is_written() {
        let at = LibraryPlace {
            project: "demo",
            library: "lib/Parts.kicad_sym",
            root: Some("/work"),
        };
        for uri in [
            "${KIPRJMOD}/../lib/Parts.kicad_sym",
            "$(KIPRJMOD)/../lib/Parts.kicad_sym",
            r"${KIPRJMOD}\..\lib\Parts.kicad_sym",
            "/work/lib/Parts.kicad_sym",
            "/work/demo/../lib/./Parts.kicad_sym",
            "${PARTS}/Parts.kicad_sym",
            "/work/LIB/parts.kicad_sym",
        ] {
            let found = listed(uri, &at);
            assert_eq!(
                (found.nickname.as_str(), found.table),
                ("own", None),
                "{uri}"
            );
            assert_eq!(found.unclear, [""; 0]);
        }
        // A share, as Windows gives it when links are followed.
        let share = LibraryPlace {
            root: Some(r"\\?\UNC\server\work"),
            ..at
        };
        assert_eq!(
            listed(r"\\server\work\lib\Parts.kicad_sym", &share).table,
            None
        );
        // Without a root, as for files in memory, the project's variable still tells.
        let memory = LibraryPlace { root: None, ..at };
        assert_eq!(
            listed("${KIPRJMOD}/../lib/Parts.kicad_sym", &memory).table,
            None
        );
        let top = LibraryPlace {
            project: "",
            library: "Parts.kicad_sym",
            root: None,
        };
        assert_eq!(listed("${KIPRJMOD}/Parts.kicad_sym", &top).table, None);
    }

    /// KT-TABLE-4.1: the exact path goes first where two files differ in case alone.
    #[test]
    fn the_exact_path_goes_before_another_letter_case() {
        let text = table(&[
            ("small", "${KIPRJMOD}/parts.kicad_sym"),
            ("Large", "${KIPRJMOD}/Parts.kicad_sym"),
        ]);
        let at = LibraryPlace {
            project: "",
            library: "Parts.kicad_sym",
            root: None,
        };
        let found = list_library(Some(&text), LibraryKind::Symbol, &at, |_| None).unwrap();
        assert_eq!(found.nickname, "Large");
    }

    /// KT-TABLE-4.2
    #[test]
    fn a_taken_nickname_is_left_alone() {
        let at = LibraryPlace {
            project: "demo",
            library: "demo/Parts.kicad_sym",
            root: None,
        };
        let text = table(&[
            ("Parts", "${KIPRJMOD}/elsewhere/Parts.kicad_sym"),
            ("Parts_2", "${UNKNOWN}/Parts.kicad_sym"),
        ]);
        let found = list_library(Some(&text), LibraryKind::Symbol, &at, |_| None).unwrap();
        assert_eq!(found.nickname, "Parts_3");
        assert_eq!(found.unclear, ["Parts_2"]);
        let rows = table_rows(&found.table.unwrap(), LibraryKind::Symbol).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].uri, "${KIPRJMOD}/Parts.kicad_sym");

        // Below no folder at all does this row lead to the library.
        for (uri, may_be) in [
            ("${UNKNOWN}/demo/parts.kicad_sym", true),
            (r"$(UNKNOWN)\Parts.kicad_sym", true),
            ("${UNKNOWN}/other/Parts.kicad_sym", false),
            ("${UNKNOWN}/MyParts.kicad_sym", false),
        ] {
            let text = table(&[("Parts", uri)]);
            let found = list_library(Some(&text), LibraryKind::Symbol, &at, |_| None).unwrap();
            assert_eq!(!found.unclear.is_empty(), may_be, "{uri}");
        }

        let wrong = list_library(Some("(fp_lib_table)"), LibraryKind::Symbol, &at, |_| None);
        assert!(matches!(wrong, Err(LibraryError::WrongFile { .. })));
        let nameless = LibraryPlace {
            library: ".kicad_sym",
            ..at
        };
        let nameless = list_library(None, LibraryKind::Symbol, &nameless, |_| None);
        assert_eq!(nameless, Err(LibraryError::NoName));
    }

    /// KT-TABLE-4.3
    #[test]
    fn a_new_row_moves_with_the_project() {
        for (project, library, uri) in [
            ("/w/a/demo", "/w/a/demo/x.pretty", "${KIPRJMOD}/x.pretty"),
            (
                "/w/a/demo",
                "/w/lib/x.pretty",
                "${KIPRJMOD}/../../lib/x.pretty",
            ),
            ("/w/a/b/demo", "/w/lib/x.pretty", "/w/lib/x.pretty"),
            ("/a", "/b/x.pretty", "/b/x.pretty"),
            (
                r"C:\w\demo",
                r"C:\w\lib\x.pretty",
                "${KIPRJMOD}/../lib/x.pretty",
            ),
            (r"C:\demo", r"C:\lib\x.pretty", "C:/lib/x.pretty"),
            (r"C:\w\demo", r"D:\lib\x.pretty", "D:/lib/x.pretty"),
            (
                r"\\s\share\demo",
                r"\\s\share\x.pretty",
                "//s/share/x.pretty",
            ),
            (
                r"\\s\share\w\demo",
                r"\\s\share\w\x.pretty",
                "${KIPRJMOD}/../x.pretty",
            ),
            ("a/b/c/d", "x.pretty", "${KIPRJMOD}/../../../../x.pretty"),
            ("", "lib/x.pretty", "${KIPRJMOD}/lib/x.pretty"),
        ] {
            assert_eq!(library_uri(project, library), uri, "{project} {library}");
        }
    }
}
