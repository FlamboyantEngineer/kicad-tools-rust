# Footprints

## KT-FOOTPRINT-1 Files

- **1.1** `read_footprint` reads one `footprint` or KiCad 5 `module`, or a `kicad_footprint_lib` with exactly one
  entry. `read_footprints` reads every entry in file order. A library without footprints is an error.
  `pcb::footprint_nodes` visits the definitions of a parsed footprint file or board in file order, including legacy modules on a board.
- **1.2** Each footprint is a board of its own in `Design::footprints`, holding one component as placed in the file
  (at the origin when the file has no `at`).
- **1.3** A footprint file has no layer table. Its copper layers are two plus the highest inner layer, up to 30,
  named in a `layer`, `layers` or `zone_layer_connections` list.
- **1.4** KiCad 5 writes no version into a footprint file. A `module` or `footprint` file without one is read by the
  rules of version 20171130, a `kicad_footprint_lib` without one by the newest.

## KT-FOOTPRINT-2 Component

- **2.1** `Lib:Name` gives the name `Name` and the library `Lib`.
- **2.2** Position and rotation come from `at`, else from the KiCad 10.99 `transform` with its scale. A scale factor
  that is not positive counts as 1, and others are clamped to 0.001 to 1000. The side is the bottom only for
  the bottom copper layer.
- **2.3** `uid` is the last segment of `path` (the schematic symbol's UUID), else `uuid`, else `tstamp`. A sheet that is used twice gives two
  parts of one `uid`. `Component::id` and `Pad::id` are the item's own `uuid` or `tstamp`, also of a locked one.
- **2.4** `Reference` and `Value` set designator and value, from properties or from `fp_text`. Every property is kept
  under its own name.
- **2.5** `Description` and `Datasheet`, when filled in and not `~`, are also stored as `description` and `datasheet`.
  Without a filled `Description`, `descr` is the description. `tags` is stored under `tags`.
- **2.6** `board_only`, `exclude_from_bom`, `exclude_from_pos_files` (KiCad 5 `virtual` is both) and `dnp` are kept. `Pad::function` is the
  `pinfunction` of a pad.
- **2.7** The height is the KiCad 11 `height`, else the overall height of an extruded body.
- **2.8** Not kept, and not reported: clearances, and the other settings listed in
  `FOOTPRINT_SETTINGS` (`src/pcb.rs`). Any other unknown item gives `kicad.pcb.skipped`.
- **2.9** `net_tie_pad_groups` become `Component::net_ties`.

## KT-FOOTPRINT-3 Texts and drawings

- **3.1** A property becomes a text when it has a place and a layer. Hidden texts are kept as hidden.
- **3.2** A footprint text turns with its angle folded into (-90, 90] unless it is `unlocked`.
- **3.3** `${REFERENCE}`, `${VALUE}`, any property name, and `%R` and `%V` of KiCad 5 are replaced. The last two are
  replaced in `fp_text` only: a text of the board keeps them as written.
- **3.4** A scale stretches shapes and text sizes along the footprint's axes; pens take the mean of both factors.
  The text of a text box is not scaled.
- **3.5** Zones of a footprint are in board coordinates before version 20260616 and in the footprint's frame from
  then on. Their fills are always in board coordinates.

## KT-FOOTPRINT-4 Pads

- **4.1** Kinds: `thru_hole`, `np_thru_hole`, `connect`; anything else is surface mount.
- **4.2** Shapes: `circle`, `rect`, `oval`, `roundrect`, `trapezoid`, `custom`, and chamfered `rect` or `roundrect`. An
  unknown shape is drawn as a circle with `kicad.pcb.unknown-pad-shape`.
- **4.3** The radius ratio defaults to 0.25 for `roundrect`, the chamfer ratio to 0.2. Both are clamped to 0 to 0.5 of
  the smaller side.
- **4.4** A custom pad is its anchor (a circle unless `rect`) and one polygon per primitive and stroke. `gr_bbox` and
  `gr_vector` are ignored; an unknown primitive gives `kicad.pcb.skipped`.
- **4.5** The model's position is the copper centre. KiCad's `at` is the hole, and the drill `offset` moves the copper
  from it.
- **4.6** Drills are kept on `thru_hole` and `np_thru_hole` pads only. An oval drill becomes a slot.
  `pcb::pad_drill` gives the drill entry with positive dimensions before scaling. An offset alone makes no hole.
- **4.7** Copper, mask and paste come from the layer list. A pad without copper there is an aperture of its own size,
  with zero margins.
- **4.8** On a board, a plated through-hole pad has copper on every layer whatever it lists, unless its footprint has
  its own `stackup`. In a footprint file the list is kept: an unlisted layer keeps only the hole.
- **4.9** Mask margin, paste margin and paste ratio are inherited one by one: pad, footprint, board. Up to version
  20240201 a zero means inherit. The paste ratio is clamped to ±1. Paste shrunk to nothing is removed.
- **4.10** A `padstack` gives layers their own shape, size and offset.
- **4.11** `die_length` (mm) and `die_delay` (ps) become the pin length.

## KT-FOOTPRINT-5 3D models

- **5.1** A model keeps its path as written; the caller resolves variables such as `${KICAD9_3DMODEL_DIR}`. The format
  follows from the path's extension.
- **5.2** Offsets are mm, or inches in the KiCad 5 form `at`. Rotations change sign: KiCad turns clockwise. Scale,
  opacity (clamped to 0 to 1) and `hide` are kept.
- **5.3** An extruded body is not drawn: it sets the height with `kicad.pcb.unsupported`, or is skipped with
  `kicad.pcb.skipped` when it states none.
- **5.4** Models inside the file follow [EMBEDDED.md](EMBEDDED.md).
