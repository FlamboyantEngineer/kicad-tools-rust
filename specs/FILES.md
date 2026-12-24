# Files, paths and the installed KiCad

## KT-FILES-1 File names

- **1.1** `files::FileKind::of` tells a KiCad file by its ending, or the whole name of a library table, whatever the case.
- **1.2** `files::is_backup` knows what KiCad writes beside a design for itself: `_autosave-…`, `~…`, and all below a
  `<project>-backups` folder.

## KT-PATHS-1 Variables in paths

- **1.1** `paths::expand` replaces `${NAME}` and `$(NAME)`, also in the values, up to eight deep. A name that is not known, or a bracket that does
  not close, gives nothing. `split_variable` gives the variable a path starts with, and `text_variables` those of a `.kicad_pro`.
- **1.2** `model_library_version` knows the variables that stand for KiCad's library of 3D models: `KICAD<n>_3DMODEL_DIR`,
  `KICAD_3DMODEL_DIR` and `KISYS3DMOD` of KiCad 5.
- **1.3** `without_prefix` takes `\\?\` and `\\?\UNC\` from a Windows path. KiCad and its tools get no path with them.

## KT-INSTALL-1 Finding KiCad

- **1.1** `install::Environment::installs` lists each KiCad on the search path and in the usual folders: `KiCad/<version>/bin` below the
  program folders of Windows and the user's own, the bundle in `/Applications`, and `/usr/bin`. The newest comes first;
  without a version in the folder, the order of the path counts. Editors on macOS are bundles inside the bundle.
- **1.2** `cli_version` asks a `kicad-cli` for its version and gives up after ten seconds.
- **1.3** What is found depends only on the system, the variables and the root folder that an `Environment` has. It keeps no variable that it
  does not need, so that printing one tells no secret.

## KT-INSTALL-2 Settings and 3D models

- **2.1** `settings` reads the variables of `kicad_common.json` for each version in the user's settings folder. A damaged file is passed over. The
  newest major version comes first, and of one the release before the development versions.
- **2.2** `model_folders` lists the folders a variable in a model path may stand for: what the settings say, those of the asked version first;
  for KiCad's own variables also the environment, the KiCad of that version, and then the libraries of every other version, the newest
  first. Only full paths of folders that are there count, and none on a network that settings name. Other variables of the environment
  never count.

## KT-INSTALL-3 Starting an editor

- **3.1** An editor starts in a process group of its own, in its own folder, with the full path of the file. It goes on when this program
  ends.
