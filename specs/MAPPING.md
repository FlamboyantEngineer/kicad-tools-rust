# Mapping into the model

## KT-MAP-1 Units and axes

- **1.1** Lengths become integer nanometres, clamped to ±2,147.483637 mm.
- **1.2** Board, footprint and sheet files are Y down; the model is Y up, so Y changes sign. Symbol
  libraries are Y up and keep their sign.
- **1.3** Angles are degrees counter-clockwise as seen in both. A missing angle is 0.
- **1.4** A missing coordinate is 0.

## KT-MAP-2 Shapes

- **2.1** An arc is read from start, mid and end. Without `mid` it is the KiCad 5 form: `start` is the
  centre, `end` the start point, `angle` (default 90) the clockwise sweep.
- **2.2** A circle's radius is the distance from `center` to `end`, or `radius`.
- **2.3** A rectangle may have a corner `radius`.
- **2.4** `pts` takes `xy` points and `arc` items; the arcs are flattened to 2 µm.
- **2.5** A `polyline` whose first and last points agree (three or more points) is a polygon. A curve
  needs exactly four points.
- **2.6** An ellipse stays an ellipse. An elliptical arc becomes a polyline with one point per 0.1 to 5
  degrees. An end angle before the start wraps once; a difference of 360 or more is a whole turn.
- **2.7** A shape without its required points is dropped. Boards and footprints report it with `kicad.pcb.skipped`
  unless it is a track; schematics do not.

## KT-MAP-3 Strokes, fills and colors

- **3.1** `stroke` gives width, dash (`dash`, `dot`, `dash_dot`, `dash_dot_dot`, else solid) and color. The
  old `(width w)` gives the width alone.
- **3.2** Colors are `r g b` in 0 to 255 with alpha in 0 to 1 (default 1). All zeros means no color.
- **3.3** Line endings (KiCad 11 `start_shape`, `end_shape`: `arrow`, `arrow_open`, `circle`, `square`) apply
  to open shapes only. Unknown styles are ignored.
- **3.4** Schematic fills are none, `outline`, `background` or `color`. Hatched fills are drawn unfilled, with
  the diagnostic `kicad.sch.unsupported`.

## KT-MAP-4 Text

- **4.1** Without `effects` a text is 1.27 mm high and wide, centred both ways. On boards, `effects` without
  a font size means 1.524 mm.
- **4.2** A text is hidden by `hide` beside or inside `effects`.
- **4.3** The pen is the written `thickness`, at most a quarter of the smaller text size. From version
  20260826 the thickness of bold text in the stroke font is multiplied by 1.6. A thickness of 1 nm or
  less means automatic.
- **4.4** `{slash}`, `{backslash}`, `{dblquote}`, `{quote}`, `{lt}`, `{gt}`, `{colon}`, `{space}`, `{tab}`,
  `{return}` and `{brace}` are replaced by their characters, also in the names of sheets, bus aliases and their members. Pin names are kept as written.
- **4.5** In files before version 20210606, `~` switches an overbar on and off: `~CS~` becomes
  `{return}` and `{brace}` are replaced by their characters. After a `$` they are a text variable (`${slash}`) and stay.
  Pin names are kept as written.
- **4.5** In boards and footprints before version 20210606, `~` switches an overbar on and off: `~CS~` becomes
  `~{CS}`. A space, `)` or `}` also ends the overbar and stays outside it, as does the end of the text. `~~` is a
  tilde and switches nothing; of three, the first two are the tilde. The same holds
  for labels, texts, pin names, `Value` fields and the names of sheets, sheet pins and buses in schematics and symbol libraries of
  that age. A text that has `~{` anywhere is in
  the new notation and is kept as written, and so is a lone `~`.

## KT-MAP-5 Layers

- **5.1** Layer names map as follows, with `F` as the top and `B` as the bottom:

  | KiCad | Model |
  | --- | --- |
  | `F.Cu`, `B.Cu`, `In<n>.Cu` | `Copper` (top, bottom, inner `n` from the top) |
  | `*.SilkS`, `*.Silkscreen` | `Silkscreen` |
  | `*.Mask`, `*.Paste` | `SolderMask`, `SolderPaste` |
  | `*.Adhes`, `*.Adhesive` | `Adhesive` |
  | `*.CrtYd`, `*.Courtyard`, `*.Fab` | `Courtyard`, `Fabrication` |
  | `Edge.Cuts`, `Margin` | `BoardOutline`, `Mechanical(0)` |
  | `Dwgs.User`, `Cmts.User`, `Eco1.User`, `Eco2.User` | `User(0)` to `User(3)` |
  | `User.<n>` | `Mechanical(n)` |

- **5.2** `Inner<n>.Cu` of the first format counts from the bottom: it is inner layer `15 - n`.
- **5.3** An inner layer the board does not have is unknown.
- **5.4** The wildcards `*.X` and `F&B.X` stand for both sides, `*.Cu` for all copper and `*In.Cu` for the
  inner layers. They are used in pads and zones.
- **5.5** `layer_name` is the inverse. Layers KiCad lacks go to `Dwgs.User` (keep-out, drill) or to `User.<n>`
  with `n` at most 45.
