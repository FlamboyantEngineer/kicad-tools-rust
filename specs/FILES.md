# Files, paths and the installed KiCad

## KT-FILES-1 File names

- **1.1** `files::FileKind::of` tells a KiCad file by its ending, or the whole name of a library table, whatever the case.
- **1.2** `files::is_backup` knows what KiCad writes beside a design for itself: `_autosave-…`, `~…`, and all below a
  `<project>-backups` folder.
- **1.3** `FileKind::of_bytes` tells the kind by the first word of a document, or for projects and local settings by the file name that they
  hold. It looks at the first 4096 bytes of a document. A `kicad_footprint_lib` wrapper identifies a footprint file.

## KT-DESIGNS-1 Finding designs

- **1.1** `find_designs` looks through a list of paths and gives each design as an `ecad_model::files::FoundDesign`, projects first, then
  in the order of the paths. A project has its board and all its sheets. A board or root sheet that no project covers is a design with the
  files of its name and the sheets below them. A sheet that another one places is none of its own.
  If a project names other roots and leaves the sheet of its name separate, its board belongs to the project alone.
- **1.2** The footprints of a `.pretty` folder are one library. A `.kicad_sym` is a library, and a `.kicad_mod` elsewhere a document.
- **1.3** Files that KiCad keeps for itself (KT-FILES-1.2) and files of other programs are left out.
- **1.4** A sheet is found in another case than the design writes it.
- **1.5** `find_designs_with` takes the content of projects and the sheet names of sheets from the program, which can keep them.
- **1.6** A project or sheet that cannot be read is found, without what it names.

## KT-DESIGNS-2 Opening what was found

- **2.1** `open_design` opens a project or board with the project reader, a separate root sheet with its own hierarchy,
  a `.pretty` folder as one library, and any other file by what is in it.
  It asks the source for the paths of the list, and the design and its diagnostics have the same paths, also
  where the design spells them in another case.
- **2.2** Without `DesignOptions::board` the reader skips the board and its rules whenever it loads a schematic.
  This includes sheets named in the project with other file endings. The files present at open time determine whether a schematic exists.
- **2.3** An error names the file. A footprint of a folder that cannot be read is left out, with `kicad.lib.unreadable-footprint`.
- **2.4** `DesignOptions::read` applies to loose footprints and every file of a `.pretty` folder as well as to boards.
  With `without_embedded_models`, embedded models keep their paths (KT-EMBED-1.8).

## KT-PATHS-1 Variables in paths

- **1.1** `paths::expand` replaces `${NAME}` and `$(NAME)`, also in the values, up to eight deep. A name that is not known, or a bracket that does
  not close, gives nothing. A path that becomes complete in the eighth round is valid.
- **1.2** `without_prefix` takes `\\?\` and `\\?\UNC\` from a Windows path. KiCad and its tools get no path with them.

## KT-INSTALL-1 Finding KiCad

- **1.1** `install::Environment::installs` lists each KiCad on the search path and in the usual folders: `KiCad/<version>/bin` below the
  program folders of Windows and the user's own, the bundle in `/Applications`, and `/usr/bin`. The newest comes first;
  without a version in the folder, the order of the path counts. Editors on macOS are bundles inside the bundle.
- **1.2** `cli_version` asks a `kicad-cli` for its version and gives up after ten seconds.
- **1.3** What is found depends only on the system, the variables and the root folder that an `Environment` has. It keeps no variable that it
  does not need, so that printing one tells no secret.

## KT-INSTALL-2 Places of libraries and 3D models

`install` says where to look. Which folder a variable in a model path stands for is the rule of `pcb_scene3d::kicad` (PV-MOD-8), and only
there.

- **2.1** The user's settings are in the folder that `KICAD_CONFIG_HOME` names, else in `kicad` below `APPDATA`,
  `~/Library/Preferences`, or `XDG_CONFIG_HOME` and `~/.config`.
- **2.2** `Environment::places` gives an `ecad_model::kicad::KicadPlaces`, which `pcb_scene3d::kicad::ModelLibrary` takes: the same program
  folders in which `installs` looks for versions, the models beside each KiCad found, the package of models on Linux, the settings folder, and those variables of the
  environment that name a library of KiCad.
- **2.3** The same value has what `library_project` needs. The settings in use are those of the newest KiCad that is installed, else the
  newest ones. The symbols, footprints and templates beside each KiCad found are KiCad's own. The variables are those of KT-LIBPROJ-4.2; where
  nothing tells the version, they go up to version 11. Variables of the environment whose names do not begin with `KICAD<n>_` are for the
  caller to add. No program is started.

## KT-INSTALL-3 Starting an editor

- **3.1** An editor starts in a process group of its own, in its own folder, with the full path of the file. It goes on when this program
  ends.
