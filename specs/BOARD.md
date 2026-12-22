# Boards

`read_board` reads one `.kicad_pcb`. Footprints on it follow [FOOTPRINT.md](FOOTPRINT.md).

## KT-BOARD-1 Layers and stack-up

- **1.1** Copper layers are the table entries of type `signal`, `power`, `mixed` or `jumper`, in table order:
  the first is the top, the last the bottom. There are at least two. A renamed copper layer (KiCad 5)
  resolves by its new name everywhere.
- **1.2** The board lists every known table entry, with its user name when one is quoted and the version is
  20200922 or later.
- **1.3** Thickness is `general/thickness`, else 1.6 mm.
- **1.4** Stack-up entries keep name, layer, material, thickness, color, permittivity and loss tangent. Paste
  layers are left out. Sublayer thicknesses are added; permittivity and loss tangent are their
  thickness-weighted mean, or the plain mean when a thickness is missing.
- **1.5** Mask and silkscreen colors come from the stack-up, the top one first. Colors are KiCad's names,
  `#RRGGBB` or `#RRGGBBAA`; other names give no color. `copper_finish` becomes the finish.

## KT-BOARD-2 Nets

- **2.1** Items refer to nets by number, number and name, or (KiCad 10) name. Net 0 and an empty name are no
  net.
- **2.2** KiCad 5 `net_class` members set the class of their nets. Other classes come from the project
  ([PROJECT.md](PROJECT.md)).
- **2.3** Differential pairs are inferred from net names, and routed lengths are computed, for every board.

## KT-BOARD-3 Tracks and vias

- **3.1** `segment` and `arc` become tracks. One that also lists the solder mask of its side adds a mask
  opening, grown by its own `solder_mask_margin` or the board's.
- **3.2** A via spans its two layers only when it is `blind`, `buried` or `micro`; every other via is through. A
  via whose layers are not known copper, or a typed via with twice the same layer, is skipped with
  `kicad.pcb.unknown-layer`.
- **3.3** A via without a drill gets 0 and `kicad.pcb.unsupported`. A padstack gives layers their own land.
- **3.4** A via opens the mask on an outer side it reaches unless it is tented there: by its own `tenting`, else
  the board's, else (older files) `viasonmask` in the plot settings, else tented. The opening is the
  land grown by `pad_to_mask_clearance`.
- **3.5** With `remove_unused_layers`, a via or plated pad loses its land on copper layers where nothing of its
  net reaches its hole: a track, a via, or a pad of another footprint. A zone keeps the land when the file
  names that layer in `zone_layer_connections`; if the file has no such list, when a zone of the net surrounds
  the hole. `keep_end_layers` keeps both end layers, `start_end_only` only those. A lost land has the size of
  the hole.

## KT-BOARD-4 Zones

- **4.1** A zone becomes one model zone per layer. Its first `polygon` is the outline and further ones are
  holes. Priority and name are kept.
- **4.2** Fills are read as stored; nothing is poured. Before version 20250210 a fill without
  `(filled_areas_thickness no)` is grown by half of `min_thickness`. KiCad 4 `fill_segments` become strokes.
- **4.3** A fill outside the zone's layers is skipped with `kicad.pcb.unknown-layer`.
- **4.4** `keepout` gives the restrictions: `not_allowed` restricts. A kind it leaves out is restricted for
  tracks and vias, allowed for pads, pours and footprints. A `placement` area restricts nothing.

## KT-BOARD-5 Graphics and text

- **5.1** Lines, arcs, circles, rectangles, polygons, curves, ellipses and elliptical arcs are read. A rounded
  rectangle becomes a polygon with arcs.
- **5.2** Without a `fill`, polygons off `Edge.Cuts` and rectangles and circles of zero width are filled.
- **5.3** An unfilled shape without a width gets 0.1 mm.
- **5.4** Hatched fills become 45-degree lines as wide as the stroke, ten widths apart, or wider so that about
  100 lines at most cross the larger side.
- **5.5** Board text is always visible and keeps its angle. `knockout` is kept.
- **5.6** Text boxes place their text inside the box by justification and margins, and draw their border when it
  is enabled and has a width. Before version 20230825 a stroke width enables it.
- **5.7** Dimensions become a text and lines. KiCad 5 stores the lines; later ones are rebuilt from points and
  style, with an estimated gap around the text. `target` becomes a cross and a circle. Tables become
  their cells, separators and borders; cells covered by a span are left out.
- **5.8** Text variables expand as in KT-PROJECT-5.

## KT-BOARD-6 Outline

- **6.1** `Edge.Cuts` drawings of the board and its footprints are joined where their ends are within 10 µm, giving
  outlines and cut-outs. The drawings are kept as graphics too.
- **6.2** Drawings that do not close give the warning `kicad.pcb.open-outline`. When no closed outline spans them
  all, their bounding box becomes the outline and closed shapes inside it cut-outs.

## KT-BOARD-7 Not read

- **7.1** `image`, `point` and `barcode`, on the board or in a footprint, are skipped with `kicad.pcb.skipped`. So is
  every unknown item of the board. An unknown item of a footprint is ignored without a diagnostic.
- **7.2** An item on an unknown layer is dropped with `kicad.pcb.unknown-layer`.
- **7.3** Groups, teardrop settings, thermal reliefs, design rules other than KT-PROJECT-4 and plot settings other
  than `viasonmask` are ignored without a diagnostic.
