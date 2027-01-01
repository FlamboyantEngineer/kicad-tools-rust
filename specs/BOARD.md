# Boards

`read_board` reads one `.kicad_pcb`. Footprints on it follow [FOOTPRINT.md](FOOTPRINT.md).

## KT-BOARD-1 Layers and stack-up

- **1.1** Copper layers are the table entries of type `signal`, `power`, `mixed` or `jumper`. There are at least two.
  `User.1` to `User.45` are none, although development versions of KiCad 9 gave them the type `signal`. An entry
  named `F.Cu`, `B.Cu` or `In<n>.Cu` is that layer, wherever it stands in the table. Renamed copper layers (KiCad 5)
  take the layers still free: the first entry of the table is the top, the last the bottom, the others the inner
  layers in table order. They resolve by their new names everywhere.
- **1.2** The board lists every known table entry, with its user name when one is quoted and the version is
  20200922 or later.
- **1.3** Thickness is `general/thickness`, else 1.6 mm.
- **1.4** A stack-up entry keeps layer, name (for copper the user's name of 1.2), material, thickness and its lock, color,
  permittivity, loss tangent, the name of the substance, and the frequency and model of the permittivity. A dielectric is
  a core or a prepreg by its `type`. Each sublayer is an entry of its own, named `<dielectric> (<n>)` from the second on.
  Paste layers are left out. The material `Not specified` is none.
- **1.5** Mask and silkscreen colors come from the stack-up, the top one first. Colors are `#RRGGBB`,
  `#RRGGBBAA` or one of the names in KT-BOARD-9; other names give no color. `copper_finish` becomes the finish.
- **1.6** `dielectric_constraints`, `edge_connector` and `edge_plating` become the build options of the board.
  KiCad does not save which edges are plated, so `Board::plated_edges` stays empty and `kicad.pcb.unsupported` says so.
  The viewers then show plating where copper reaches the edge (PV-DRAW-9.4 of pcb-viewer-rust).
- **1.7** Tracks, vias, zones, drawings and texts have the `uuid` or `tstamp` of their item as `id`, also a locked one. All that one item
  draws, such as the lines of a dimension or a zone on several layers, has the same.

## KT-BOARD-2 Nets

- **2.1** Items refer to nets by number, number and name, or (KiCad 10) name. Net 0 and an empty name are no
  net. A pad that names a different net than the one its number identifies is left unconnected with
  `kicad.pcb.unknown-value`. Names compare after escape and overbar conversion.
- **2.2** KiCad 5 `net_class` members set the class of their nets. Other classes come from the project
  ([PROJECT.md](PROJECT.md)).
- **2.3** Differential pairs are inferred from net names for every board. Routed lengths are left to the caller (KT-PROJECT-1.10).
- **2.4** Pads of a footprint that one entry of `jumper_pad_groups` names, and with `duplicate_pad_numbers_are_jumpers` pads
  of one number, are a `Jumper` that is not drawn: they miss no connection. The file holds no ratsnest lines;
  `ecad_model::ratsnest` works them out.

## KT-BOARD-3 Tracks and vias

- **3.1** `segment` and `arc` become tracks. One that also lists the solder mask of its side adds a mask
  opening, grown by its own `solder_mask_margin` or the board's.
- **3.2** A via spans its two layers only when it is `blind`, `buried` or `micro`; every other via is through. A
  via whose layers are not known copper, or a typed via with twice the same layer, is skipped with
  `kicad.pcb.unknown-layer`.
- **3.3** A via without a drill takes `via_drill` (a `micro` via `uvia_drill`) of its net's `net_class` in the file, else
  of the class `Default` there. Without either it gets 0 and `kicad.pcb.unsupported`. A padstack gives layers their
  own land.
- **3.4** A via opens the mask on an outer side it reaches unless it is tented there: by its own `tenting`, else
  the board's, else (older files) `viasonmask` in the plot settings, else tented. The opening is the
  land grown by `pad_to_mask_clearance`.
- **3.5** With `remove_unused_layers`, a via or plated pad loses its land on copper layers where nothing of its
  net reaches its hole: a track, a via, or a pad of another footprint. A zone keeps the land when the file
  names that layer in `zone_layer_connections`; if the file has no such list, when a zone of the net surrounds
  the hole. `keep_end_layers` keeps both end layers, `start_end_only` only those. A lost land has the size of
  the hole.
- **3.6** A via is filled, capped, plugged or covered (its `protection`) by its own `filling`, `capping`,
  `plugging` and `covering`, else by those of the board's `setup`, else not. `none` counts as missing, and each
  side is decided on its own. Before version 20250228 all are off, as in KiCad.
- **3.7** The fabrication `property` of a pad with copper says what its land is for, in `Board::fabrication`: `pad_prop_bga`,
  `pad_prop_heatsink` (`Thermal`), `pad_prop_testpoint`, `pad_prop_fiducial_glob` and `pad_prop_fiducial_loc`,
  `pad_prop_mechanical`, `pad_prop_castellated`, and `pad_prop_pressfit` (`ThroughHole`). A `connect` pad without
  one is a `Connector`. Any other pad has no record, because KiCad does not ask for the property.

## KT-BOARD-4 Zones

- **4.1** A zone becomes one model zone per layer. Its first `polygon` is the outline and further ones are
  holes. Priority and name are kept.
- **4.2** Fills are read as stored; nothing is poured. Before version 20250210 a fill without
  `(filled_areas_thickness no)` is grown by half of `min_thickness`. KiCad 4 `fill_segments` become strokes.
- **4.3** A fill outside the zone's layers is skipped with `kicad.pcb.unknown-layer`.
- **4.4** `keepout` gives the restrictions: `not_allowed` restricts. A kind it leaves out is restricted for
  tracks and vias, allowed for pads, pours and footprints. A `placement` area restricts nothing.
- **4.5** `settings` of a copper zone has what the zone says of its own fill: the `clearance` of `connect_pads`, `min_thickness`, and
  the pads: `yes` covers them, `no` keeps them apart, `thru_hole_only` gives reliefs to plated holes, and no word gives them to all pads. A
  relief needs both `thermal_gap` and `thermal_bridge_width`. `island_removal_mode` 1 keeps islands, 2 removes those below
  `island_area_min`, and 0 or a `fill` without it removes all. What is not stated or not known is `None`.
- **4.6** A nonempty legacy `net_name` gives the net of a copper zone even if its number is stale or
  missing. A rule area or a zone on a non-copper layer has no net.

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
- **5.7** Dimensions become a text and lines (KT-BOARD-8). `target` becomes a cross and a circle. Tables become
  their cells, separators and borders; cells covered by a span are left out. The lines of a turned table follow the
  angle of its first cell: the header line is under the first row as read.
- **5.8** Text variables expand as in KT-PROJECT-5.

## KT-BOARD-6 Outline

- **6.1** `Edge.Cuts` drawings of the board and its footprints are joined where their ends are within 10 µm, giving
  outlines and cut-outs. The drawings are kept as graphics too.
- **6.2** Drawings that do not close give the warning `kicad.pcb.open-outline`. When no closed outline is around them,
  their bounding box becomes an outline and closed shapes inside it cut-outs. Closed outlines beside the box stay
  boards. A single straight line makes a box only when nothing closes.
- **6.3** An arc whose start and end are one point, with another point as `mid`, is a circle. A closed shape without an
  area is left out with `kicad.pcb.unsupported`.

## KT-BOARD-7 Not read

- **7.1** `image`, `point` and `barcode`, on the board or in a footprint, are skipped with `kicad.pcb.skipped`. So is
  every unknown item of the board or of a footprint.
- **7.2** An item on an unknown layer, or without one, is dropped with `kicad.pcb.unknown-layer`. The same code names
  every unknown layer of a pad or zone, which keeps its other layers, and that of a footprint, which goes to the top.
- **7.3** Groups, teardrop settings, thermal reliefs, design rules other than KT-PROJECT-4 and KT-PROJECT-8, and plot settings other
  than `viasonmask` are ignored without a diagnostic.

## KT-BOARD-8 Dimensions

Points and directions below are as the file writes them, in board coordinates, also inside a footprint.
L is `arrow_length` (default 1.27 mm). Lines have the style's `thickness` (default 0.2 mm) and the layer of the
dimension; a line of no length is left out.

- **8.1** The text is drawn as written: the file stores its value, place and angle. A KiCad 5 dimension stores its
  seven lines too, and they are drawn as stored. The lines of later versions follow from 8.2 to 8.9.
- **8.2** An arrowhead is two strokes of length L from its tip, each opened 27.5° from the arrow's direction.
- **8.3** `aligned` measures from the first point to the second. Its bar joins the two points after both are moved
  by `height` at right angles to the measured line: for a line to the right, a positive height is down.
- **8.4** `orthogonal` measures along X (`orientation` 0) or along Y. Its bar runs in that direction, `height` away
  from the first point, below it or to its right when positive, and ends level with the second point.
- **8.5** In both, an extension line runs from each measured point to its end of the bar. It starts
  `extension_offset` (default 0) away from the point and goes `extension_height` (default L sin 27.5°) past the bar.
  A point on the bar has no such line in `orthogonal`; in `aligned` (`height` 0) it has one on the side of negative
  heights.
- **8.6** In both, an arrowhead has its tip at each end of the bar. `outward` arrows open towards the other end.
  `inward` arrows open away from it, and have a tail of 2 L in that direction.
- **8.7** `leader` has an arrowhead at the first point, opening towards the second. Its line starts `extension_offset`
  from the first point, passes the second and heads for the position of the text. It ends where it first meets the
  text box. Text frames 1 and 3 draw the box. Frame 2 draws a circle about its centre, as wide as the box is long,
  and the line ends at the circle. With no text the line ends at the second point.
- **8.8** `center` is a cross about the first point. The second point is the end of one of its four equal arms.
- **8.9** `radial` has a cross with arms of length L along X and Y at its first point, the centre. From the second
  point, on the curve, a line goes on in the direction of the radius for `leader_length` (default 3 L), then turns
  to the position of the text. An arrowhead at the second point opens along that line.
- **8.10** The bar of 8.3 and 8.4 and both lines of 8.9 are left out inside the text box. The box is an estimate about
  the position of the text, at its angle. Along the text it is as long as the advances of the longest line in the
  stroke font, 0.8 text widths and three pens, as KiCad 9 plots it. Across, it is 1.17 times the text height and pen, and 2 pens
  less for `aligned`, 2 more for `orthogonal` and `radial`, and 4 more for `leader`. An automatic pen counts as an
  eighth of the smaller text size.

## KT-BOARD-9 Color names

- **9.1** The names are values of the file format and are read in any case. The RGB values are this library's own
  choice, a plausible lacquer or ink for each name. They are not the colors KiCad renders.

  | Name | RGB |
  | --- | --- |
  | Black | 24, 24, 26 |
  | White | 240, 240, 236 |
  | Red | 168, 28, 36 |
  | Light Red | 205, 72, 70 |
  | Red/Orange | 214, 78, 30 |
  | Yellow | 222, 184, 32 |
  | Light Green | 110, 178, 70 |
  | Green | 24, 98, 56 |
  | Saturated Green | 0, 132, 48 |
  | Green/Blue | 14, 102, 110 |
  | Light Blue 1 | 74, 128, 186 |
  | Light Blue 2 | 104, 156, 208 |
  | Blue | 26, 68, 148 |
  | Purple | 74, 36, 112 |
  | Light Purple | 138, 92, 172 |

## KT-BOARD-10 Changing the stack-up

- **10.1** `pcb::change_stackup(file_name, text, stack)` gives a board file another stack-up, which is a changed
  `Board::stack()` of the same file. Only the `stackup` item, `general/thickness`, and with changes of copper layers the
  layer table and names of layers get new text. The rest of the file keeps its bytes.
- **10.2** An attribute that did not change keeps its text, and so do attributes and items this crate does not know. All
  dielectrics between two copper layers are written as one item with sublayers, numbered from the top, and paste
  layers stay. A dielectric with a permittivity or a loss tangent has a material too (`Unnamed` without one, which a diagnostic tells),
  because KiCad drops the figures otherwise.
- **10.3** What KiCad has no place for is not written and is told in `StackupChanged::diagnostics`: thermal and mechanical figures,
  names of dielectrics, plating, a second finish, and before file version 20260511 the frequency and the model. `StackupChanged::lost` has the
  figures of materials among them, by layer, and `stack` is the stack-up as the new file reads.
- **10.4** When copper layers are added or removed, the inner layers are named `In1.Cu` and on from the top and get
  the numbers of the file's version. Tracks, zones, vias, pads and drawings go with their layer. A removed layer must have
  nothing on it; the error counts what is there. A changed name of a copper layer becomes the user's name in the layer
  table.
- **10.5** Refused are an odd number of copper layers, more than 32 of them, a dielectric outside the outer copper, a second coat of a kind on a side,
  coverlay, adhesive and stiffener layers, and all that `Stackup::check_change` refuses.
- **10.6** A file without a stack-up gets one.
- **10.7** Line ends stay as they are. The result is read again, and an error is returned when its layers are not the new
  ones or the number of items on the board changed.
- **10.8** `pcb::stackup_support(version)` tells what a file of a version stores. A stack-up that is written reads back as
  `StackupSupport::trimmed` gives it, except that KiCad names the layers without a name.
