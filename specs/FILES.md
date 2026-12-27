# Files, paths and the installed KiCad

## KT-FILES-1 File names

- **1.1** `files::FileKind::of` tells a KiCad file by its ending, or the whole name of a library table, whatever the case.
- **1.2** `files::is_backup` knows what KiCad writes beside a design for itself: `_autosave-…`, `~…`, and all below a
  `<project>-backups` folder.

## KT-PATHS-1 Variables in paths

- **1.1** `paths::expand` replaces `${NAME}` and `$(NAME)`, also in the values, up to eight deep. A name that is not known, or a bracket that does
  not close, gives nothing.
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
