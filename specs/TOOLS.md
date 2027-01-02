# Tools for agents on the open board and schematic

`live::tools`, with the feature `live-tools`, offers what [LIVE.md](LIVE.md) can do as tools: a name, a description and a JSON schema for each, and one call that takes
and returns JSON. A server for the Model Context Protocol passes them on as they are. Tested with KiCad 11.0.0-rc1
on Linux with and without a window, and on Windows 11 through `kicad-cli api-server` without a window.

| Group | Tools |
|---|---|
| Any document | `get_session`, `list_items`, `get_items`, `get_item_schema`, `edit_items`, `get_selection`, `select_items`, `run_design_checks`, `get_design_changes`, `save_document`, `revert_document`, `export_file`, `send_command` |
| Board | `list_nets`, `get_footprint_pads`, `edit_footprints`, `add_footprints`, `add_tracks`, `edit_tracks`, `create_groups`, `create_placement_areas`, `repeat_layout`, `check_connectivity`, `list_track_corners`, `fillet_tracks`, `snap_to_grid`, `refresh_footprints`, `update_pcb_from_schematic` |
| Zones | `list_zones`, `add_zones`, `edit_zones`, `reorder_zones`, `merge_zones`, `refill_zones` |
| Schematic | `list_schematic_nets`, `get_symbol_pins`, `place_symbols`, `connect_pins`, `edit_symbols`, `add_sheets`, `copy_sheet`, `reuse_sheet`, `move_to_sheet`, `check_schematic_layout`, `update_schematic_from_pcb`, `get_electrical_properties`, `edit_electrical_properties` |
| Settings | `get_settings`, `update_settings`, `update_net_classes` |
| Libraries | `list_libraries`, `find_library_items`, `get_library_item`, `reload_libraries`, `open_footprint`, `find_library_uses`, `manage_library`, `manage_library_items`, `extract_library_items`, `restore_library_backup`, `compare_footprints` |
| Pictures and models | `capture_image`, `measure_3d_models` |

## KT-TOOLS-1 The tools

- **1.1** Every tool has a name of its own, a description and an object schema that allows no other arguments. An object inside it with
  named members allows no others either.
- **1.2** Arguments are checked against that schema at every level before KiCad is asked. An unknown argument or member, a missing one, one
  of the wrong type, a value that is not among those listed (in this exact spelling) and a number out of range are errors that name it
  by its path, such as `changes[2].side`. `null` counts as not given, and one text as a list of one. The names of fields, nets and
  settings are free.
- **1.3** `Effect` says whether a tool only reads, edits the document in one undo step, or writes files or settings outside KiCad's undo.
  `Scope` says what it works on: the board, the schematic, either, libraries or every KiCad.
- **1.4** Lengths are millimetres with Y down, angles degrees. `get_items`, `edit_items`, `get_settings`, `update_settings` and
  `send_command` use KiCad's own messages in JSON, with nanometres.
- **1.5** `Toolbox` holds every KiCad that answers. A tool takes the board or schematic that is open; where both are, `document` says
  which. Several open boards, which the error names, and a KiCad that is busy or gives no answer, are an error: the tool never takes the other document
  instead. A KiCad that was closed is left out. Library tools ask each until one has the libraries. `reload_libraries` asks all.
  When none of them did it, the error is that of a KiCad that has the command.
- **1.6** Long lists come in parts, with `total` and `next_offset`.
- **1.7** A list that limits what a tool takes (`ids`, `nets`, `kinds`, `layers`, `targets`, ...) is an error when it is empty: it fits nothing, and
  is never taken for all. A net name or an id that is not there is an error; a pattern that fits nothing is not. An argument for the other
  kind of document is an error.
- **1.8** A length or place beyond ±2147 mm is an error, as is a width, size or grid that is not above 0. Tracks, vias and copper zones go on
  copper layers only.
- **1.9** `list_items` with a `region` gives the items placed in it, tracks and arcs when they lie inside whole. Zones, shapes, groups,
  dimensions and tables have no place of their own: they are given with their `box` when it reaches into the region. Those KiCad has no
  box for are counted in `without_place`.
- **1.10** `Toolbox::refresh` lets go of a KiCad that was closed or started anew and takes in new ones. A connection to one that still runs, also one that
  is busy or gives no answer, stays with its snapshots. `board`, `schematic` and `clients` give what the tools work on.
  `Session` keeps a `Toolbox` for a program that runs longer than KiCad's windows. It connects at the first call and refreshes when what a
  call needs is not open. It repeats that call once, unless KiCad got a command before that may have changed something.
- **1.11** `Toolbox::target` gives the document a call would change, or whose project it would, with the same rules as the call. It is `None`
  for reads, dry runs, exports and libraries, and for a `send_command` that is not for one document or whose name starts with `Get`.
- **1.12** `Toolbox::on` limits the tools to documents of the host's choice, and to the KiCads that have them open.
- **1.13** `get_items` and `send_command` answer a file or picture inside an item, such as an embedded 3D model, by its size in bytes
  (`dataLeftOut`, `imageDataLeftOut`), not by its data. An update in `edit_items` that repeats this keeps the data, found by the
  name of the file. A new item cannot leave data out, and one that does is an error.
- **1.14** `is_plain_command` tells a host which commands of `send_command` only ask, show, select or change what is in the open document.
  Every other command, also one that is new in the schema, is not plain: saving, loading, closing, exports, actions of the editor and libraries.

## KT-TOOLS-2 Editing

- **2.1** An editing tool makes one undo step, or changes nothing when any part fails. `description` names the step.
- **2.2** With `dry_run` it reports and changes nothing. A dry run sends no change, creation or deletion: 11.0.0-rc1 crashes at the next save
  after a dropped change of a footprint that is in a group, and a step that KiCad does not drop would stay. New items are then listed
  without an id. Only what KiCad has to show first (footprints from a library, new items on a sheet) is made and dropped again. When
  KiCad does not drop it, the call fails with `StepOpen` (KT-LIVE-4.2) and says that the changes are there.
- **2.3** `get_session` gives a revision of each document, made from its items. Zone fills do not count, also those inside footprints, so
  refilling keeps it. An edit with an `expected_revision` that is no longer the document's is refused before
  anything else is looked at, also in a dry run and when there would be nothing to change.
- **2.4** Moving a locked footprint is an error without `move_locked`. `edit_tracks` leaves locked items and counts them;
  only `include_locked`, or a call that does nothing but lock or unlock, reaches them. A locked zone is an error (KT-TOOLS-9.4).
- **2.5** All changes of a call are worked out and checked before the first is sent, and `applied` is only true when something was sent.
  A footprint that cannot be turned or moved whole (KT-LIVE-5.2, 5.7) is such an error.

## KT-TOOLS-3 Board

- **3.1** `edit_footprints` finds footprints by reference or id, and only when none has that name by a pattern with `*` and `?`: `REF**` is
  the reference of parts without a number. A name that fits nothing is an error, and so are a `reference` that several have and an `x`
  with a `y` for several. Every change is made on copies before a footprint is flipped or changed. A model to remove is named by its file
  name, its path or a pattern of either; one that no footprint of the change has is an error. Footprints that are as asked for already are
  listed as `unchanged`.
- **3.2** `edit_tracks` changes or deletes what fits all its filters, and needs one. A via fits `layers` when it goes through one of them
  and `kinds` names vias. Only locked items stay (2.4); what is as asked for already is not sent, and is counted as `unchanged`.
- **3.3** `repeat_layout` gives the footprints of other channels the place, angle and side their counterparts in the source sheet have from
  the anchor. Counterparts have the same symbol in the same sheet file. Copper is copied when all its nets have a counterpart; nets
  that do not are named. Copper that is there already is not added again, nor is a sheet laid out twice that is named twice. Rule areas
  whose outline is around the source's footprints are copied with their rules; placement areas, teardrops and copper without a net are
  not.
- **3.4** `check_connectivity` gives the groups of pads that copper does not join, from KiCad's own connectivity. One
  question goes along all nets at once, so their number does not add to the questions.
- **3.5** `fillet_tracks` rounds a corner where exactly two tracks of one net, layer and width meet. It skips corners on pads and vias, at
  locked tracks and where a track is too short, and says so with a text and a code (KT-OPS-2.2). It also skips a corner when an end, a crossing track, an arc, a via or a pad
  of the net touches a piece that the arc replaces and not what stays of the tracks: it would lose its contact.
- **3.6** `snap_to_grid` rounds each place by itself, from the board's grid origin.
- **3.7** `refresh_footprints` takes drawing, pads and models from the library. The footprint keeps its identifier, place, side, fields,
  attributes and link to the symbol, and pads the net of the pad with the same number. A field that the
  footprint has stays with its text and place, also when the library has one of that name.
  Embedded models travel with their links. Unrelated attachments stay in place. When a name
  already holds different data on the board, the incoming model and its links take a free name.
  A missing embedded model stops the refresh before any footprint changes.
- **3.8** `add_tracks` takes the two layers of a via in either order: front and back make a through via, one outer layer a blind and none a
  buried one. A micro via needs its layers. A via's drill is smaller than its diameter, also after `edit_tracks`.
- **3.9** An outline needs an area, and so does each of a zone's `holes`: areas inside the outline that are not part of the zone, such as
  the place of another net's plane. An outline that crosses or touches itself is an error.

## KT-TOOLS-4 Schematic

- **4.1** A pin's place is that of the symbol, turned and then mirrored. `away` is the direction from the symbol.
- **4.2** `place_symbols` takes the next free number for a symbol without a reference, and refuses a reference and unit that is placed.
  Free numbers start after those the call itself gives. A reference has its own argument and is refused in `fields`.
- **4.3** A net on a pin becomes a power symbol when the schematic or the power library has one by that name, else a label of the kind
  asked for. Both face away from the symbol. Pins that lie on each other get one, and different nets for them are an error.
- **4.4** `connect_pins` leaves a pin that is on the net, and refuses one that is on another named net. Wires have one bend at most. A
  junction is added where three ends meet or an end lies on a wire. A net asked for as global or power is not the local one of that name,
  and a local net counts only on the pin's sheet or one above it. One call that would put two nets on one place or wire is an error.
  Pins that a new wire runs over without being asked to are listed in `wires_over_pins`.
- **4.5** `edit_symbols` gives values, fields and a new library symbol to every unit of a part, and says which pins moved.
  A repeated unit number on different symbols or different library links mean that a numbered reference names separate
  parts. Such part edits require explicit symbol IDs and reach only the selected symbols.
  Parts without a number are changed one by one. A new reference is not one that another part has after all changes of the call, so two parts
  can swap theirs. A turn takes the fields along. A symbol on a sheet file that is used twice moves in all places; the reply names them.
  KiCad 11.0.0-rc1 can crash on parts with several units, so they are refused there, as in `edit_items` and `edit_electrical_properties` (KT-LIVE-4.4).
- **4.6** A new sheet needs a file that does not exist. KiCad would give a sheet with a file in use an empty page, and overwrite the file
  with it. `reuse_sheet` is for that. The file is named from the project's folder and written into the sheet from its parent's folder. It is
  compared with the files of all sheets, saved or not, by where the names lead and without case, and with what is on disk. When the parent's
  folder has a file of the name given, the call is refused as well. A link that leads out of the project is refused.
- **4.7** `copy_sheet` makes a new sheet with a copy of all items, with new references. It takes two undo steps. `rename_nets` changes the
  labels and the sheet pins of that name; a name that is on neither is an error.
- **4.8** `move_to_sheet` moves parts with the wires, labels and power symbols that connect nothing else. A net that goes on gets a
  hierarchical label and a sheet pin, or a power symbol or global label when it had one. A local power symbol counts as a local label. A net
  without a name gets one from a pin, `U1_Q`, or `U1_Q_N` for a pin with a bar; when that is in use, one with the pin's number. It compares the pins that are connected
  before and after, and lists differences with a warning. `check_schematic_layout` lists symbols, sheets and labels (local, global and hierarchical) on each other, wires
  through symbols, and what is off the grid. KiCad gives no sizes for texts; those are estimates. Each
  problem has a code (KT-OPS-3.6).
- **4.9** `reuse_sheet` writes a second sheet with the same file into the saved files, gives everything below it new references and page
  numbers, and has KiCad read them again. It needs a saved schematic and loses the undo history. When KiCad does not show the new
  sheet, the old files are put back. The files are backed up and changed as in 7.6, and the reply names the backup. Refused before anything
  is written: a file outside the project's folder, and one that has no place for every symbol KiCad shows on its sheet. The added entries
  keep the file's LF or CRLF line endings.
- **4.10** `get_design_changes` compares the items with those of one of its last eight answers. A revision of another document is refused.
- **4.11** A new sheet's name is not empty, has no slash, and is not that of another sheet below the same parent.
- **4.12** `update_schematic_from_pcb` takes over the usual parts without those switched off, or only those switched on. With everything off it
  is an error.
- **4.13** Symbols are named as footprints are (3.1): by reference or id, and only when none has that name by a pattern, so `R?` is the part
  without a number while there is one. A `reference` that names one part, for a change, a connection or the end of a wire, is an error when it
  fits several. The units of a part with a number are one part; several parts called `R?` are told apart by their ids.
- **4.14** `get_electrical_properties` gives the properties of [EM-AWARE.md](EM-AWARE.md) of symbols, pins, labels and directives with the version of the schema and the revision of the
  schematic. `own` and `library` have the texts. `effective` has what `ecad_model::electrical::resolve` makes of this one object with its symbol and library, each value with its
  origin and what it replaces, and `faults` what is wrong. What labels say about the net of a pin is not joined.
- **4.15** `edit_electrical_properties` makes the changes of KT-OPS-3.7. `objects` has the changed ones as they are afterwards, in a dry run as they would be. Conflicts are listed
  by the place of their change. `value` takes a number, a text, a list of ranges, or an object with volts by name for `supply_rails_v`.

## KT-TOOLS-5 Exports and settings

- **5.1** `export_file` writes inside the project's folder only, and does not overwrite unless asked. `Toolbox::output_folders` allows other
  folders, which a whole path names. A link that leads out of one does not count as inside.
- **5.2** `update_settings` changes the members given and leaves the others. A member that the section does not have is an error. Without
  `document` it is the board, and the schematic only when no board is open; the reply names the document. The names of variants are checked
  before the first change.
- **5.3** Exports and pictures show changes that are not saved. For a KiCad without a window, whose exports miss them (KT-LIVE-8.3), a
  copy of the design in a temporary folder is opened in a second one and exported from. It needs `kicad-cli`. A sheet that is named
  by an absolute path outside the project has to be saved first. The copy names its sheets by their places in the copy, also those named
  by `${KIPRJMOD}` or their whole path.
- **5.4** `update_net_classes` checks all names and numbers before it changes anything. The reply lists nets and patterns that are still
  assigned to a class it deleted.

## KT-TOOLS-6 Tests

- **6.1** `tests/live.rs` runs the tools against a KiCad 11 without a window, when asked for as in KT-LIVE-9.

## KT-TOOLS-7 Changing libraries

The tools change the files themselves, because 11.0.0-rc1 has no command for it. The open project is the one of the open documents;
`projects` names others that follow. The work on the files is that of [LIBRARY-PROJECT.md](LIBRARY-PROJECT.md).

- **7.1** `find_library_uses` lists where a library or an item is used: symbols on sheets and their copies in the file, footprint fields of
  symbols on sheets and in libraries, and footprints on boards. The open designs count as they are, the others as their files are. The
  search takes the designs in a project's folder and every sheet they name, wherever it is, and the global symbol libraries that are not
  KiCad's own. `not_searched` names sheets and libraries that could not be found or read. Not followed: links to folders (their sheets are,
  when a sheet names them), and folders with a project of their own. The `file` of each use has `/` between folders on all platforms.
- **7.2** `manage_library` creates, adds, renames, moves, removes and deletes libraries and points a table row elsewhere.
  `manage_library_items` copies, moves, renames and deletes symbols and footprints. A derived symbol only goes
  where the one it is derived from is; another symbol by that name is an error. When the same call takes the parent along under a new name,
  the derived symbol follows it. A folder with a file for each symbol, as KiCad 10 has them, can be copied from and not changed.
- **7.3** What moves or is renamed takes its uses along: table rows, sheets, boards and footprint fields (KT-TABLE-3). `notes` names what
  keeps the old name: sheets that were not found, and global symbols when the global table does not list the library.
- **7.4** Refused, before anything is written: a name that is taken, KiCad's own libraries, a design with unsaved changes that has to
  change or that uses what is moved or renamed, one that another program has open, a read-only file, files and folders outside the folder
  that holds the project's folder without `outside`, and without `ignore_uses` removing or deleting what is used in the files or in the open
  design, or when a sheet that could not be searched leaves that open. Places are compared without links.
- **7.5** `dry_run` makes the same checks and reports the files that would change.
- **7.6** All files change or none: when one cannot be written, those before it are put back. The old files are first copied to
  `library-backups` in the project's folder. Each file is written beside the old one under a free name and then takes its place. A link stays a
  link, and the file it leads to changes. Nothing is written when a file is read-only, or changed after it was read.
- **7.7** `restore_library_backup` puts them back byte for byte. It refuses when a file changed since, without `force`, and makes a backup
  itself. A backup names the project's files from its folder, so that it stays right in a project that was moved or copied. Without
  `outside` or `force` it changes nothing outside that folder, by name or through a link. Folders that the change made go when nothing
  is left in them, and those it removed come back.
- **7.8** Afterwards KiCad reads the changed designs and libraries again, which ends their undo history. 11.0.0-rc1 reads a changed
  table only when the project is opened again; the answer says so.
- **7.9** `compare_footprints` compares footprints of the same names in two libraries. Ids, the program's version, the order of items and
  the spelling of numbers do not count. A damaged footprint is `unreadable`, with the reason.
- **7.10** A table row of the type `Table` names another table, as KiCad 10 lists its own libraries. Those count as listed where the row is.
  Tables may name each other up to the limit in KT-LIMIT-3, and each is read once. Such a row can only be removed, and the uses of all its
  libraries count.
- **7.11** Addresses may use `KIPRJMOD`, the variables in KiCad's settings and those of the system, which come first. The latter are
  those of this program, which may differ from KiCad's. `KICAD<n>_SYMBOL_DIR`, `_FOOTPRINT_DIR` and `_TEMPLATE_DIR` come from KiCad;
  `KICAD<n>_3RD_PARTY` is the folder `3rdparty` beside its folder for the user's templates, when there is one.
- **7.12** A design without a project is refused: it has no folder for tables and backups.
- **7.13** The global table is only changed with `scope: "global"`. A note says that other projects were not searched, or that a new library
  hides a global one of its name. A restore needs no `scope`.
- **7.14** Links stay links: the file one leads to is changed, and its place has to be allowed (7.4). To delete a library that is a link to
  a file takes away the link alone.
- **7.15** `extract_library_items` takes symbols out of the open schematic, from all its sheets, or footprints out of the open board, into a
  library of the table (KT-TABLE-6). They are as they are in KiCad, with unsaved changes. The design does not change and keeps its links.
  A taken name is refused without `replace`, and so are two items that would get the same id, a library that is a folder with a file
  for each symbol, and what 7.4 says of places and files.

## KT-TOOLS-8 Pictures and 3D models

- **8.1** `capture_image` draws a board, a sheet or one footprint as SVG, cut to a region or to the items given, or a board or a footprint
  in 3D as PNG. `image` is the file, in a folder of its own in the system's temporary folder. The caller deletes that folder.
- **8.2** `region` is the part shown, in millimetres of the document, so that a place in the picture can be found on the board.
- **8.3** One footprint is drawn on a board of its own with the settings and layers of the open one, in a second KiCad without a window.
  All its pads and drawings are in the picture, however it is turned. 3D models named from the project's folder are found.
- **8.4** `measure_3d_models` gives the size and area of each model of a footprint, its lowest and highest point, and those over each region
  asked for. Heights count from where KiCad seats parts on the footprint's side, away from the board. The numbers come from KiCad's
  own export, so they include offset, rotation and scale.
- **8.5** A model whose file is missing or cannot be read, that is hidden or has no solid shape is listed in `not_measured`. Where some of
  several models at one place are missing, each is exported by itself, up to the limit in KT-LIMIT-3, so that none gets the numbers of
  another.
- **8.6** KiCad is asked for a sheet by its page number. Without one, or when another sheet has the same, a picture of it is an error.
- **8.7** An argument of `capture_image` that does not go with the view or the document is an error, as is an item with nothing to show. A
  region may have its corners in any order.
- **8.8** `Toolbox::capture` takes the same picture and returns its bytes, its format, and what the tool says of it. No file or folder stays.
  `Picture::with_background` puts a color behind a drawing.
- **8.9** A 3D model that a footprint or its board holds is written to a file for the picture or the measurement, because 11.0.0-rc1 can fail to
  read it from the board. The answer has the name of the design.

## KT-TOOLS-9 Zones

- **9.1** `list_zones` gives every setting of a zone by the names that `add_zones` and `edit_zones` take, its lock, the box and area of its outline,
  and for each layer the area of its copper and in how many pieces it is. Zones come in the order in which KiCad fills them: the higher
  priority first, and between equal ones the larger identifier; rule areas are last. `overlaps` names the zones that share a layer and
  area, and says which of the two wins there. Arcs of an outline are given as corners at most 2 µm off, and counted. Teardrops
  are counted; `types` or an id shows them. Zones of footprints are given on request, without their place.
- **9.2** `add_zones` makes copper zones, zones on other layers and rule areas, which keep something out or hold the footprints of a sheet,
  component class or group. The outline is given by its corners, taken from a drawn polygon, rectangle or circle, or is the box around
  the board's edge. `like` copies a zone but for its name, lock and priority. Without a `priority` a zone gets the first that no zone has,
  as in KiCad. A layer that the board does not use, a name that is taken and a setting that the type of the zone does not have are
  errors, as are values that KiCad's dialogs refuse.
- **9.3** `edit_zones` changes what is given and nothing else, and deletes, in one undo step. `cut_outs` takes areas away. Of a zone that falls
  apart, the largest piece stays the zone, and each other one becomes a zone without a name. After a cut or a merge, arcs of the outline
  are corners.
- **9.4** KiCad 11.0.0-rc1 unlocks a zone that is changed through its API, and does not tell which are locked. The tools read the lock from the
  board's text. Changing a locked zone is an error without `include_locked`. Afterwards it is locked again with the editor's own
  action, a step of its own, and the selection is put back. That needs KiCad's window: without one, `locked: true` is an error, and a zone
  that was locked is named in `notes`. The API also drops how the openings of a hatch are smoothed and the link of a placement area:
  `notes` says so, also for `edit_items`.
- **9.5** `reorder_zones` puts zones in a given order, moves one to the top or bottom, past the next one that it overlaps, or above or below
  another, or orders all of them: where two of different nets overlap, first is the one with at least a fifth more pads and vias of its net
  there, else the smaller one. As few priorities as possible change. Zones that are put in place share no priority with a neighbor. A
  locked zone keeps its priority; when the order is not possible then, that is an error.
- **9.6** `merge_zones` joins zones of one net, type and set of layers. They have to touch. The first keeps its identifier and settings, and gets
  the highest priority.
- **9.7** A change of what is copper clears the fills of the changed zones and then fills all zones, in a step of its own, unless `refill` is
  false. When filling fails, the change stays and `notes` says it. `refill_zones` fills all zones or those named, or takes their copper
  away with `unfill`.

## Not covered

- Routing a board automatically.
- What the API has no field for: the defaults for new zones, how hatch openings are smoothed, and whether a fill is out of date.
- What 11.0.0-rc1 has no command for: text variables, writing the stackup, adding a library to a table.
