# Operations on the open board and schematic

`live::ops` has what needs more than one command of KiCad's API, for a program of any kind. Each function takes a `Board` or
`Schematic` with an option struct and returns a report struct. The agent tools of [TOOLS.md](TOOLS.md) parse their JSON into these options
and give the reports as JSON; what an operation does with a design is a requirement there.

## KT-OPS-1 All operations

- **1.1** Places and lengths are nanometres with Y down, angles degrees. Items are KiCad's messages.
- **1.2** Nets, references and sheets are named as in KT-TOOLS-1.7, 3.1 and 4.13. A list of nets that is empty means all; so do the empty `ids` of
  `fillet` and `targets` of `repeat_layout`.
- **1.3** `Step` gives the undo step a name and asks for a dry run. `applied` in a report is only true when the document was changed. The rules
  for an undo step and a dry run are those of KT-TOOLS-2.1, 2.2 and 2.5.
- **1.4** A reason that a program may have to act on is an enum with a `code` that stays the same between versions; its text is for people.

## KT-OPS-2 Board

- **2.1** `connectivity` gives each net that copper does not join whole, with the pads of its parts (KT-TOOLS-3.4). An answer in which KiCad does
  not say which net an item is of is asked for again in smaller parts.
- **2.2** `fillet` gives the new arcs and each corner that stays with a `NotRounded`: `widths-differ`, `locked`, `too-short` or `joined`
  (KT-TOOLS-3.5). `sharp_corners` gives the corners of a right angle or sharper.
- **2.3** `repeat_layout` gives for each channel its anchor, how much was copied, the parts without a counterpart and the nets left out
  (KT-TOOLS-3.3).

## KT-OPS-3 Schematic

- **3.1** `place_symbols` gives the reference and the pins of each new symbol (KT-TOOLS-4.2, 4.3).
- **3.2** `connect_pins` gives what it made, the pins that were connected already and those that a wire runs over (KT-TOOLS-4.4).
- **3.3** `move_to_sheet` gives the nets that go on through a sheet pin and every connection that is not as before (KT-TOOLS-4.8). When the
  connections could not be read afterwards, `not_compared` says why.
- **3.4** `copy_sheet` gives the new references by the old ones (KT-TOOLS-4.7).
- **3.5** `reuse_sheet` gives the files it changes and the name of their backup (KT-TOOLS-4.9).
- **3.6** `layout_problems` gives each problem with its place, its items and a `LayoutProblemKind`: `off-grid`, `wire-through-symbol`,
  `label-on-label`, `symbol-on-symbol` or `label-on-symbol` (KT-TOOLS-4.8).
- **3.7** `change_electrical` makes the changes of KT-EDIT-6 in the open schematic, with the same refusals and conflicts, in one undo step. A requested pin missing from the live definition
  stops the change before anything is sent, including in a dry run. KiCad must acknowledge each changed item exactly once with every property, or the step is dropped.
  Library symbols and the pins of sheets are refused because the API has no place for them (KT-EM-4.7). A pin whose value went into the copy that
  the schematic has of the library symbol is in `kicad.live.in-library-copy`. Taking such a value off gives it what the library has; when KiCad does not have the library, the value
  stays, with the same code.
- **3.8** `sheet_texts` gives the texts and text boxes of each sheet, and `change_texts` makes the changes of KT-EDIT-7 in the open schematic in one undo step, each
  text on the sheet that has it. New texts go on the named sheet, else on the first. A text that KiCad does not keep drops the step.
