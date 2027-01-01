# Writing footprints

`write::footprint` writes the component of a board as a `.kicad_mod` and tells in `Written::diagnostics` what the file does not
hold. *Reported* below means there; [LIMITS.md](LIMITS.md) has the codes.

## KT-WFOOT-1 File

- **1.1** The version is `FootprintOptions::version`: 20241229 (`FOOTPRINT_VERSION`, KiCad 9) unless the caller says another. A later
  one is stated with the same spelling. Before 20241229 a file holds no other files, so embedded models are left out and reported. A version
  before 20240108 (`OLDEST_FOOTPRINT_VERSION`, KiCad 8) gives `WriteError::Version`. `generator` and `generator_version` name the
  program that writes.
- **1.2** The component is taken to be at the origin. Its position, rotation and side are not applied to its items: a component that is not at
  the origin, turned or on the bottom is written with its items where they are, and reported.
- **1.3** Lengths have at most six decimals, which is one nanometre, and no trailing zeros.
- **1.4** The board holds one component, as `read_footprint` gives it. All its pads and texts are written. A second text of the designator or the
  value is written as the text `${REFERENCE}` or `${VALUE}`.
- **1.5** A colon in the footprint's name ends a library's name in KiCad. A prefix that is the component's `library` is dropped; any other
  colon becomes `_` and is reported.

## KT-WFOOT-2 Fields

- **2.1** Reference and Value are written at their texts. Without a text they go 1 mm above and below the pads, vias, holes and
  courtyard, or the drawings when there is none of these. A designator that is empty and has no text becomes `REF**`, and such a value the
  name of the footprint. Other properties are written at a
  matching text, else hidden on the fabrication layer. In a file that changes in place, fields with the same text are
  told apart by their order. `ki_*` properties have no place.
- **2.2** `FootprintOptions::tags` replaces the component's `tags`.
- **2.3** The attribute is `through_hole` when a plated pad has a number no surface pad has, else `smd` when there is a surface
  pad with copper. `board_only`, `exclude_from_pos_files`, `exclude_from_bom` and `dnp` follow.
- **2.4** A free text equal to the designator is written as `${REFERENCE}`. So a caller that gives the component another designator has to
  change such a text too.
- **2.5** `Component::net_ties` becomes `net_tie_pad_groups`. A comma in a pad number gets a backslash, as KiCad reads it.
- **2.6** In field values and free text, a literal escape spelling such as `{slash}` starts with `{brace}`
  in the file so that it survives KT-MAP-4.4. Variables and markup keep their braces.

## KT-WFOOT-3 Drawings

- **3.1** Lines, arcs, circles, plain rectangles and curves are written as such. Polylines become lines. Rounded rectangles, polygons
  and ellipses become polygons with straight edges; arcs take steps of at most 10 degrees. An arc of 360 degrees or more is written as an
  unfilled circle, and one of more than 359 degrees as two arcs.
- **3.2** A filled polygon with holes is one outline with a cut without width to each hole, the form in which KiCad stores such areas.
  Holes that overlap are cut out as one.
  An unfilled one is an outline for each. Left out and reported: line endings, text colors and frames, erasing shapes, and keep-out shapes on
  copper. On other layers a keep-out shape is written and only its restrictions are reported.
- **3.3** KiCad gives no net to drawings of a footprint. Tracks and copper drawings with the net of a numbered pad are therefore written as
  free-form pads with the number of the first such pad: one for each piece that hangs together on a layer. Lines, arcs and curves stay
  such. They read back as pads. Other tracks are written as drawings with their width; when they or a copper drawing had a net, that is
  reported. Ellipses always stay drawings. KiCad fills no line, arc or curve: the filling of one is reported.
- **3.4** `Board::outlines` and `Board::cutouts` are drawn on `Edge.Cuts`, except those that the board has drawings of on that layer:
  `read_footprint` gives both. Beside drawings there that do not close no outline is drawn.

## KT-WFOOT-4 Pads

- **4.1** Every pad shape has a form in KiCad: an octagon is a rounded rectangle with four chamfers, a chamfered pad likewise.
- **4.2** A custom pad gets its anchor from its first polygon when that is the reader's anchor, else the largest circle that fits in
  the copper around the origin.
- **4.3** KiCad's slots are parallel to a side of their pad. A pad with a slot at another angle is written turned like the slot. Its hole
  and copper stay where they are; copper other than a circle becomes free-form. A free-form pad without a hole whose copper does not
  cover its origin gets its origin moved onto the copper, which stays where it is. With a drilled hole it is refused with
  `WriteError::Pad`. Holes in free-form copper are written as in 3.2.
- **4.4** A pad lists the copper layers its span holds, `*.Cu` when that is all of them, and none when it has no copper, also around a hole.
  A plated or unplated hole that does not go through the board is reported. Lands removed on single layers are written through the layer list. Other shapes on single layers are left out and reported, as
  is the pad-to-die delay. The die length is written.
- **4.5** Nonzero mask margin, paste margin and paste ratio are written. A zero that overrides the board's setting is not written, and
  reported with the number of pads.
- **4.6** The margins of a pad without copper are taken into its size, because the reader opens exactly the size of such a pad
  (KT-FOOTPRINT-4.7). When the mask and the paste differ they become a pad each; with a hole the paste gets the size of the mask, which is
  reported. An opening that its margin closes is left out.
- **4.7** Holes and slots without a pad (`Board::holes`) are written as unplated pads of the size of the hole, open to the mask. Those that
  are plated or do not go through the board are left out and reported.
- **4.8** A via through the board is written as a plated round pad. It has the number of the pad on its net whose copper on an outer layer it is in, else of the first
  pad on its net, else of any pad that it is in, else none, so that thermal vias are on the net of their pad. Diameters on single layers and the openings in the mask are kept. What fills or
  covers it is reported. A via that ends inside the board is left out and reported.

## KT-WFOOT-5 Models

- **5.1** Models with a path are written with it. Embedded models are stored in the file unless `embed_models` is off
  ([EMBEDDED.md](EMBEDDED.md)). Models for analysis always are (KT-EMBED-3).
- **5.2** Models without a path, and embedded ones that are not stored, take the next one of `FootprintOptions::model_paths`; without
  one they are left out and reported.
- **5.3** An embedded model whose name does not have an extension that KiCad knows for its format gets it (`SOT23.step`, `R1.p21.step`, and
  `.stpz` when a STEP file is compressed). A ZIP or gzip model keeps `.stpz`, `.stp.gz` or `.step.gz`. Even a plain `.step`
  or `.stp` name gets `.stpz` for compressed data so the bytes are stored without text padding.
  A model without data is left out and reported.

## KT-WFOOT-6 Reports and errors

- **6.1** Also reported: the component height, zones and keep-out areas, the vias of 4.8 and the holes of 4.7. Things of one kind are
  counted in one diagnostic.
- **6.2** Not reported, because the reader does not keep them: variables other than `${REFERENCE}`, embedded files that are not models,
  pad functions, and text boxes and dimensions as such (their lines and texts are written).
- **6.3** A board without a component gives `WriteError::NoComponent`, one with several `WriteError::SeveralComponents`.
- **6.4** An angle, scale, opacity or ratio that is not finite gives `WriteError::NotFinite`.

## KT-WFOOT-7 Changing in place

`library::update_footprint` takes the board as `read_footprint` gave it, with changes, and applies the difference to the file.

- **7.1** Only what differs is written; the rest keeps its bytes, whether the reader knows it or not. A board given back unchanged gives
  the same text. A library header around the one footprint, and comments before it, stay. New lines end like the first line of the file.
- **7.2** Pads are matched by number, then by place; drawings and other items by order. A changed item keeps its UUID, thermal
  settings and entries this library does not know. A new corner of a polygon keeps its place in the outline.
- **7.3** Kept beside a change: words of `attr` the reader does not take (such as `allow_missing_courtyard`), drawing layers of a pad,
  `locked` and `unlocked`, and embedded files that are not 3D models. A new embedded file goes into the table the file has.
- **7.4** A changed or removed property takes its text along. A changed `description` or `datasheet` also changes the field it was read
  from. Reference and value of KiCad 7 and older (`fp_text reference`) are changed there. A text that shows the designator or the value through a variable keeps the variable and follows
  the change; one that holds the same letters keeps them. A changed `description` adds no `Description` field.
- **7.5** The file keeps its version, but new entries are spelled as in version 20241229 (KiCad 9), with the pen of bold text and
  zero margins by the rules of the file's version. A changed older file may not open in the
  KiCad version it came from.
- **7.6** `LibraryError::Unsupported` is returned when the file holds the items of a changed kind in another number than the reader gives
  (the lines of text boxes and tables, for example), when a pad has no form in KiCad, and when the new text, read again, is not the
  footprint that was asked for. Values are compared to within 0.00001 mm.
  A pad the caller left alone has to read as before, so one of two pads at one place is not taken for the other.
  Pads that differ in their ids alone count as the same.
- **7.7** A change that `write::footprint` would leave out gives `Unsupported`; what it leaves out of the unchanged footprint
  is no error. Not reported: a changed `library` or `uid`. Zones and keep-out areas of the file stay as they are.
- **7.8** Added tracks are written as drawings, also those with a net, and vias as in 4.8. No fields are added or moved as 2.1 does it.
- **7.9** The outlines and cut-outs that were read are those of the drawings on `Edge.Cuts`. They go when these are taken out, and one that is
  added is drawn.
