# Libraries across projects

`library_project` changes libraries, their tables and all designs that use them, on files. No KiCad has to run. The tools of
[TOOLS.md](TOOLS.md) (KT-TOOLS-7) do the same for the project that is open in KiCad; what they say about uses, links, refusals and
nested tables holds here too.

## KT-LIBPROJ-1 Files

- **1.1** `LibraryWorkspace` stands for a project by its folder, further projects, and the places of one KiCad. An edit gives the
  changes and writes nothing.
- **1.2** Files come from a `LibraryFiles`: `Disk`, or a map of full paths and bytes. With a map, `ChangeSet::files` gives the new files.
  Paths rooted at `/` are full paths in a map on every platform. On disk, project folders, settings and library addresses after expansion
  must be absolute on the host system, including a drive or share on Windows.
- **1.3** Designs that the calling program has open are given with `with_open_design`, with the text of unsaved changes. A lock on them is no
  obstacle, and their uses count as they are open.

## KT-LIBPROJ-2 Edits

- **2.1** Libraries are created, added, renamed, moved, pointed elsewhere, removed and deleted; items are copied, moved and deleted. Uses,
  and the tables of the other projects, follow as in KT-TOOLS-7.3. A row keeps its options, description and marks. `LibraryEdit::diagnostics` are: `kicad.lib.not-searched`,
  `kicad.lib.old-name-kept`, `kicad.lib.hides-global`, `kicad.lib.other-projects` and `kicad.lib.link-removed`.
- **2.2** A refusal is a `LibraryProjectError` with the files, names and uses it is about. The rules are those of KT-TOOLS-7.4; `EditOptions`
  allows the global table, files far from the project, and taking away what is used.

## KT-LIBPROJ-3 Writing and going back

- **3.1** `ChangeSet::apply` writes all files or none, as in KT-TOOLS-7.6. `LibraryWorkspace::ready` checks changes that the caller made.
- **3.2** `Backups` keeps the old files in the folder that the caller chooses, or none are kept. Files of the project are named from its folder.
  Both the folder as given and its resolved path count, including a Windows short name and its long form. A restore checks
  both the path in the backup and where links lead, and gives changes to apply under the rules of KT-TOOLS-7.7.
  Backup and restore refuse paths where removing `..` would lead to a different directory through a link.

## KT-LIBPROJ-4 Places

- **4.1** `LibraryWorkspace::rows` lists the libraries of a project with their real places: its own table first, then the global one, and
  the tables that these name (KT-TOOLS-7.10). A library of the project hides a global one of its name, unless its row is `disabled`: that one is
  listed only when no other row has the name. A place with an unknown variable is
  `None`; a table that cannot be read has the reason in `problem`.
- **4.2** `KicadFolders::places` makes the variables from the folders of a KiCad, for its version and each one before it down to 6, from the text of
  `kicad_common.json`, and from the environment, which comes first (KT-TOOLS-7.11). `install::Environment::places` finds them on a computer (KT-INSTALL-2.3).
  Without a KiCad, `KicadPlaces::default` is enough
  for libraries that are named from the project's folder or by full paths.

## KT-LIBPROJ-5 Comparing footprints

- **5.1** `compare_footprints` tells which parts of two footprint files differ, by the rules of KT-TOOLS-7.9.
  A part on a board is taken off it by `Board::footprint_of` of the model and compared with the library's by
  `ecad_project::compare_footprints`: pads, holes and drawings of what the readers give, wherever it is placed.
