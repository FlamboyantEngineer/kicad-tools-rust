# The board and schematic open in KiCad

The module `live` needs the feature `live` and a native target. It adds `serde_json`. The feature `ipc` alone has `Client`, the messages without
their JSON and the commands for libraries. The tools for agents ([TOOLS.md](TOOLS.md)) need `live-tools`. It has been tested with KiCad 11.0.0-rc1 on
Linux, with the board editor open and with boards and schematics in `kicad-cli api-server`.
On Windows 11, all seven tests in `tests/live.rs` passed over named pipes with the same release
candidate running without a window.

## KT-LIVE-1 Connecting

- **1.1** `Client::connect` takes the first KiCad that answers, in the order of KT-IPC-2.1. `connect_all` gives every one.
- **1.2** A KiCad older than `Options::oldest`, 11 unless a program says otherwise, gives `ApiError::TooOld` with its version and the one needed.
  10.99, the development version, is older than 11. No KiCad before 11 was tried. By the messages that kicad-python published for them, 9.0.5 and
  10.0 have the commands to find a board, to read, create, change and delete its items (9.0.5 not by their ids: `items_by_id`, `patch`), for undo steps,
  the selection, layers, boxes, net classes, text variables, the text of the document and saving it, with the same fields. Those for
  schematics, libraries, checks, exports, variants, flipping and custom rules came with 11, and teardrops have another form before it. A
  command that such a KiCad lacks fails as in 2.4, and the text names its version.
- **1.3** After the first answer every command carries that instance's token, so that another KiCad at the same socket refuses it.
  `KICAD_API_TOKEN` is sent only to the KiCad that `KICAD_API_SOCKET` names: every other one has a token of its own. When that KiCad was
  closed and another is at its socket, the token of the new one counts. `Options::token` is for every instance.
- **1.4** `Server` runs `kicad-cli api-server` for a file that is not open, and stops it when dropped. It has no selection and no
  view. Its libraries have to be loaded first with `Client::load_libraries`, which returns when they are.
  `find_cli` takes the newest one from the search path and KiCad's usual folders, so an older one on the path is no obstacle.
  Each server has a new folder for its socket in the system's temporary folder, which only this user can read and which goes with the
  server; `ServerOptions::folder` names another. One whose path is too long for a socket is an error at once: on Windows KiCad takes 127 characters.
- **1.5** KiCad allows one open step for each program name. The name sent is `Options::name` with the process number, so that a step a
  crashed program left open does not block the next one, and with a number for each `Client`, so that two of one program do
  not share a step. The clones of a `Client` do.
- **1.6** Where no KiCad can be used, `connect`, `connect_any` and `Toolbox::connect` say why: one that is too old, else one that runs and
  refuses or gives no answer, else that none answers.

- **1.7** `ServerOptions` sets the time to start, one minute by default, variables for that KiCad alone, the folder for the socket and how the
  client connects. When KiCad ends or does not answer in time, the error has the last ten lines it wrote to its error output.

## KT-LIVE-2 Commands

- **2.1** `Client::call` sends any message of the API. `src/live/schema.txt` lists them. A field this version does not know is kept
  and sent back unchanged; a type it does not know stays packed.
- **2.2** While KiCad is busy or not ready, a command is repeated for `Options::busy_wait`.
- **2.3** An answer may take `Options::timeout`; exports, checks, fills and imports `Options::long_timeout`, ten minutes by default. A missing answer gives `NoAnswer`,
  for which `is_uncertain` is true: the change may have been made. It is never repeated. The next command connects again.
  A command that could not be sent because this KiCad was closed gives `NotRunning`, and so does one that another KiCad at the
  same socket refuses for the token of the first, unless `Options::token` names it. Neither was carried out.
- **2.4** A command KiCad does not have, or whose editor is not open, gives an error for which `is_unsupported` is true. 11.0.0-rc1 has no
  handler for `set_stackup`, text variables, `library_table`, `search_libraries` and `refresh`.
- **2.5** Names of layers, item types and other enumerations given to a command are checked before it is sent; a wrong one is `Invalid`.
  A value KiCad gave as a number, because this version has no name for it, is accepted. An answer of another type than expected is
  `UnexpectedAnswer`.
- **2.6** Relative paths start at the program's folder, not at KiCad's. A path that is not valid Unicode is `Invalid`.

- **2.7** `ApiError` tells apart what a program reacts to differently, with a short `code` for each: no KiCad (`NotRunning`) and none with
  the document (`NoDocument`), a locked item, one that is not there, a document that changed, a file that is there or cannot be
  written, an argument that makes no sense (`Invalid`) and an answer of KiCad that cannot be read (`UnexpectedAnswer`). `is_not_found` and
  `is_unreadable_model` also know the words with which KiCad says so.

## KT-LIVE-3 Reading

- **3.1** Items are messages with KiCad's field names, lengths in nanometres and Y down. `Message::to_json` and `from_json` use
  the JSON form of Protocol Buffers.
- **3.2** `Board::design` and `Schematic::design` give the open document with its unsaved changes as `read_board` and `read_project`
  give a file. The schematic's sheets come from KiCad, the project's settings from disk. Sheets may be named from their parent's
  folder, from `${KIPRJMOD}` or by a full path. One that KiCad does not give is missing with a diagnostic, never read from disk.
- **3.3** `Schematic` commands reach all sheets. After `on(sheet)` they are limited to that sheet, and new items go there. KiCad 11.0.0-rc1 changes an item of
  another sheet than the root only after `on` its sheet. The tools that change items find the sheet of each.

## KT-LIVE-4 Changing

- **4.1** `commit` makes all changes in its closure one undo step with the given title.
- **4.2** When the closure or KiCad fails, the step is dropped and the document is as before, also after a
  panic and when KiCad's answer to the begin of the step did not arrive. When KiCad does not confirm the drop, the error is
  `StepOpen` with both reasons: changes may be left. After a panic nobody is told.
- **4.3** An item KiCad does not take gives `Rejected` with its place in the list. `patch` checks every item before it sends any.
  Several changes of one item add up, and the item is sent and returned once. Identifiers compare without case.
- **4.4** Three faults of 11.0.0-rc1 to know of. After a dropped change of a footprint in a group it crashes at the next save. Without a
  window it stops answering when a second unit of a part placed in the same session is changed. After opening the file again it does not for some parts, and does for U1 of
  `tests/fixtures/electrical`, with and without properties at its pins.
  So with this version `edit_symbols`, `edit_items` and `change_electrical` refuse to change a symbol of a part that has other units on the sheets,
  before anything is sent and also in a dry run. The error says to save, close and change the file. One unit alone is refused too, since KiCad
  does not tell whether another was changed before. `send_command` and `Document::update` do not look.
  For a part with a copy of its library symbol for itself (`lib_name` in the file), `lib_id` and `definition.id` have the name of the copy and no
  library. A `definition` sent back like that makes KiCad save the copy's name as `lib_id`, and the link to the library is lost. So the tools and
  functions here send a symbol without its `definition` when that does not change, which KiCad keeps as it is. Else, and for symbols that go to another
  sheet, they fill in the library from the text of the schematic. When that does not have the symbol, the change is refused before anything is sent.

## KT-LIVE-5 Footprints and the schematic

- **5.1** `move_footprints` moves pads, drawings, texts, dimensions, tables and zone fills with the footprint. A zone's outline and
  the shapes of a pad are in their own coordinates and stay.
- **5.2** Quarter turns are exact, from any angle. At other angles a rectangle becomes a polygon, its round corners arcs, and places are
  rounded to a nanometre. The API has no form for a text box, a table or a dimension along an axis at other angles: a footprint with one
  is an error, and nothing moves. Whether KiCad takes polygons with arcs and how it counts the height of a dimension was not tried.
- **5.3** A locked footprint is the error `Locked` with its id, and nothing moves.
- **5.4** `update_from_schematic` does what Update PCB from Schematic does. KiCad needs both documents open in the same instance.
  `dry_run` reports and changes nothing.
- **5.5** A footprint named twice makes both moves and is sent and returned once.
- **5.6** Millimetres that are no number or beyond ±2,147.483637, and angles that are no number, are an error before anything is sent.
- **5.7** A footprint with a part of a type this version does not know is an error, and nothing moves: the part would stay behind.
  `geometry::try_transform` and `try_place` give this error and that of 5.2; `transform` and `place` move what they can.

## KT-LIVE-6 Checks

- **6.1** `check` runs KiCad's own rule check on the open document. Findings the user excluded are counted, not listed.
- **6.2** The check uses the zones as they are filled. `refill_zones` fills all or those given and returns when it is done.
- **6.3** A finding is a `Diagnostic` of the model with KiCad's code and ids. Its place is a point of the model, nanometres with Y up,
  so that it is where the readers put the same item.

## KT-LIVE-7 Project settings

- **7.1** Net classes, their assignments and text variables are added to the project's, or with `replace` take their place.

## KT-LIVE-8 Exports

- **8.1** `export` runs any job message (`board.jobs.*`, `schematic.jobs.*`) on the open document and returns the files KiCad names.
- **8.2** A job that fails is an error with KiCad's text; one with warnings returns them.
- **8.3** Without a window, 11.0.0-rc1 exports a board or schematic as it was when it was opened, without later changes, saved or not.
  With a window it exports what is open. `export_current` gives the design as it is now in both cases (KT-TOOLS-5.3).
- **8.4** `export::Kind` names KiCad's exports and gives a job for each with options that make a usable file: a render has light, a
  drawing has layers, a bill of materials has columns. Every option can be changed in the job.

## KT-LIVE-9 Tests

- **9.1** `tests/live.rs` drives a real KiCad and runs only when asked for:
  `KICAD_CLI=<kicad-cli> python3 scripts/clean-build.py test --features live-tools --test live -- --ignored`.

## KT-LIVE-10 Bursts

`BurstBoard` is the open board as an `ecad_edit::Target`. How changes are merged is specified by `ecad-edit` in
pcb-viewer-rust.

- **10.1** A burst is one undo step. It adds tracks, arcs and vias, deletes, and moves footprints, in this order. Zones are
  filled again afterwards. A via between a layer and itself is an error.
  A new via has its own mask, what closes its hole and its lands, or without a finish those of the board setup.
- **10.2** Afterwards KiCad has what the plan says, and what the user changed meanwhile.
- **10.3** `read` gives the board with its unsaved changes, KiCad's ids, and the sizes of the class in force for each net,
  with the width and gap of its differential pairs. It has the name of the net's class, or of all of them with commas between
  when there are several. A class below the minimums of the board setup gets those. The
  limits of custom rules on length and skew are read as in KT-PROJECT-4, those in time are left out. Other custom rules
  are not read, and none when KiCad refuses the rules file. What is locked, itself or by its group, has no id.
  It has no id either when it shares it with another item.
- **10.4** A burst for a board that has changed is refused as `Changed`, also when the only change is that an item it needs
  was deleted, locked or given another item's id, so that `run` merges again. Reordering items alone is harmless.
  Everything is looked up before the first change, so that
  a burst that cannot be made leaves no trace.
- **10.5** The errors that count for taking a burst back are those about copper, holes and parts in each other's way. Open
  connections and findings about looks do not count.
- **10.6** The changes KiCad has no form for (5.2, 5.7, a via between a layer and itself) are left out of a burst as conflicts, with the
  reference or the net they are about, and the rest is applied. `apply` alone, given such a change, fails as a whole with the same
  text.
- **10.7** `use_tuning_patterns` makes KiCad's own tuning patterns out of rows of teeth that an autorouter drew as straight tracks: out,
  along and back, with corners cut at 45 degrees, one or more on one line. Small bumps stay tracks. A pattern has the height, the
  distance and the side of its teeth and none on the other side. It may extend by up to one and a half pitches at either end
  along straight track on the same line. Its target is the length the net had, as KiCad measures it. The two nets of a pair get
  one pattern. Each net must keep its own copper length to within 0.02 mm, including each member of a pair.
  The nets keep their teeth, with a reason, when that fails, when KiCad's check finds a new error (10.5), or when a track
  of the net is locked or in a pattern. Pairs keep their teeth in KiCad 11.0.0-rc1, which finds no coupled tracks in them.
  A pattern is made outside of a commit, so that a net takes several undo steps.
- **10.8** A burst that deletes all tracks of a tuning pattern removes the pattern too. KiCad would keep it without tracks, and lay a
  straight track when it is deleted.

## KT-LIVE-11 Opening an editor

- **11.1** `open_in_editor` first asks every KiCad that run. A design that is open there is used. Another design in an editor of that kind,
  the same board in two, or KiCad's lock file (`~<name>.lck`) beside a design that no API names, is an error, and nothing starts.
- **11.2** Otherwise the editor of the newest KiCad starts (KT-INSTALL-3), when `kicad-cli version` says at least 11.
- **11.3** It then waits until the API names the file, 30 seconds unless told otherwise. An editor that is busy or still loading is asked again; one
  that ends at once, and one that never names the file, are two errors. The editor is left running.
- **11.4** On Windows a KiCad that starts beside another gets a pipe of its own only when a file `api.sock` is there. One is made for that
  time and goes with it; a file that is there already stays.

## KT-LIVE-12 Project editor lifecycle

- **12.1** The GUI window plan targets the schematic, board, symbol or footprint editor of
  one identified project. Opening an existing window and closing an absent one do nothing.
  A reopen saves a present editor before closing it. The host verifies each step and stops
  on the first failure.
- **12.2** A whole-project close saves all its open editors before closing any. A reopen
  starts the manager before restoring exactly the editors that were present.
