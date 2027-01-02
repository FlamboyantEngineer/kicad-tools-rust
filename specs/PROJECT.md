# Projects and hierarchy

## KT-PROJECT-1 Files

- **1.1** `read_project` takes the path of the `.kicad_pro`, the root `.kicad_sch` or the `.kicad_pcb`, and looks for the
  other files under the same name in the same folder. `read_project_with` asks a function for each file by its path
  relative to that folder, so the files can be in memory.
- **1.2** A missing schematic gives `kicad.project.no-schematic`, a missing board `kicad.project.no-board`, both as
  information. When both are missing the result is an error.
- **1.3** A root schematic or board that exists but cannot be loaded fails the whole project. For one that cannot be parsed see 1.12. Bytes that are no UTF-8 do not
  (1.6).
- **1.4** A `.kicad_pro` that cannot be read, is not valid JSON, or is nested deeper than 256 levels, is ignored with
  `kicad.project.invalid-project-file`. Of a repeated key the last value counts. A missing one is not reported.
- **1.5** `Design::source` names the schematic's version and generator, or the board's when there is none.
- **1.6** `read_project_from` reads the same from an `ecad_model::files::SourceFiles`, files held as bytes, and does not copy the board. A
  file that cannot be loaded is told apart from one that is missing. Bytes that are no UTF-8 are replaced, with the warning
  `kicad.project.invalid-text`; `read_project`, `read_schematic` and `read_footprint_folder` do the same. It also lists the files that were read, and those that were asked for and are not there.
- **1.7** `project_files` finds the board, the sheets of the whole hierarchy with their folders, each once, and the sheets that are named but
  missing. The caller gives the project file and, for each sheet, the names that `sch::sheet_files` finds in it, which it can keep; the
  board is only looked for. Names that differ only in case are one sheet when both have the same sheets below them. They are the files that
  reading the project uses. The board is only ever `<project>.kicad_pcb`. `SourceInfo::board_file` names it and `board_version` has its file version.
- **1.8** `read_project_sheets_from` reads the schematic alone and does not ask for the board or its rules.
- **1.9** `read_any_bytes` reads a single file from bytes, by the rules of 1.6.
- **1.10** The routed lengths (`Board::lengths`) are not measured. A program that needs them calls `Board::update_lengths`.
- **1.11** With `ReadOptions::without_embedded_models` the models stored in the files stay packed (KT-EMBED-1.8).
- **1.12** A board or a top-level sheet that is there but is no well-formed KiCad document does not fail the project when
  another document of it can be read. It gives the error `kicad.pcb.unreadable-board` or `kicad.sch.unreadable-sheet`.
  Without any other document the project fails with the error of the first. A project that has no document at all fails
  with `Error::NoDocuments`.

## KT-PROJECT-2 Settings read from `.kicad_pro`

- **2.1** `schematic.top_level_sheets` (KiCad 10) lists the roots with file, UUID and name. Without it the root is
  `<project>.kicad_sch`. A listed file that is missing gives `kicad.project.missing-sheet`. When none of
  them exists (a renamed project), the root is `<project>.kicad_sch` as well, and the notes are for information only.
- **2.2** `text_variables`, `schematic.variants`, `schematic.bus_aliases` (which replace the aliases of every sheet) and
  `schematic.drawing.text_offset_ratio` are used. Names and members of aliases lose their escapes, as labels do. A ratio
  outside 0 to 10 is clamped with `kicad.project.unsupported`. Other settings are ignored.
- **2.3** `net_settings` gives a net its class: the board's own class, then `netclass_assignments`, then the first matching
  pattern, then the member list of a KiCad 6 class. `Default` counts only when nothing else matches. When a net has several,
  `Net::classes` holds them all in this order.
- **2.4** Names and patterns of nets in the settings lose their escapes, as the nets of the board do. Patterns match whole names, with `*` and `?`. Unmatched patterns that look like regular expressions give
  `kicad.project.unsupported`.

- **2.5** `net_settings.net_colors` gives nets the colour of their ratsnest lines, and `pcb_color` of its class gives it to any other
  net: `Board::net_display`. A colour that is fully transparent stands for none.

## KT-PROJECT-3 Hierarchy and instances

- **3.1** A child sheet's file is resolved against the folder of the sheet that names it, or against the project's
  folder when it starts with `${KIPRJMOD}/`. Each file is read once, whatever the case of its name; names that differ only in case
  are two sheets when both files exist and their text differs. A missing file is never replaced by one of the same name elsewhere.
- **3.2** A missing child gives the warning `kicad.sch.missing-sheet`, an unreadable one the error
  `kicad.sch.unreadable-sheet`. A sheet placed inside itself is left out there, with one warning `kicad.sch.sheet-cycle` per sheet
  symbol. Reading goes on.
- **3.3** `Schematic::instances` lists every placement of every sheet. The first root has the path `/`, further roots
  `/<name>`, and children add the UUIDs of their sheet symbols. A path that is taken gets the suffix ` #2`, ` #3` and so on.
- **3.4** Designators and units are kept per instance path. Paths of other projects, and of placements that no longer
  exist, are ignored. The first instance also sets the symbol's own designator.
- **3.5** KiCad 6 lists in the root sheet (`symbol_instances`, `sheet_instances`) are read too, with their values and
  footprints.
- **3.6** Page numbers come from the instance data.
- **3.7** `dnp`, `in_bom no` and `on_board no` of a sheet symbol apply to every part below it, per instance where they
  differ.
- **3.8** More than 65,536 sheet instances, or 64 MiB of paths and names, give the error `kicad.sch.instance-limit`: each
  sheet is then listed once. A sheet file nested in more than 64 folders, or past 65,536 files or 256 MiB of text,
  is not read, with the same error once.

## KT-PROJECT-4 Length rules from `.kicad_dru`

- **4.1** Constraints `length` and `skew` become length rules. Lengths are mm unless they carry `mm`, `um`, `mil` or `in`;
  `ps`, `fs` and `ns` make a delay rule. The unit may stand apart (`2000 mil`). A limit that cannot be read is left out
  with `kicad.project.unsupported`. `severity ignore` disables a rule. A `skew` with
  `within_diff_pairs` compares only the two nets of each pair (`within_pairs`).
- **4.2** The nets are found for a condition that is a single `A.NetClass == '…'`, `A.hasNetclass('…')`,
  `A.NetName == '…'` or `A.inDiffPair('…')`. A rule without a condition, or with a blank one, has every net. Any other
  condition gives a rule without nets; its text stays in `scope`.
- **4.3** A file that cannot be read or is not well-formed gives no rules and the warning `kicad.project.invalid-rules-file`. After a `)` too many the rules
  before it count, with the same warning. Other constraints are ignored here; see KT-PROJECT-8.3.
- **4.4** A later rule overrides an earlier one. `priority` counts the rules from the end of the file, the last is 1: of the
  rules of one kind that have a net, the one with the lowest number applies. The nets stay in every rule.
- **4.5** `skew` with `within_diff_pairs` compares the two nets of each pair: it gives one rule for each pair among the nets of the
  condition. Without such a pair the rule has no nets, with `kicad.project.unsupported`.
- **4.6** The preferred value (`opt`) of a delay is not kept, with `kicad.project.unsupported`.

## KT-PROJECT-5 Text variables

- **5.1** `${NAME}` is replaced, inner ones first, in at most eight rounds. Unknown names and `\${` stay as written.
- **5.2** Boards know `TITLE`, `REVISION`, `ISSUE_DATE`, `COMPANY`, `COMMENT<n>`, `FILENAME`, `PROJECTNAME`, `LAYER`, the project's
  variables, then the copies of them that the board stores as top-level `property` items, and in a footprint its own
  fields first. A title block field that neither the file nor the project sets is blank; in a footprint file it stays as written.
- **5.3** Sheets know the same except `LAYER`, and `##` (sheet count) and `#` (sheet number, on a sheet used once). Symbol
  texts look in the symbol's own fields first, whatever their case. The fields of a title block see each other. On a sheet, a title
  block field that neither the file nor the project sets is blank. `REFERENCE` stays as written when the instances of the symbol
  have different designators; the drawing of an instance fills it in.
- **5.4** Labels are not expanded: their text is the net name.
- **5.5** Past a limit of KT-LIMIT-3 (one text, the texts of a document together, or the work of expanding them) a text stays as written
  and is counted in `kicad.pcb.unsupported` or `kicad.sch.unsupported`.

## KT-PROJECT-6 Variants

- **6.1** `Design::variants` holds the project's variants in order, then others that instance data names.
- **6.2** A part has an entry when its instance, or a sheet above it, has data for the variant: the resulting states, the
  replaced fields, and `symbol_override` as the alternate part. Power symbols and designators starting with `#`
  have none.
- **6.3** Before version 20260306 a variant's `in_bom` holds the exclusion; from then on it means in the BOM.

## KT-PROJECT-7 Local settings

- **7.1** `pcb::hidden_layers` gives the layers of a board that the text of a `.kicad_prl` hides. It reads only the 128-bit
  `board.visible_layers`; anything else gives `None`, which is not the same as nothing hidden. `read_project` does not read that file.
- **7.2** `pcb::apply_ratsnest_settings` takes the choices about the ratsnest from the text of a `.kicad_prl` over into
  `Board::net_display`: `hidden_nets`, `hidden_netclasses`, a list `visible_items` without `ratsnest`, and `net_color_mode` 0, which switches
  the colours off. Up to KiCad 8 `visible_items` holds numbers, which are ignored. `read_project` does not read that file.
- **7.3** `pcb::curved_ratsnest` says whether the text of a `pcbnew.json` asks for curved lines, and
  `install::Environment::curved_ratsnest` whether that of the newest KiCad version with such a choice does.

## KT-PROJECT-8 Clearances and sizes

`design_rules` gives `ecad_model::rules::Rules` from the texts of the `.kicad_pro`, the `.kicad_pcb` and the `.kicad_dru`, each of which may be
missing.

- **8.1** Net classes come from `net_settings.classes` with `clearance`, `track_width`, `via_diameter` and `via_drill`,
  and `diff_pair_width` and `diff_pair_gap` for the pairs, and what a class
  leaves out is as in `Default`. When the project has no classes, those of a KiCad 5 board count (`net_class`, with the minimums of its `setup`).
- **8.2** No size is below the minimums of `board.design_settings.rules`: `min_clearance`, `min_track_width`, `min_via_diameter`,
  `min_through_hole_diameter`. `min_copper_edge_clearance` and `min_hole_to_hole` give the two distances of the board.
- **8.3** Of the custom rules, `clearance`, `track_width`, `via_diameter` and `hole_size` apply when they are for all nets, for one class
  (`A.NetClass == '…'`, `A.hasNetclass('…')`) or for all tracks or vias (`A.Type == '…'`); `edge_clearance` and `hole_to_hole` when they have no condition.
  They go before the class, a later rule before an earlier one, and `opt` before `min` and `max`. Rules with `severity ignore` are left out. All other
  constraints, those of a rule with a `layer` among them, are counted in one `kicad.project.unsupported` with their kinds; `length` and `skew` are read as in KT-PROJECT-4.
- **8.4** Without a class that has sizes the result has the values of `Rules::default()` and `kicad.project.no-net-classes`. A
  project or rules file that cannot be read gives the same warning as when a project is read.
