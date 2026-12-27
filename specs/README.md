# Specifications

What this library reads, writes and reports, one file per area. A requirement has an id,
`KT-<AREA>-<n>.<m>`, and states one behaviour that can be checked. A change of behaviour updates its
requirement and its tests in the same pull request.

| File | Area | Main tests |
| --- | --- | --- |
| [SEXPR.md](SEXPR.md) | S-expression text, root keywords, file versions | `src/sexpr.rs`, `tests/input_integrity.rs` |
| [MAPPING.md](MAPPING.md) | Units, axes, text, strokes, colors, layer names shared by all readers | `tests/board_round5.rs`, `tests/schematic_round5.rs`, `tests/drawn_rules.rs` |
| [BOARD.md](BOARD.md) | `.kicad_pcb` | `tests/board.rs`, `tests/stackup.rs`, `tests/board_round5.rs`, `tests/drawn_rules.rs`, `tests/round8_kicad_pcb_*.rs` |
| [FOOTPRINT.md](FOOTPRINT.md) | Footprints on boards and in `.kicad_mod`, pads, 3D models | `tests/board.rs`, `tests/models.rs` |
| [SCHEMATIC.md](SCHEMATIC.md) | `.kicad_sch`: sheets, placed symbols, labels, tables | `tests/schematic.rs`, `tests/schematic_round5.rs`, `tests/schematic_round6.rs`, `tests/drawn_rules.rs`, `tests/round8_kicad_sch_*.rs` |
| [SYMBOL.md](SYMBOL.md) | `.kicad_sym` and embedded library symbols, pins, pin maps | `tests/schematic.rs`, `tests/schematic_round6.rs` |
| [PROJECT.md](PROJECT.md) | `.kicad_pro`, `.kicad_dru`, `.kicad_prl`, hierarchy, instances, variants, text variables | `tests/project.rs`, `tests/project_files.rs`, `tests/design_rules.rs`, `tests/schematic.rs`, `tests/round8_kicad_core_*.rs`, `tests/round8_kicad_sch_hierarchy.rs`, `tests/round8_kicad_pcb_rules.rs` |
| [FILES.md](FILES.md) | Names of KiCad files, variables in paths, the installed KiCad and its editors | `src/files.rs`, `src/paths.rs`, `src/install.rs` |
| [EMBEDDED.md](EMBEDDED.md) | Files stored inside boards and footprints | `tests/models.rs`, `src/write/embed.rs`, `tests/round8_kicad_core_embedded.rs` |
| [WRITE-FOOTPRINT.md](WRITE-FOOTPRINT.md) | Writing `.kicad_mod`, changing in place | `tests/write_roundtrip.rs`, `src/write.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_footprint.rs`, `tests/writer_reports.rs` |
| [WRITE-SYMBOL.md](WRITE-SYMBOL.md) | Writing library symbols, version thresholds, replacing, changing in place | `tests/symbol_roundtrip.rs`, `src/write/symbol.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_symbol.rs`, `tests/writer_reports.rs` |
| [LIBRARY-TABLE.md](LIBRARY-TABLE.md) | `sym-lib-table` and `fp-lib-table`, copying, renaming and removing symbols, where library items are used, taking items out of designs | `src/library.rs`, `src/library/*.rs`, `tests/library_items.rs`, `tests/extract.rs`, `src/links.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_library.rs` |
| [IPC.md](IPC.md) | Feature `ipc`: a running KiCad | `src/ipc.rs`, `src/ipc/wire.rs`, `src/live/client.rs`, `src/live/libraries.rs`, `src/live/proto.rs` |
| [EMBEDDED.md](EMBEDDED.md) | Files stored inside boards and footprints | `src/models.rs`, `tests/models.rs`, `src/write/embed.rs`, `tests/round8_kicad_core_embedded.rs` |
| [WRITE-FOOTPRINT.md](WRITE-FOOTPRINT.md) | Writing `.kicad_mod`, changing in place | `tests/write_roundtrip.rs`, `src/write.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_footprint.rs` |
| [WRITE-SYMBOL.md](WRITE-SYMBOL.md) | Writing library symbols, version thresholds, replacing, changing in place | `tests/symbol_roundtrip.rs`, `src/write/symbol.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_symbol.rs` |
| [LIBRARY-TABLE.md](LIBRARY-TABLE.md) | `sym-lib-table` and `fp-lib-table`, copying, renaming and removing symbols, where library items are used, taking items out of designs | `src/library.rs`, `src/library/*.rs`, `tests/library_items.rs`, `tests/extract.rs`, `src/links.rs`, `src/write/patch.rs`, `tests/round8_kicad_write_library.rs` |
| [LIBRARY-PROJECT.md](LIBRARY-PROJECT.md) | Libraries of whole projects: where they are, what uses them, changing them with all uses, backups, comparing footprints | `src/library_project/*.rs`, `tests/library_project.rs`, `tests/round8_live_tools_lib_librarian.rs` |
| [IPC.md](IPC.md) | Feature `ipc`: a running KiCad | `src/ipc.rs`, `src/ipc/wire.rs` |
| [LIVE.md](LIVE.md) | Feature `live`: reading and editing what is open in KiCad 11 | `src/live/*.rs`, `tests/round8_kicad_live_*.rs`, `tests/live.rs` (needs KiCad) |
| [EDIT.md](EDIT.md) | Feature `edit`: changing boards and fields of sheets that are not open in KiCad | `tests/edit.rs`, `tests/edit_fields.rs` |
| [TOOLS.md](TOOLS.md) | Feature `live-tools`: the open board and schematic as tools for agents, JSON in and out | `src/live/tools.rs`, `src/live/tools/*.rs`, `tests/round8_live_tools_*.rs`, `tests/live.rs` |
| [OPS.md](OPS.md) | Feature `live`: what takes several commands on the open board and schematic, as typed functions | `src/live/ops/*.rs`, `tests/round8_live_tools_board_edit.rs`, `tests/round8_live_tools_sch_edit.rs` |
| [LIMITS.md](LIMITS.md) | Errors, diagnostic codes, limits, what is not supported | `tests/diagnostics.rs`, `tests/input_integrity.rs`, `tests/round8_kicad_pcb_limits.rs`, `tests/round8_kicad_sch_limits.rs`, `tests/round8_kicad_core_documents.rs` |

Terms: *the model* is `ecad-model`, whose own documentation defines its types and conventions. A
*version* is the `YYYYMMDD` number a KiCad file states. Lengths are millimetres unless said otherwise.
