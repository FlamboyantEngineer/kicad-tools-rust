# Changes

What a program that uses this library has to change, and what it can use now.

## Unreleased

Boards and schematics that are not open in KiCad can be changed, and libraries of whole projects renamed, moved and
deleted with all their uses. What was left out or done differently is a list of diagnostics with codes instead of sentences.
The [changes of pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust/blob/dev/CHANGELOG.md) apply too: its types
are what the readers give.

### Features

| Before | Now |
| --- | --- |
| `live`, with the tools for agents | `live-tools`. `live` alone has no tools |
| | `edit`, new: files that are not open. `live` includes it, `ipc` does not |
| | `simulation`, new: settings, plotted signals and directives of the circuit simulator |

### Reading

| Before | Now |
| --- | --- |
| `Board::lengths` was filled | Empty until you call `Board::update_lengths` |
| `pcb::hidden_copper_layers(board, settings) -> Vec` | `pcb::hidden_layers(board, settings) -> Option<Vec<Layer>>`, all layers; `None` when the settings say nothing |
| `project_files(name, exists, load)` | `project_files(name, project, exists, sheets_in)`: the bytes of the project, and the files of the sheets in a sheet |
| Text that is not UTF-8 was an error in projects, schematics and footprint folders | It is read, with the diagnostic `kicad.project.invalid-text` |
| `library::read_symbol -> Result<SchSymbol>` | `Result<Read<SchSymbol>>`: `item` and `diagnostics` |
| A damaged board or top-level sheet failed the project | The other documents are read. `kicad.pcb.unreadable-board` and `kicad.sch.unreadable-sheet` name the damaged one |
| A project without documents was `Error::Io` | `Error::NoDocuments` |
| `trailing-text` was a warning | It is an error |

New: a project has the file version of its board in `SourceInfo::board_version`. `sexpr::merge_conflict` and the error `kicad.file.merge-conflict`; `find_designs` finds the projects, boards, sheets and libraries of a folder or an upload, and `open_design` opens each with its
reader; `files::FileKind::of_bytes` knows a file without a name; `read_any_bytes`; `ReadOptions` with `read_board_with`, `read_footprints_with` and `read_project_from_with`; `design_rules`;
`models::unpack_models`; `library::simulation`; ids of tracks, vias, zones, drawings, texts and pads; `Zone::settings` with the clearance, least width, pad
connection and islands of each copper zone.

### Writing and libraries

| Before | Now |
| --- | --- |
| `write::footprint -> Result<String>`, `footprint_with_report` | `write::footprint -> Result<Written>`; the text is `.text` |
| `write::symbol -> String`, `symbol_with_report` | `write::symbol -> Written` |
| `library::put_symbol -> Result<String>`, `put_symbol_with_report` | `library::put_symbol -> Result<Changed<SchSymbol>>` |
| `library::update_symbol`, `update_footprint -> Result<String>`, and the same with `_item` | One of each, with `Result<Changed<..>>` |
| `library::put_extracted_symbol -> Written` | `Changed<SchSymbol>` |
| `Written::left_out`, `FolderChange::left_out`, `Extracted::notes`, `StackupChanged::notes`, sentences | `diagnostics`. A height that a file does not hold has the code `kicad.lib.height-not-written` |
| `FootprintOptions`, `ExtractOptions` with all fields in a literal | More fields: end it with `..FootprintOptions::default()` |
| `TableRow { name, uri }` | `TableRow::new(name, uri)`; it also has the options, the description and `disabled` |
| `LibraryError::Unsupported` for a bad name or a missing parent | `BadName`, `MissingParent` |

Copper with a net is written as pads of that net, since KiCad gives lines and shapes of a footprint no net. A footprint
also keeps its net ties (`Component::net_ties`), the holes in its copper and filled shapes, and the cut-outs of the board.

Models are embedded in a written footprint unless `FootprintOptions::embed_models` is `false`. A new footprint without texts shows `REF**` and its
name beside the part.

New: `library_project`, which works on the libraries of whole projects; `library::put_symbols`, `SheetParts` and `BoardParts` for many
items at once; `pcb::stackup_support`; a file version of your choice in `FootprintOptions`.

### Electrical properties

Schematics and symbol libraries of KiCad 11 keep their custom properties in the model, for symbols, pins, labels, directives and sheet pins, and
labels have their ids. Every `NetLabel`, `SchSymbol` and `Pin` in a literal needs the new fields of `ecad-model`.

New: `edit::change_electrical` and `change_electrical_in_file` for closed files, `live::ops::change_electrical` for the open schematic, and the tools
`get_electrical_properties` and `edit_electrical_properties`. [What KiCad 11.0.0-rc1 does with these properties](specs/EM-AWARE.md) differs from what its file
format suggests: a placed pin has none of its own.

### Where KiCad is

| Before | Now |
| --- | --- |
| `install::Environment::model_places() -> ModelPlaces`, copied into `pcb_scene3d::kicad::Places` | `Environment::places() -> ecad_model::kicad::KicadPlaces`, which `ModelLibrary::find` takes as it is |

It also has the settings in use, KiCad's own libraries and the variables of library tables, as `library_project::LibraryWorkspace` needs.

### A running KiCad

| Before | Now |
| --- | --- |
| `ApiError::TooOld(String)` | `TooOld { version, needed }` |
| `ApiError::NotRunning` when no board is open | `NoDocument`; `is_not_open()` is true of both |
| `IpcError::Failed(String)` | `IpcError::Failed(ApiError)` |
| `live::Options::default` took the token from `KICAD_API_TOKEN` | The token is empty, and that of `KICAD_API_TOKEN` goes only to the KiCad it belongs to. More fields: end a literal with `..Options::default()` |
| `live::{Diagnostic, Severity}` | `live::Finding` with a `Diagnostic` of `ecad-model`. Its place is a point of the model: nanometres with Y up |
| `BurstBoard` told in sentences | `diagnostics` of `ecad-edit` |
| `check_schematic_layout` looked at local labels | It looks at global and hierarchical ones too |

New: `BurstBoard::use_tuning_patterns`; `live::ops`, typed functions for what the tools do; `live::tools::Session`; `Toolbox::{target, on, output_folders}`;
`Server::start_with`; `Document::export_current`; `live::tools::is_plain_command`, which says whether a raw command
only reads or is otherwise harmless; `ipc::prepare_with`. A new via carries its solder mask, filling and lands
(`ecad_edit::ViaFinish`); one that names none follows the board setup.

### Types that can grow

`Error`, `WriteError`, `LibraryError`, `IpcError` and `ApiError` are `#[non_exhaustive]`: a `match` needs a `_` arm. `library::{Listed,
Changed, FolderChange, Extracted, TableRow}` and `pcb::StackupChanged` are too, and are not made with a literal. `Extracted::new` takes a
name and a text that a program kept.
