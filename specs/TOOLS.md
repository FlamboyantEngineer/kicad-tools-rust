# Tools for agents on the open board and schematic

`live::tools` offers what [LIVE.md](LIVE.md) can do as tools: a name, a description and a JSON schema for each, and one call that takes
and returns JSON. A server for the Model Context Protocol passes them on as they are. Tested with KiCad 11.0.0-rc1 on Linux, with and
without a window.

| Group | Tools |
|---|---|
| Any document | `get_session`, `list_items`, `get_items`, `get_item_schema`, `edit_items`, `get_selection`, `select_items`, `run_design_checks`, `save_document`, `revert_document`, `export_file`, `send_command` |
| Board | `list_nets`, `get_footprint_pads`, `edit_footprints`, `add_footprints`, `add_tracks`, `edit_tracks`, `add_zones`, `refill_zones`, `create_groups`, `create_placement_areas`, `repeat_layout`, `update_pcb_from_schematic` |
| Schematic | `list_schematic_nets`, `get_symbol_pins`, `place_symbols`, `connect_pins`, `edit_symbols`, `add_sheets`, `copy_sheet`, `update_schematic_from_pcb` |
| Settings | `get_settings`, `update_settings`, `update_net_classes` |
| Libraries | `list_libraries`, `find_library_items`, `get_library_item`, `reload_libraries`, `open_footprint` |

## KT-TOOLS-1 The tools

- **1.1** Every tool has a name of its own, a description and an object schema that allows no other arguments.
- **1.2** Arguments are checked before KiCad is asked. An unknown argument, a missing one and one of the wrong type are errors that
  name it.
- **1.3** `Effect` says whether a tool only reads, edits the document in one undo step, or writes files or settings outside KiCad's undo.
- **1.4** Lengths are millimetres with Y down, angles degrees. `get_items`, `edit_items`, `get_settings`, `update_settings` and
  `send_command` use KiCad's own messages in JSON, with nanometres.
- **1.5** `Toolbox` holds every KiCad that answers. A tool takes the board or schematic that is open; where both are, `document` says
  which. Library tools ask each until one has the libraries.
- **1.6** Long lists come in parts, with `total` and `next_offset`.

## KT-TOOLS-2 Editing

- **2.1** An editing tool makes one undo step, or changes nothing when any part fails. `description` names the step.
- **2.2** With `dry_run` it reports and changes nothing. Changes of existing items are then not sent: 11.0.0-rc1 crashes at the next save
  after a dropped change of a footprint that is in a group.
- **2.3** `get_session` gives a revision of each document, made from its content. An edit with an `expected_revision` that is no longer the
  document's is refused.
- **2.4** Moving a locked footprint is an error without `move_locked`. `edit_tracks` leaves locked items and counts them.

## KT-TOOLS-3 Board

- **3.1** `edit_footprints` finds footprints by reference, by a pattern with `*` and `?`, or by id. A name that fits nothing is an error.
- **3.2** `edit_tracks` changes or deletes what fits all its filters, and needs one.
- **3.3** `repeat_layout` gives the footprints of other channels the place, angle and side their counterparts in the source sheet have from
  the anchor. Counterparts have the same symbol in the same sheet file. Copper is copied when all its nets have a counterpart; nets
  that do not are named. Copper that is there already is not added again.

## KT-TOOLS-4 Schematic

- **4.1** A pin's place is that of the symbol, turned and then mirrored. `away` is the direction from the symbol.
- **4.2** `place_symbols` takes the next free number for a symbol without a reference, and refuses a reference and unit that is placed.
- **4.3** A net on a pin becomes a power symbol when the schematic or the power library has one by that name, else a label of the kind
  asked for. Both face away from the symbol. Pins that lie on each other get one.
- **4.4** `connect_pins` leaves a pin that is on the net, and refuses one that is on another named net. Wires have one bend at most. A
  junction is added where three ends meet or an end lies on a wire.
- **4.5** `edit_symbols` gives values, fields and a new library symbol to every unit of a part, and says which pins moved.
- **4.6** A new sheet needs a file that does not exist. KiCad would give a sheet with a file in use an empty page, and overwrite the file
  with it. So one file for several sheets has to be made in the editor.
- **4.7** `copy_sheet` makes a new sheet with a copy of all items, with new references. It takes two undo steps.

## KT-TOOLS-5 Exports and settings

- **5.1** `export_file` writes inside the project's folder only, and does not overwrite unless asked.
- **5.2** `update_settings` changes the members given and leaves the others.

## KT-TOOLS-6 Tests

- **6.1** `tests/live.rs` runs the tools against a KiCad 11 without a window, when asked for as in KT-LIVE-9.

## Not covered

- Routing a board automatically.
- What 11.0.0-rc1 has no command for: text variables, writing the stackup, adding a library to a table.
