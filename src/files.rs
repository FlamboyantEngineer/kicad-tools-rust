//! What KiCad's files are called.
//!
//! ```
//! use kicad_tools::files::{FileKind, is_backup};
//!
//! assert_eq!(FileKind::of("boards/Demo.KICAD_PCB"), Some(FileKind::Board));
//! assert_eq!(FileKind::of("notes.txt"), None);
//! assert!(is_backup("boards/_autosave-demo.kicad_pcb"));
//! ```

/// A file of KiCad, told by its name. [`FileKind::of`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum FileKind {
    /// `.kicad_pro`, which [`read_project`](crate::read_project) reads.
    Project,
    /// `.kicad_prl`: what one user has hidden or selected.
    LocalSettings,
    /// `.kicad_pcb`.
    Board,
    /// `.kicad_sch`: a root or a child sheet.
    Schematic,
    /// `.kicad_mod`: one footprint, mostly in a `.pretty` folder.
    Footprint,
    /// `.kicad_sym`.
    SymbolLibrary,
    /// `.kicad_dru`: the custom design rules of a board.
    Rules,
    /// `.kicad_wks`: a drawing sheet. This library does not read it.
    DrawingSheet,
    /// `sym-lib-table`: the symbol libraries of a project.
    SymbolTable,
    /// `fp-lib-table`: the footprint libraries of a project.
    FootprintTable,
}

impl FileKind {
    /// Every kind.
    pub const ALL: [Self; 10] = [
        Self::Project,
        Self::LocalSettings,
        Self::Board,
        Self::Schematic,
        Self::Footprint,
        Self::SymbolLibrary,
        Self::Rules,
        Self::DrawingSheet,
        Self::SymbolTable,
        Self::FootprintTable,
    ];

    /// The kind of the file at `path`, with `/` or `\` between folders. The case of the name does not
    /// count.
    pub fn of(path: &str) -> Option<Self> {
        let name = file_name(path);
        let kinds = Self::ALL.into_iter();
        if let Some((_, extension)) = name.rsplit_once('.') {
            let mut kinds = kinds.filter(|k| k.extension().is_some());
            return kinds.find(|k| {
                k.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(extension))
            });
        }
        let mut kinds = kinds.filter(|k| k.table_name().is_some());
        kinds.find(|k| k.table_name().is_some_and(|n| n.eq_ignore_ascii_case(name)))
    }

    /// The ending of such a file without the dot, such as `kicad_pcb`. `None` for the library tables, whose
    /// whole name is fixed.
    pub fn extension(self) -> Option<&'static str> {
        Some(match self {
            Self::Project => "kicad_pro",
            Self::LocalSettings => "kicad_prl",
            Self::Board => "kicad_pcb",
            Self::Schematic => "kicad_sch",
            Self::Footprint => "kicad_mod",
            Self::SymbolLibrary => "kicad_sym",
            Self::Rules => "kicad_dru",
            Self::DrawingSheet => "kicad_wks",
            Self::SymbolTable | Self::FootprintTable => return None,
        })
    }

    fn table_name(self) -> Option<&'static str> {
        match self {
            Self::SymbolTable => Some(crate::library::LibraryKind::Symbol.table_name()),
            Self::FootprintTable => Some(crate::library::LibraryKind::Footprint.table_name()),
            _ => None,
        }
    }
}

/// The file that KiCad keeps beside the design at `path` while an editor has it open: `~<name>.lck`. A KiCad that
/// crashed leaves it behind.
pub fn lock_file(path: &std::path::Path) -> std::path::PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("~{name}.lck"))
}

/// The lock file by which KiCad says that it has the schematic with the sheet at `path` open, or else the
/// [`lock_file`] of the sheet itself, which need not exist.
///
/// KiCad locks only the root sheet of a project. So the locks of all sheets count that are in the folder of this one or
/// in those above it, up to the first with a `.kicad_pro`. For a sheet with a project file of its own name only its own lock
/// counts, and so it does when no folder above has a project file or one of them cannot be listed.
pub fn schematic_lock(path: &std::path::Path) -> std::path::PathBuf {
    let own = lock_file(path);
    if own.exists() || path.with_extension("kicad_pro").exists() {
        return own;
    }
    project_lock(path).unwrap_or(own)
}

fn project_lock(sheet: &std::path::Path) -> Option<std::path::PathBuf> {
    let sheet = std::fs::canonicalize(sheet).ok()?;
    let mut found = None;
    for folder in sheet.ancestors().skip(1) {
        let mut project = false;
        for entry in std::fs::read_dir(folder).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            project |= name.ends_with(".kicad_pro");
            if name.starts_with('~') && name.ends_with(".kicad_sch.lck") {
                found.get_or_insert_with(|| entry.path());
            }
        }
        if project {
            return found;
        }
    }
    None
}

/// Whether KiCad made the file at `path` for itself beside a design: an autosave (`_autosave-…`), a lock or
/// temporary copy (`~…`), or a copy in a `<project>-backups` folder.
pub fn is_backup(path: &str) -> bool {
    let name = file_name(path);
    let mut folders = path.split(['/', '\\']).rev().skip(1);
    name.starts_with("_autosave")
        || name.starts_with('~')
        || folders.any(|f| f.ends_with("-backups"))
}

pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A file name without its ending.
pub(crate) fn stem(path: &str) -> &str {
    let name = file_name(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-FILES-1.1
    #[test]
    fn a_file_is_known_by_its_ending_in_any_case() {
        for (path, kind) in [
            ("a/b.kicad_pro", FileKind::Project),
            ("B.KICAD_PCB", FileKind::Board),
            (r"C:\x\a.b.kicad_sch", FileKind::Schematic),
            ("R.pretty/R_0603.kicad_mod", FileKind::Footprint),
            ("p.kicad_sym", FileKind::SymbolLibrary),
            ("p.kicad_dru", FileKind::Rules),
            ("p.kicad_prl", FileKind::LocalSettings),
            ("p/sym-lib-table", FileKind::SymbolTable),
            ("fp-lib-table", FileKind::FootprintTable),
        ] {
            assert_eq!(FileKind::of(path), Some(kind), "{path}");
        }
        for other in [
            "a.kicad_pcb-bak",
            "kicad_pcb",
            "a.PcbDoc",
            "",
            "x.kicad_pcb/",
            "a/table",
        ] {
            assert_eq!(FileKind::of(other), None, "{other}");
        }
        for kind in FileKind::ALL {
            if let Some(extension) = kind.extension() {
                assert_eq!(FileKind::of(&format!("x.{extension}")), Some(kind));
            }
        }
    }

    /// KT-FILES-1.2
    #[test]
    fn what_kicad_leaves_beside_a_design_is_no_design() {
        for path in [
            "a/_autosave-b.kicad_pcb",
            "a/~b.kicad_pcb.lck",
            "a/a-backups/b.kicad_pro",
            r"a\a-backups\2025\b.kicad_pro",
        ] {
            assert!(is_backup(path), "{path}");
        }
        for path in [
            "a/b.kicad_pcb",
            "a/autosave.kicad_sch",
            "my-backups.kicad_pcb",
            "_a.kicad_sch",
        ] {
            assert!(!is_backup(path), "{path}");
        }
    }
}
