# Schematics

`read_schematic_sheet` reads one file. `read_schematic`, `read_schematic_with` and `read_project` follow child
sheets ([PROJECT.md](PROJECT.md)).

## KT-SCH-1 Sheet

- **1.1** Paper sizes: `A5` to `A0`, `A` to `E`, `USLetter`, `USLegal`, `USLedger`, and `User` with its size.
  `portrait` swaps width and height. An unknown size gives none, and so does a
  `User` size that is missing or not positive, with `kicad.sch.unsupported`.
- **1.2** The page's lower-left corner is `(0, -height)`: the file's origin is the upper-left corner.
- **1.3** The title block keeps `title`, `date`, `company`, `comment<n>`, and `rev` as `revision`. The reader adds
  `sheet_count`, and `sheet_number` on a sheet used once.

## KT-SCH-2 Connections

- **2.1** Wires, buses, bus entries, junctions, no-connects and bus aliases are read as drawn. Nets are not
  computed here.
- **2.2** Labels are local, global, hierarchical or directive (`directive_label`, older `netclass_flag`), with the
  shapes `input`, `output`, `bidirectional`, `tri_state` and `passive`. Local labels have no shape.
- **2.3** A label points by its angle folded to 0 or 90, turned half round when its text is justified right.
- **2.4** A directive label carries its stem and flag as graphics, and its fields as parameters. By its
  direction (2.3) it points up at 0, left at 90, down at 180 and right at 270, or as the nearest of these. The centre of the
  flag is `length` (default 2.54 mm) from the label's position. The stem is a line from the position to the near
  side of the flag. `shape` gives the flag, with its half sizes along and across the stem:

  | Shape | Flag | Along | Across |
  | --- | --- | --- | --- |
  | `round`, or no `shape` | Open circle | 0.508 mm | 0.508 mm |
  | `dot` | Filled circle | 0.3556 mm | 0.3556 mm |
  | `diamond` | Open, a corner at the end of each half size | 0.508 mm | 1.016 mm |
  | `rectangle` | Open | 0.4064 mm | 0.8128 mm |

  Any other shape draws nothing.
- **2.5** Visible fields of a label, except `Intersheetrefs` (`Intersheet References` in KiCad 6), become sheet texts. With
  `show_name` the text is `name: value`.
- **2.6** Every power-input pin of a power symbol makes a hidden label with the symbol's value: a power label, or a
  local label with a power bar for `(power local)`. Pins at one place make one label.
- **2.7** Before version 20230221, a power symbol whose first pin is a hidden power input takes that pin's name as
  its value; a pin without a name changes nothing. When the two differ, `kicad.sch.unsupported` says so.

## KT-SCH-3 Drawings and text

- **3.1** Polylines, rectangles, circles, arcs, curves, ellipses and elliptical arcs are read. Up to version 20211123
  sheet lines of the default style are dashed.
- **3.2** Texts and labels are always visible and never mirrored. Free text is kept upright (0 or 90 degrees). A text
  with `href` is a hyperlink.
- **3.3** Text boxes place their text by justification and margins. Without margins they are half the border width plus
  0.75 of the text height on a sheet, and 0.8 of the text height in a symbol.
- **3.4** Tables become text boxes, separators and borders. A border or separator is off with `no` or `false`.
- **3.5** Images are base64 PNG, JPEG, BMP or GIF, sized by their pixels. The density is 300 ppi up to version 20230121,
  later the image's own, else 300. PNG density requires a complete nine-byte `pHYs` payload with metres as the unit.
  A scale of zero counts as 1, and so does a negative one, with
  `kicad.sch.unsupported`. An image of unknown size is drawn 10 mm square with
  `kicad.sch.unsupported`; invalid base64 gives `kicad.sch.invalid-image`.
- **3.6** A rule area is kept as an area. Its `dnp`, `in_bom no`, `on_board no` and `exclude_from_sim` apply to every symbol and sheet symbol
  whose bounding box meets it.

## KT-SCH-4 Placed symbols

- **4.1** The body comes from the file's `lib_symbols`, by `lib_name`, else `lib_id`. In embedded
  symbol names, `extends`, `lib_name` and `lib_id`, the legacy spelling `{slash}` means `/`.
  A missing definition gives `kicad.sch.missing-lib-symbol` and a symbol without a body.
- **4.2** The symbol is rotated, then mirrored (`x` flips Y, `y` flips X), then moved. Bodies, pins and fields are in
  sheet coordinates.
- **4.3** Unit and body style (`body_style`, older `convert`) default to 1. The bodies of other units that instances
  show are kept in `other_units`.
- **4.4** Fields are turned and justified with the symbol and read horizontally or upwards. Hidden and private fields are
  kept as hidden. `show_name` is kept.
- **4.5** `dnp`, `in_bom no`, `on_board no` and `exclude_from_sim` of the placed symbol are kept. A sheet passes them to the symbols below it; the simulation
  leaves a symbol out only when all its places are left out. Those of its library symbol are not used.
- **4.6** A chosen alternate pin function replaces the pin's name, type and shape.
- **4.7** Before version 20250318 a `~` as name or value is empty.
- **4.8** Each `custom_property` of a symbol, a pin, a label, a directive or a sheet pin is kept by its key, unchanged; of two with one key the last counts. For a pin,
  `library` has those of the library symbol. A part with a copy of the symbol for itself (`lib_name` other than `lib_id`) has in `library` those of the
  symbol that `lib_id` names, and in `own` what its copy has instead. When the schematic no longer has that symbol, all are its own. An `__meta` goes with its value.
  A pin can override a library value without its evidence. The library's evidence stays in `library` even when the values themselves agree.
  Placed pins with other properties than the library symbol that the part uses give `kicad.sch.pin-properties-dropped`, since KiCad drops them.
- **4.9** `NetLabel::uid` is the `uuid` of a label, directive or sheet pin.

## KT-SCH-5 Sheet symbols

- **5.1** Position, size, name, file, pins, stroke, fill color and the texts of name and file are kept. Other visible
  fields become sheet texts, with `show_name` as `name: value`.
- **5.2** Sheet pins point into the sheet: the file's angle turned by 180 degrees.

## KT-SCH-6 Not read

- **6.1** An unknown item is skipped with `kicad.sch.skipped`. Groups, embedded files and `exclude_from_sim` of texts are ignored
  without a diagnostic.
