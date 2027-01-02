# Writing symbols

`write::symbol` writes one `(symbol …)` entry. `library::put_symbol` adds it to a library or replaces one there. Both tell in
`diagnostics` what the text does not hold. *Reported* below means there; [LIMITS.md](LIMITS.md) has the codes.

## KT-WSYM-1 Library

- **1.1** Without a text, `put_symbol` makes a new library of version 20241209 (`SYMBOL_VERSION`, KiCad 9). An empty
  library as the text gives another version and author.
- **1.2** With a text, the symbol is written in the version of that library, and every other byte of the file stays, apart from blanks
  before the closing parenthesis. A library without a version, or with one that is no number, has the
  newest rules, as for the reader (KT-SEXPR-4.3). New lines end like the first line of the file.
- **1.3** The name is what follows the first colon of `lib_id`. What is before it is the name of a library, dropped and reported. A colon
  that belongs to the name is `{colon}`, as in KiCad. An empty name gives `LibraryError::NoName`.
- **1.4** A name that is taken gives `LibraryError::Exists` unless `replace` is set. Of several entries of one name the last is replaced.
- **1.5** Text that is not a symbol library gives `WrongFile`, broken text `Syntax`, and an angle that is not finite `Unsupported`.
- **1.6** `put_symbols` adds many symbols and reads and writes the library once. The result is that of `put_symbol` for each in turn. Two of one
  name give `Exists`, and an error adds none.

## KT-WSYM-2 Spelling by version

KiCad refuses a library with a token it does not know, so each form is written from its version on.

| Version | From then on | Before |
| --- | --- | --- |
| 20220914 (KiCad 7) | Colors, fonts and line spacing of texts, text boxes, `show_name` | Left out and reported; fields carry `(id n)` |
| 20230620 | Field `Description` | Property `ki_description` |
| 20231120 (KiCad 8) | `(hide yes)`, `(bold yes)`, `(italic yes)` in `effects`, `exclude_from_sim` | Bare words; no `exclude_from_sim` |
| 20241004 | `(hide yes)` for pins, pin names and numbers | Bare `hide` |
| 20241209 (KiCad 9) | Margins of text boxes | Reported when they differ from the fixed margin |
| 20250318 | An empty pin name is `""` | `~` |
| 20250829 | Rounded rectangles | Closed polylines |
| 20251024 (KiCad 10) | `(hide yes)` and `(show_name yes)` beside `effects` | Inside `effects`; `(show_name)` |
| 20260508 | Ellipses | Closed polylines |
| 20260710 | Line endings | Left out and reported |
| 20260826 | The thickness of bold stroke text is its base width | The drawn width |

- **2.1** An arc over 180 degrees (up to version 20230121) or over 359 degrees (later) is written as two, and one of 360 degrees or more as
  a circle.
- **2.2** Before version 20210606 the overbars of pin names, body texts and the value are written as `~CS~`, later as `~{CS}`. A text with a bar that
  has no such form stays as it is and is reported.
- **2.3** In field values, body texts and text boxes, literal escape spellings follow KT-WFOOT-2.6.
  Pin names and numbers keep their spelling. Before version 20250318 a lone literal `~` in a field
  value, pin name or pin number reads back empty and is reported.

## KT-WSYM-3 Content

- **3.1** Reference, Value, Footprint, Datasheet and Description come first, then the symbol's other fields, then properties without
  a field, hidden. Reference and Value are shown when the symbol has no such field.
- **3.2** Pins are written one by one, also those that were stacked: `Pin::stack` is not written. Their direction is rounded to a quarter turn. A
  name or number of text size 0 has no size of its own and gets 1.27 mm, unless the pin that is replaced or changed has 0 in the file or the pin
  shows neither text.
- **3.3** A simulation model becomes `Sim.Device`, `Sim.Library`, `Sim.Name`, `Sim.Pins` and `Sim.Params`, replacing older `Sim.*` fields.
  Both sides of a pin or parameter assignment are quoted when empty or containing whitespace, a quote or an equals sign.
  The caller saves the model's text as the file that `Sim.Library` names.
- **3.4** Left out and reported: images, hidden body texts, holes of polygons, the slant of a pin, the net a hidden pin joins, and a field
  whose name KiCad takes for a standard one, also `description` and `datasheet` when they differ from the field written. Further the
  descriptions and colors of pins and the line width of their marks.
- **3.5** An angle that is not finite is written as 0 and reported.
- **3.6** A pin with `Pin::pad_numbers` other than its own number is written as one pin for each pad, at the same place, since KiCad
  connects a pin to the pad of its number. The first keeps the look, and the number of the pin when a pad has it. The others show no texts, and are
  passive where the pin is an output or a power output, so that KiCad's check does not find outputs connected. A number that is none of the
  pads goes into the hidden field `Pin numbers` (`G=3 D=5,6`) and is reported; the pins of a simulation model follow. Pin maps of a replaced
  symbol go then, reported. Beyond `MAX_EXPANDED_ITEMS` the pins stay as they are, and the pads are reported.
- **3.7** Question marks at the end of a reference are left out. `*` as a reference or value stands for none: `U` or the name of the symbol is
  written, and it is reported.
- **3.8** The custom properties of library pins are written from version 20261106 on, in the order of their keys. A symbol taken from a sheet has those of its library. Reported
  as left out: those of pins in an older version, the values that a placed pin has for itself, and those of the symbol itself, for which KiCad has no place (KT-EM-4.2).
- **3.9** A pin with no library properties keeps those of the matching old pin, both when replacing a symbol and when updating it in place.

## KT-WSYM-4 Replacing

- **4.1** The replaced symbol passes on what the model has no place for: alternate functions and settings of its pins (matched as in 5.2),
  body styles after the first, texts of units after the first, private items, pin maps, embedded files, and settings this
  library does not know.
- **4.2** Further body styles stay only when the new symbol has the same pin numbers.
- **4.3** What a derived symbol had from its parents is kept too. The symbol written is no longer derived.
- **4.4** The diagnostics tell what is lost: fields only the old symbol had, functions of pins that are gone, and the parts above
  that no longer fit.

## KT-WSYM-5 Changing in place

`library::update_symbol` takes the symbol as the reader gave it, with changes, and applies the difference to the file.

- **5.1** Only what differs between the symbol that was read and the given one is written, in the version of the library. Everything else
  keeps its bytes: other symbols, comments, and inside the changed symbol the UUIDs, alternate functions, settings this library does not
  know, and the spelling of numbers. A symbol given back unchanged gives the same text.
- **5.2** Pins are matched by number and name, then by place and name, then by number, and in place also by place alone. So a pin whose number
  changes at the same place keeps its other settings, also when two pins exchange their numbers. New pins go after the last pin of their
  unit; all new pins of a unit without a body share one.
- **5.3** Fields are matched by name. A new one goes after the last; in a library before version 20220914 it gets a free `id` of its own, and the
  others keep theirs. A fact held in several places is changed in all of them, by the first that changed: `value`, `designator` or
  `footprint`, then the property, then `description` or `datasheet`, then the text of the field. A removed property takes its field along; a
  field every symbol has becomes empty.
- **5.4** Drawings of every shape and fill can be added, changed and removed. A changed one stays at its place in the drawing order; a
  rectangle that keeps its corner radius also keeps its UUID and the order of its corners. New ones go after the last drawing of their
  unit, or before its pins. Drawings that only the symbol editor shows (`private`) stay. Adding or removing units, changes of pins or
  drawings of a derived symbol, of a symbol with a second body style, and of stacked pins (`[1,2]`) give `LibraryError::Unsupported`.
- **5.5** An item belongs to its unit: the same pin or drawing in another unit is left alone. An item of all units (unit 0) has to
  change in each of them, else the result is `Unsupported`.
- **5.6** The new text is read again before it is returned. If the symbol is not the one that was asked for, the result is `Unsupported`
  instead of a text. Values are compared to within 0.00001 mm.
- **5.7** A change that `write::symbol` would leave out gives `Unsupported`, and so do a place on a sheet, `do_not_populate` and an
  angle that is not finite. What it leaves out of the unchanged symbol is no error. Not reported: changed ids and instances.
- **5.8** In a library without a version the newest rules hold (KT-SEXPR-4.3). New lines end like the first line of the file. Renaming a symbol
  that is defined more than once removes the earlier definitions, which the reader hides.
- **5.9** Removing or renumbering pins requires replacing or clearing a nonempty `Sim.Pins` mapping on the symbol. A new simulation
  model replaces the mapping. If any symbol derived from it, directly or through other symbols, has its own nonempty `Sim.Pins`,
  the change gives `Unsupported`. Renaming a pin or adding a pin preserves the mapping.
- **5.10** Pads given to a pin are written as in 3.6.
- **5.11** `library::changed_descendants` names the symbols derived from a changed one, directly or through others, that read differently after
  the change.
