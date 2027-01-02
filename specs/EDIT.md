# Changing boards and schematics

`kicad_tools::edit`, with the feature `edit`: changes of a `.kicad_pcb` or `.kicad_sch` file that no KiCad has open. How changes of a board are
planned and merged with a board that changed meanwhile is specified by `ecad-edit` in pcb-viewer-rust. For what is open in
KiCad 11 there is [LIVE.md](LIVE.md).

The tests read the changed text with this crate. A check with KiCad itself is still to be made.

## KT-EDIT-1 Result

- **1.1** The text is changed in place. Every byte that no change is about stays, with its line ends, whether this crate reads it or not.
- **1.2** Files of KiCad 6 and newer are changed in the form of their version: `tstamp` or `uuid`, numbered or named nets, `at` or `transform`. Tracks,
  vias and footprints of KiCad 5 with a `tstamp` are changed too; curved tracks are an error there.
- **1.3** All changes are made or none. `EditError::Refused` has the changes that a file cannot hold, by their places in the list, each with the
  designator of the part or the net and place of the copper. The changed text is read back, and parts, pads, texts, zones and new copper have
  to be where they were planned; else it is `EditError::NotAsPlanned`.
- **1.4** Ids are KiCad's own and stay when it saves the board. No id has what is locked, itself or by its group, and what shares its id
  with another item. An item that is locked by now is not changed. Before writing, `BoardFile` checks that each id to
  remove or move still belongs to the expected item, including its geometry and net. A reassigned id causes a retry
  even if the board has the same copper. Reordering items alone does not.

## KT-EDIT-2 Tracks and vias

- **2.1** New items go after the last track or via, each on a line of its own that is indented like that one. `Changed::added` has
  their ids in the order of the changes. The same changes of the same text give the same ids.
- **2.2** Places and sizes are exact to the nanometre, and arcs are given by three points. A net has to be on the board. A place more than 2.1 m from the
  origin is an error.
- **2.3** A new via that names no finish makes no choice of its own: it has the solder mask and filling of the board setup, which `kicad.edit.via-as-board-setup`
  says where they are not those of a plain via, and the same land on all layers. One with a finish, also a plain one, gets its mask, what closes its hole and its lands, in
  the form of the file's version and only where they differ from the board setup. A land no larger than the hole is one that is removed where nothing connects. How far the
  mask is open is up to the board. What the version has no form for (mask and lands of one via before KiCad 9, filling before KiCad 10)
  is not written, and `kicad.edit.via-finish-not-written` counts these vias. One that does not go through the whole board is `blind`.
- **2.4** A removed item also leaves its group or tuning pattern.
- **2.5** A group goes with its last member.

## KT-EDIT-3 Parts

- **3.1** Only the place and the angle of the footprint change, and what the file states for the whole board: the angles of its pads and texts, the
  points and fills of its zones, and its dimensions. From version 20260616 on the outline of its zones is relative and stays.
- **3.2** A quarter turn is exact. Any other is rounded to a nanometre.
- **3.3** The outlines that a file stores for texts in an outline font (`render_cache`) are for the old place and go; KiCad makes them again.
- **3.4** A footprint with a dimension along an axis or a barcode can be moved but not turned. One with an item of an unknown kind cannot be moved, since
  that may have places on the board.
- **3.5** A move needs an `at` or a `transform` on the footprint. A turn also needs an `at` on each pad. Missing coordinates
  and angles in a `transform` default to zero and are added as needed. Readback checks the angles of parts and pads to one
  millionth of a degree modulo a full turn, including items whose centres did not move.

## KT-EDIT-4 Files

- **4.1** `BoardFile` is a file as an `ecad_edit::Target`. Its rules are those of KT-PROJECT-8 from the `.kicad_pro` and `.kicad_dru` of the same name beside it, and what of
  them is not used is in the diagnostics of a burst.
- **4.2** Nothing is written when KiCad's lock file (`~<name>.lck`, `files::lock_file`) is beside the file, when the file is read-only, or when it is no longer the one that was
  read: the burst is then planned again, and `change_fields_in_file` makes its changes in the new file. KiCad locks only the root sheet of a project, so for a sheet the locks of all
  sheets count from its folder up to the first with a `.kicad_pro` (`files::schematic_lock`), unless the sheet has a project file of its own name.
- **4.3** The new file takes the place of the old one in one step, after its data is on the disk. The version of the user stays beside it as
  `<name>.bak`, or `<name>.2.bak` and so on when that name is taken; edits in a row have the one from before the first. With `Keep::Nothing` there is
  none. A folder `<name>.editing` is there during an edit; one that is there already stops it.
- **4.4** A link stays one, and its target changes.
- **4.5** Zones are not filled. `kicad.edit.zones-not-filled` counts those that have to be filled again in KiCad.
- **4.6** `BoardFile::change_stackup` writes the result of `pcb::change_stackup` with the same care.

## KT-EDIT-5 Fields of schematic parts

`change_fields` sets texts of many parts in the text of a `.kicad_sch` file.

- **5.1** Only the text of a changed field is written. A part with several units on the sheet gets it in all of them.
- **5.2** A part is named by its designator, also that of one of its instances, or by its `uuid`. Symbols that only share a designator, such as `R?`,
  are the conflict `SeveralParts` with their ids. Multiple units must have distinct positive integer numbers.
  A missing unit is 1 and leading zeros do not distinguish units. `change_fields_of` takes only the designators of some designs, each named by the
  `sheet_id` of its root sheet, as a sheet keeps those of other projects too. They all count when no part is in one of the designs.
  `design_ids` uses the same top-level sheets as the project reader. The project’s non-nil root UUID takes precedence over the one in the sheet.
  `sheet_id` returns no ID for a file of another kind. A field is named in its own case, else in any case.
- **5.3** A field with another text than `FieldChange::was` stays and is a conflict. One that has the new text already is nothing to do. The designator cannot be changed.
- **5.4** A name or text with a line break, or one that would read back as another text, is an error.
- **5.5** A field that the part does not have is added, hidden and at the place of the symbol, in the form of the version of the file.
  Before KiCad 7, a new field takes the next number after the highest one. If that number would overflow, the edit fails.
  Existing fields can still be changed.
- **5.6** The parts of all places of a sheet share their fields, which `kicad.edit.shared-part` says. The root sheet of a KiCad 6 schematic
  repeats values and footprints and goes before the other sheets: they are changed there too, for parts on other sheets as well. Changing
  only a child sheet gives `kicad.edit.values-in-root-sheet`. What a variant has in place of a field stays.
- **5.7** `exclude_from_simulation` takes parts out of the simulation. `exclude_from_simulation_of` uses the same design IDs as `change_fields_of`. A file before version 20231120 has no place for that and is `TooOld`. Save it in KiCad 8 or newer first.

## KT-EDIT-6 Electrical properties

`change_electrical` sets and takes off the properties of [EM-AWARE.md](EM-AWARE.md) in the text of a `.kicad_sch` or `.kicad_sym` file, and
`change_electrical_in_file` does so in a file with the care of KT-EDIT-4.

- **6.1** A change is for one property of one object: a pin of a library symbol, a placed symbol, one of its pins, or a label, directive or sheet pin by its `uuid`. Everything
  else keeps its bytes, also unknown properties and those of others.
- **6.2** A value that is none of its property, one for a net that belongs to a pin, evidence without a value and a library symbol itself (KT-EM-4.2) are `Refused`,
  with every such change, and nothing is written.
- **6.3** With another text than `was` the value stays and is the conflict `Changed`. An object that is not there is `NoOwner`. A name of several symbols is `SeveralOwners` with
  their ids. For a pin the unit that shows it counts. The other changes are made. `change_electrical_of` uses the design IDs of 5.2 to resolve
  designators of placed symbols and their pins, including in diagnostics and on readback. UUIDs and library names are independent of the design.
- **6.4** A reset removes every occurrence of the key and its `__meta`. A new value has only the evidence given with it.
  Resetting a placed pin restores the library value and its evidence, even if the override changed only the evidence.
- **6.5** A pin of a part gets its value as KiCad does it: in a copy of the library symbol for that part, with `lib_name`, and at the placed pin. `kicad.edit.own-symbol` says so. A part
  with such a copy for itself keeps it.
- **6.6** A new default in the library symbol of a schematic is also written with its evidence at the pins of the parts that use it, even when the property was absent. Parts with a copy for themselves keep their
  values, which `kicad.edit.own-values-stay` lists. A default in a library does not change any schematic.
- **6.7** A file before version 20260830, or before 20261106 for symbol and sheet pins, is `TooOld`. Save it in KiCad 11 first.
- **6.8** The parts of all places of a sheet share their values (`kicad.edit.shared-part`).
- **6.9** The result is read again before it is given, and `NotAsPlanned` when a change is not in it.
- **6.10** A library has the lock of its own name only. KiCad's symbol editor makes none, so the host has to know that it is closed.

## KT-EDIT-7 Texts of a sheet

`change_texts` adds, changes and removes texts and text boxes in the text of a `.kicad_sch` file, such as the directives of a circuit simulation, and
`change_texts_in_file` does so in a file with the care of KT-EDIT-4. `read_texts` lists them.

- **7.1** A text is named by its `uuid`. Only its string is written, with KiCad's escapes. Whether the simulation leaves it out stays as it is.
- **7.2** A removed text goes with its lines. A new one is written left-aligned after the other texts, with an id that nothing in the file has, and takes part in the simulation. Without a place
  it goes 12.7 mm above the topmost item, or below the lowest when those are near the top of the page.
- **7.3** With another text than `was` it stays and is the conflict `Changed`. One that is not there is `NoText`. The other changes are made.
  Changes to the same text are applied in order and written once. After removal, a later change to that id gives `NoText`.
- **7.4** An empty text, or a change without an id and a text, is `Refused`, with every such change, and nothing is written. The result is read again before it is given.
- **7.5** `exclude_from_simulation` takes parts out of the simulation or back in, by designator or `uuid` as in 5.2, with all their units. Only `exclude_from_sim` of the symbol is written. A file from before KiCad 8 is `TooOld`.
