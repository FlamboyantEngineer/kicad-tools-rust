# Files, paths and the installed KiCad

## KT-FILES-1 File names

- **1.1** `files::FileKind::of` tells a KiCad file by its ending, or the whole name of a library table, whatever the case.
- **1.2** `files::is_backup` knows what KiCad writes beside a design for itself: `_autosave-…`, `~…`, and all below a
  `<project>-backups` folder.
