# Errors, diagnostics and limits

## KT-LIMIT-1 Errors

- **1.1** Reading fails with `Error::Syntax` (not well-formed), `Error::NotKicad` (another document), `Error::Io` (a file could not be
  read) or `Error::NoDocuments` (a project without a schematic and a board). Writing fails with `WriteError`, changing a library with `LibraryError`, a board or sheet with `EditError`, and a running KiCad with `IpcError`.
- **1.2** Everything else is read as far as possible and reported in `Design::diagnostics`.
- **1.3** The crate forbids `unsafe` code. Input of any shape must give a result or an error, never a panic.
- **1.4** `Error` and `LibraryError` give the error behind them as `source()`, and can get new variants.

## KT-LIMIT-2 Diagnostics

- **2.1** A code has the form `kicad.<document>.<name>`. Skipped and unsupported items are counted: one diagnostic per kind, with the count
  in its message. Of more than 8 kinds of one code the rest share one diagnostic that counts them.
- **2.2** Each file of a hierarchy counts for itself.
- **2.3** A value that KiCad would not have written is replaced as before, and reported as a warning, once for each place in the file however
  often a symbol is placed: a number that is missing, malformed or past the coordinate limit in a place, size, width, length, angle or
  drill gives `invalid-number`, and an unknown kind of pad or type or shape of a pin `unknown-value`. What a file may leave out is no fault.
  A track or drawing without its points is skipped.
- **2.4** A diagnostic names its `file` by the path that the reader asked for, or by the name it was given. Items of one file also have the
  `line` of the first, the `count`, and in `items` up to 8 designators, pads (`U1.3`), symbols or rules. A program goes by these and the
  code, never by the message.

| Code | Severity | Meaning |
| --- | --- | --- |
| `kicad.file.merge-conflict` | error | The file has an unresolved Git conflict, so it can hold two versions of an item |
| `kicad.pcb.copper-layers-changed` | info | Copper layers were added or removed, so custom rules, plot settings and zones need a look |
| `kicad.edit.own-symbol` | info | A part got a copy of its library symbol for itself, for the values of its pins |
| `kicad.edit.own-values-stay` | info | Parts with such a copy keep their values when those of the library symbol change |
| `kicad.edit.shared-part` | info | Changed fields or properties belong to several parts: their sheet is used more than once |
| `kicad.edit.values-in-root-sheet` | warning | The root sheet of a KiCad 6 schematic has values that go before the changed ones |
| `kicad.edit.via-as-board-setup` | info | New vias without a finish have the mask or filling that the board setup gives them |
| `kicad.edit.via-finish-not-written` | warning | New vias have another mask, filling or size of lands than planned |
| `kicad.edit.zones-not-filled` | warning | A board changed and its zones have the fills from before |
| `kicad.pcb.embedded-model` | warning | A 3D model stored in the file is missing, damaged or over a limit |
| `kicad.pcb.invalid-number` | warning | A number that is missing, malformed or past the limit; 0, a default or the limit is used |
| `kicad.pcb.open-outline` | warning | `Edge.Cuts` does not close |
| `kicad.pcb.skipped` | info | Items the reader does not know or the model cannot hold |
| `kicad.pcb.stackup-changed` | info or warning | A stack-up is stored in another way than it was given, or has something to look at |
| `kicad.pcb.stackup-not-written` | warning | A figure of a stack-up that KiCad, or the version of the file, has no place for |
| `kicad.pcb.trailing-text` | error | Text after the end of the document was not read |
| `kicad.pcb.unreadable-board` | error | The board of a project could not be parsed |
| `kicad.pcb.unknown-layer` | info | Items dropped because of their layer |
| `kicad.pcb.unknown-pad-shape` | info | Pad drawn as a circle |
| `kicad.pcb.unknown-value` | warning | Unknown pad kind, read as surface mount, or conflicting net name and number, left unconnected |
| `kicad.pcb.unreadable` | warning | `design_rules` found no net classes in the project and cannot parse the board |
| `kicad.pcb.unsupported` | info | An item read without one of its details |
| `kicad.lib.copper-not-written` | warning | Copper, a hole, a net or the pads of a pin are not in the written item |
| `kicad.lib.dimension-changed` | info | A dimension of a footprint at a skew angle measures between two points now |
| `kicad.lib.embedded-file-missing` | warning | An item that was taken out names a file that the design does not hold |
| `kicad.lib.fields-not-extracted` | info | Fields of the placed part are not in the footprint that was taken out |
| `kicad.lib.height-not-written` | info | The component height is not in the written item |
| `kicad.lib.image-not-extracted` | warning | A reference image on the bottom was left out |
| `kicad.lib.look-not-written` | info | A color, a font, line endings or the like are not in the written item |
| `kicad.lib.model-not-written` | warning | A 3D model, or the place of one, is not in the written item |
| `kicad.lib.name-changed` | warning | A part of the name is not in the written item |
| `kicad.lib.not-written` | warning | Something else is not in the written item |
| `kicad.lib.pin-number-changed` | info | A pin has the number of its pad |
| `kicad.lib.placeholder-replaced` | info | A reference or value that stands for none was replaced |
| `kicad.lib.project-model` | info | A 3D model of a footprint that was taken out is a file of the project |
| `kicad.lib.unreadable-footprint` | error | A file of a footprint folder could not be read and is left out |
| `kicad.lib.zero-margin-not-written` | info | A margin of zero, which overrides that of the board, is not in the written item |
| `kicad.project.invalid-project-file` | warning | `.kicad_pro` cannot be read or is not valid JSON |
| `kicad.live.in-library-copy` | info or warning | The value of a pin is in the schematic's copy of its library symbol and reads as the library's, or cannot be taken off there |
| `kicad.project.invalid-rules-file` | warning | `.kicad_dru` cannot be read or is not well-formed |
| `kicad.project.invalid-text` | warning | A file read from bytes is not all UTF-8; what is not was replaced |
| `kicad.project.missing-sheet` | warning or info | A top-level sheet was not found. For information when the sheet with the name of the project took its place |
| `kicad.project.no-board` | info | The project has no board |
| `kicad.project.no-net-classes` | warning | `design_rules` found no net class with sizes and gives the usual ones |
| `kicad.project.no-schematic` | info | The project has no schematic |
| `kicad.project.unsupported` | warning | Net class patterns that look like regular expressions, limits of custom rules that cannot be read or kept, custom rules that `design_rules` does not use, or a setting out of range |
| `kicad.sch.duplicate-lib-symbol` | warning | Two library symbols of one name |
| `kicad.sch.inheritance-cycle` | warning | Symbols derived from each other |
| `kicad.sch.instance-limit` | error | The hierarchy is too large to read or expand |
| `kicad.sch.invalid-image` | warning | An image is not valid base64 |
| `kicad.sch.invalid-number` | warning | A number that is missing, malformed or past the limit; 0, a default or the limit is used |
| `kicad.sch.missing-lib-symbol` | warning | A placed symbol has no library symbol in the file |
| `kicad.sch.missing-parent` | warning | `extends` names a missing symbol |
| `kicad.sch.missing-sheet` | warning | A child sheet was not found |
| `kicad.sch.sheet-cycle` | warning | A sheet places a sheet that contains it; that placement is left out |
| `kicad.sch.pin-properties-dropped` | warning | Placed pins have custom properties that KiCad drops, since their library symbol in the file has others |
| `kicad.sch.skipped` | info | Items the reader does not know |
| `kicad.sch.trailing-text` | error | Text after the end of the document was not read |
| `kicad.sch.unknown-value` | warning | A pin of an unknown type, shape or direction, read as passive or a line |
| `kicad.sch.unreadable-sheet` | error | A child or further top-level sheet could not be read or parsed |
| `kicad.sch.unsupported` | info | An item read without one of its details, or left out by a limit |

- **2.5** The writers report with the same type. What changes how an item connects or is made is a warning, and what only changes its looks
  is an info. A diagnostic is a whole sentence. The same thing lost more than once is one diagnostic with a `count`; `items` names the pin, pad, text or field.

## KT-LIMIT-3 Limits

| Limit | Value | Beyond it |
| --- | --- | --- |
| List nesting | 1,000 (`sexpr::MAX_DEPTH`) | `Error::Syntax` |
| JSON nesting | 256 (`json::MAX_DEPTH`) | Project file ignored |
| Coordinates and lengths | ±2,147.483637 mm | Clamped |
| Footprint scale | 0.001 to 1000 (`common::SCALE_RANGE`) | Clamped |
| One expanded text | 1 MiB (`MAX_EXPANDED_TEXT`) | Text stays as written, `kicad.pcb.unsupported` or `kicad.sch.unsupported` |
| Expanded texts of one schematic | 16 MiB added (`MAX_EXPANDED_TEXTS`) | Further texts stay as written, `kicad.sch.unsupported` |
| Expanded texts of one board or footprint file | 64 MiB in all (`MAX_EXPANDED_TOTAL`) | Further texts stay as written, `kicad.pcb.unsupported` |
| Work of expanding the texts of one document | 512 MiB written, 64 bytes counted for a variable (`MAX_EXPANSION_WORK`) | Further texts stay as written, `kicad.pcb.unsupported` or `kicad.sch.unsupported` |
| One stacked pin number | 4,096 pins (`MAX_STACKED_PINS`) | Number stays as written |
| Pins, their custom properties and unit bodies of one file | 524,288 items (`MAX_EXPANDED_ITEMS`) | Stacks stay as written, unit bodies are left out. Further library symbols keep only their own fields and properties |
| Pins that are written for the pads of the pins of one symbol | 524,288 (`MAX_EXPANDED_ITEMS`) | Pins keep their own numbers, `kicad.lib.copper-not-written` |
| Fields of the derived symbols of a library, inherited ones included | 524,288 (`MAX_EXPANDED_ITEMS`) | Further derived symbols keep their own fields only, `kicad.sch.unsupported` |
| Bodies of placed symbols, all sheets of a schematic | 2,097,152 points, pins, pads, texts and custom properties (`MAX_PLACED_ITEMS`) | Further symbols keep only their own fields and properties, `kicad.sch.unsupported` |
| Embedded file | 32 MiB, 128 MiB in all | Model path stays, `kicad.pcb.embedded-model` |
| Sheet instances | 65,536, and 64 MiB of paths and names | Each sheet listed once |
| Sheet names in page paths | 16 MiB | Further display paths are empty |
| Shapes a board or footprint file gives beyond those it writes: hatch lines, strokes around arcs, custom pads copied to inner layers | 2,097,152 (`MAX_DERIVED_SHAPES`) | Hatch lines and strokes are left out, a copied pad is its anchor, `kicad.pcb.unsupported` |
| Points that arcs add to the outlines and fills of the zones of one board or footprint file, on every layer | 8,388,608 (`MAX_ZONE_ARC_POINTS`) | Further arcs become two straight lines, `kicad.pcb.unsupported` |
| Text offset ratio of a project | 0 to 10 (`MAX_TEXT_OFFSET_RATIO`) | Clamped, `kicad.project.unsupported` |
| Sheet files of one project or schematic | 64 nested folders, 65,536 files, 256 MiB of text (`MAX_SHEET_FOLDERS`, `MAX_SHEET_FILES`, `MAX_SHEET_BYTES`) | Sheet not read, `kicad.sch.instance-limit` |
| Answer of a running KiCad | 64 MiB; 5 s in `ipc`, 15 s or ten minutes in `live`, unless `Options` says otherwise (KT-LIVE-2.3) | `IpcError`, `ApiError::NoAnswer` |
| Connections given up that cannot be closed (Windows) | 8 (`ipc::MAX_ABANDONED`) | `IpcError::NoApi`, `AS_BUSY` |
| Messages inside packed messages | 64 levels as JSON (`proto::MAX_DEPTH`), 16 when moved (`geometry::MAX_NESTED`) | Stays packed; not moved, an error |
| Numbers in the arguments of a tool | ±1,000,000; whole numbers ±2^53 | Error that names the argument |
| Places and lengths in a tool's arguments | ±2,147.483637 mm | Error that names the argument |
| `unit`, `reference_offset` of a tool | 10,000 and 1,000,000,000 | Error that names the argument |
| Library tables that name each other, for `live::tools` | 8 deep | The table counts as unread, which the tools say |
| 3D models exported one by one for one footprint | 16 | Listed in `not_measured` |
| Region and margin of a picture | 2,147 mm | Error |
| Zoom of a 3D view | 100 | Error |

## KT-LIMIT-4 Not supported

- **4.1** Files before KiCad 5 in the S-expression format are read as far as they fit; legacy `.sch`, `.lib` and `.dcm` files are not read.
- **4.2** New boards, schematics and projects are not written. Files that exist are changed in place: tracks, arcs, vias and
  the places of footprints ([EDIT.md](EDIT.md)), the stack-up (KT-BOARD-10), fields of placed symbols and electrical properties (KT-EDIT-6). All else on a board or a sheet cannot be
  changed without KiCad.
- **4.3** Design rule and electrical rule checks, zone filling and netlists are not done here.
- **4.4** Worksheets (`.kicad_wks`) are not read.
