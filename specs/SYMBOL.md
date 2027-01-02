# Symbol libraries

`read_symbol_library` reads a `.kicad_sym` into `Design::symbols`, in file order. The rules for bodies and pins also
hold for the symbols embedded in a schematic.

## KT-SYMBOL-1 Symbols

- **1.1** Each symbol is at the origin, unrotated, with unit 1, its name in `lib_id`, further units in `other_units`, and
  its fields at their library places.
- **1.2** Units and body styles come from the names `<symbol>_<unit>_<style>`. Zero means all of them. Only body style 1 is
  read from a library.
- **1.3** Two symbols of one name: the last definition counts, with `kicad.sch.duplicate-lib-symbol`.
- **1.4** `Description`, and `ki_description` of older files, is also stored as `description`, `Datasheet` as `datasheet`.
- **1.5** Private drawings and texts are skipped. Texts of the body become fields without a name; hidden ones are
  dropped. Texts and text boxes of units after the first are not kept.
- **1.6** Up to version 20230121, an arc of more than 181 degrees is drawn the short way round. Half a turn follows its middle point,
  which rounding can put a little beyond.
- **1.7** In names and `extends`, the legacy spelling `{slash}` means `/`, as in the symbols of a sheet (KT-SCH-4.1). A symbol is found, changed,
  renamed and removed by either spelling, and the file keeps its own.

## KT-SYMBOL-2 Derived symbols

- **2.1** `extends` takes body, power kind, exclusion flags and pin text settings from the root of the chain. The parent may
  come later in the file.
- **2.2** The nearest field of each name counts. An empty `Reference`, `Value`, `Footprint`, `Datasheet` or `Description` lets
  the inherited value show.
- **2.3** A missing parent gives `kicad.sch.missing-parent`; a cycle gives `kicad.sch.inheritance-cycle`, and each member
  then has its own content only.

## KT-SYMBOL-3 Pins

- **3.1** A pin keeps number, name, place, direction (from the connection point to the body), length, electrical type,
  decoration, text sizes, and whether it, its name and its number are hidden. An unknown type is passive, an
  unknown shape a line. The length defaults to 2.54 mm, the name offset to 0.508 mm.
- **3.2** A stacked number such as `[1,2,5-6]` becomes one pin per number at the same place; only the first shows its
  texts. A malformed list, or one of more than 4,096 numbers, stays as written with `kicad.sch.unsupported`.
- **3.3** `Pin::stack` of that first pin has the list as written, without escapes, and how the sheet shows it:
  `number_display` and `stack_icon_on_name` (format 20261123), and whether the placed symbol is turned so that KiCad puts
  a column of numbers on the other side of the pin. An unknown display shows all numbers. A map leaves the list as it is.
- **3.4** The `custom_property` entries of a pin are in `Pin::custom` as those of the library, on each pin of a stack. Those of the symbol are in
  `SchSymbol::custom`; a derived symbol with some has them in place of its parent's.

## KT-SYMBOL-4 Pin maps

- **4.1** `Pin::number` is the logical number. `Pin::pad_numbers()` gives the physical pads, which differ when a pin map
  applies.
- **4.2** On a placed symbol `pin_map_override` chooses: `identity` ignores maps, `named_map` takes the named one, and
  `delegate` follows unit 1 of the same reference on the sheet. Otherwise the map associated with exactly the
  symbol's footprint applies.
- **4.3** A named map that is missing falls back to the associated one, and an unknown mode to pin numbers, both with
  `kicad.sch.unsupported`. Edits of the override replace single entries; the first edit of a pin counts.
- **4.4** Symbols read from a library have no map applied.

## KT-SYMBOL-5 Models for simulation

- **5.1** `library::simulation` gives the SPICE model that the `Sim.*` fields of a symbol describe, the inverse of what the writer makes of
  `SchSymbol::simulation`: name, kind, file, parameters, and the nodes that go to a pin. The text of the file is left to the caller. The
  readers leave `SchSymbol::simulation` empty. The pin and parameter fields accept quoted keys and values and whitespace around `=`.
- **5.2** Body styles after the first, alternate pin functions and pin maps of a library are not kept, with `kicad.sch.unsupported`.
