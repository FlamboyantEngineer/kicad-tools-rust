# Writing footprints

`write::footprint_with_report` writes the first component of a board as a `.kicad_mod` and lists in `Written::left_out`
what the file does not hold. `write::footprint` returns the text alone.

## KT-WFOOT-1 File

- **1.1** The version is always 20241229 (`FOOTPRINT_VERSION`, KiCad 9). There is no output for older versions.
- **1.2** The component is taken to be at the origin. Its position and rotation are not applied to its items.
- **1.3** Lengths have at most six decimals, which is one nanometre, and no trailing zeros.
- **1.4** All pads and all plain texts of the board are written, whatever component they belong to, and the graphics of the first
  component or of none. So the board should hold one component, as `read_footprint` gives it.

## KT-WFOOT-2 Fields

- **2.1** Reference and Value are written at their texts, or at the origin when there is none. Other properties are written at a
  matching text, else hidden on the fabrication layer. `ki_*` properties have no place.
- **2.2** `FootprintOptions::tags` replaces the component's `tags`.
- **2.3** The attribute is `through_hole` when a plated pad has a number no surface pad has, else `smd` when there is a surface
  pad with copper. `board_only`, `exclude_from_bom` and `dnp` follow.
- **2.4** A free text equal to the designator is written as `${REFERENCE}`.

## KT-WFOOT-3 Drawings

- **3.1** Lines, arcs, circles, plain rectangles and curves are written as such. Polylines become lines. Rounded rectangles, polygons
  and ellipses become polygons with straight edges; arcs take steps of at most 10 degrees.
- **3.2** Left out and reported: holes of polygons, line endings, text colors and frames, erasing shapes, and keep-out shapes on
  copper. On other layers a keep-out shape is written and only its restrictions are reported.

## KT-WFOOT-4 Pads

- **4.1** Every pad shape has a form in KiCad: an octagon is a rounded rectangle with four chamfers, a chamfered pad likewise.
- **4.2** A custom pad gets its anchor from its first polygon when that is the reader's anchor, else the largest circle that fits in
  the copper around the origin.
- **4.3** A pad is refused with `WriteError::Pad` when its slot is not parallel to a side, when its free-form copper does not cover its
  origin, or when that copper has a hole other than a concentric one in a circle.
- **4.4** Lands removed on single layers are written through the layer list. Other shapes on single layers are left out and reported, as
  is the pad-to-die delay. The die length is written.
- **4.5** Nonzero mask margin, paste margin and paste ratio are written. A zero that overrides the board's setting is not written, and
  not reported.

## KT-WFOOT-5 Models

- **5.1** Models with a path are written with it. Embedded models are stored in the file with `embed_models`
  ([EMBEDDED.md](EMBEDDED.md)).
- **5.2** Models without a path take the next one of `FootprintOptions::model_paths`; without one they are left out and reported.

## KT-WFOOT-6 Reports and errors

- **6.1** Also reported: the component height, tracks, vias, zones and keep-out areas, and holes without a pad.
- **6.2** Not reported, because the reader does not keep them: variables other than `${REFERENCE}`, embedded files that are not models,
  pad functions, and text boxes and dimensions as such (their lines and texts are written).
- **6.3** A board without a component gives `WriteError::NoComponent`.
