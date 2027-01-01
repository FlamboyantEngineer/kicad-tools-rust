# KiCad Tools Rust

[![CI](https://github.com/FlamboyantEngineer/kicad-tools-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/FlamboyantEngineer/kicad-tools-rust/actions/workflows/ci.yml)

A Rust library that reads KiCad projects, boards, schematics, footprints and symbols, writes
footprints and symbols, and changes boards and schematics in place. Everything it reads becomes one `Design` of
[`ecad-model`](https://github.com/FlamboyantEngineer/pcb-viewer-rust), a plain data model without
KiCad specifics: lengths in nanometres, Y up, items placed in board or sheet coordinates. KiCad does
not have to be installed.

| | |
| --- | --- |
| ![A small sensor board from the top: copper, pads, silkscreen and outline](docs/images/board.png) | ![The same board with every track, via and pad of the net +3V3 highlighted](docs/images/board-net.png) |
| A board, `.kicad_pcb` | The same board with one net highlighted |
| ![A schematic sheet with a regulator, a sensor, a connector, net labels and a title block](docs/images/schematic.png) | ![A sensor symbol with sixteen named and numbered pins and a thermal pad](docs/images/symbol.png) |
| Its schematic, `.kicad_sch` | A symbol, written by this library and read back |

The pictures are drawn from [docs/samples](docs/samples) with the renderers of pcb-viewer-rust;
[docs/images](docs/images/README.md) tells how. This library itself does not draw.

## What it supports

| | Read | Written |
| --- | --- | --- |
| Project `.kicad_pro` with its schematic and board | Yes: hierarchy, variants, net classes, text variables | No |
| Board `.kicad_pcb` | Yes | Changed in place: stack-up; with `edit` tracks, vias and places of parts |
| Schematic `.kicad_sch` | Yes | With `edit`, fields of the parts and texts changed in place |
| Footprint `.kicad_mod` | Yes | Yes, as KiCad 9 or another version from 8; or changed in place |
| Symbol library `.kicad_sym` | Yes | Yes: add, replace, change or remove a symbol, in the version of the library |
| Library tables | Names, locations, options, and whether a row is switched off | Add, change or remove a row |
| 3D models | Paths, and data embedded in the file | Paths, or embedded in the footprint |
| Design rules `.kicad_dru` | Length and skew rules; clearances and sizes for all nets or one class | No |
| Worksheets `.kicad_wks`, legacy `.sch` and `.lib` | No | No |

Files of KiCad 6 and newer are read, including those of KiCad 10.99 development versions. KiCad 5
boards are read as far as possible. The library does not fill zones, check rules or make netlists.

What a reader cannot represent it skips and lists in `Design::diagnostics`. The writers can list
what a file does not hold. The [specification](specs/README.md) says exactly what is read, written and
reported.

## Install

The library is not on crates.io. Clone it next to
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust), which holds `ecad-model`, and build it:

```sh
git clone https://github.com/FlamboyantEngineer/pcb-viewer-rust
git clone https://github.com/FlamboyantEngineer/kicad-tools-rust
cd kicad-tools-rust
cargo build --locked
```

In a project beside them:

```toml
[dependencies]
kicad-tools = { path = "../kicad-tools-rust" }
ecad-model = { path = "../pcb-viewer-rust/crates/ecad-model" }
```

Add `features = ["edit"]` or another one of the table below when you need it, and with `edit` the crate that plans and
merges changes: `ecad-edit = { path = "../pcb-viewer-rust/crates/ecad-edit" }`.
Read the [changes](CHANGELOG.md) before you take a newer checkout, and take the same branch of both.

It needs Rust 1.95 or newer. Its other dependencies are `base64` and `ruzstd`, for embedded files.
It builds for WebAssembly.

| Feature | Default | Adds | Cost |
| --- | --- | --- | --- |
| `edit` | Off | `edit`: changes boards and fields of schematics that are not open in KiCad, any version from 6 | `ecad-edit` of pcb-viewer-rust |
| `ipc` | Off | `ipc`: tells a running KiCad 11 that a library changed; `live::Client`, the connection alone | No dependency; not on WebAssembly |
| `simulation` | Off | `simulation`: settings, plotted signals and directives of KiCad's circuit simulator | `serde_json` |
| `live` | Off | `live`: reads and edits the board and schematic open in KiCad 11, runs its checks and exports; `live::ops` rounds corners, repeats layouts, connects pins, moves parts to sheets and more | `serde_json`; not on WebAssembly |
| `live-tools` | Off | `live::tools`: offers what `live` does to agents as tools with JSON in and out | `i_overlay`, with what `live` needs |

`ecad-model` has a feature `serde` to save a `Design` as JSON.

## Use

Read a project, with its board and all its sheets:

```rust
let design = kicad_tools::read_project("docs/samples/sensor-module.kicad_pro".as_ref())?;
for note in &design.diagnostics {
    println!("{}: {}", note.code, note.message);
}
let board = design.board.expect("a board");
for part in &board.components {
    println!("{} {}", part.designator, part.footprint);
}
let schematic = design.schematic.expect("a schematic");
assert_eq!(schematic.sheets.len(), 1);
# Ok::<(), kicad_tools::Error>(())
```

Read any single file. The kind is found from its content:

```rust
let path = "docs/samples/sensor-module.kicad_pcb";
let design = kicad_tools::read_any(path, &std::fs::read_to_string(path)?)?;
assert!(design.board.is_some_and(|board| !board.tracks.is_empty()));
# Ok::<(), Box<dyn std::error::Error>>(())
```

Write a footprint, and add a symbol to a library. Both give text; where it is saved is up to you:

```rust
use kicad_tools::library::put_symbol;
use kicad_tools::write::{FootprintOptions, footprint};

let path = "docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
let part = kicad_tools::read_footprint(path, &std::fs::read_to_string(path)?)?;
let file = footprint(&part.footprints[0], &FootprintOptions::default())?;
for note in &file.diagnostics {
    println!("{}: {}", note.code, note.message);
}

let path = "docs/samples/parts.kicad_sym";
let parts = kicad_tools::read_symbol_library(path, &std::fs::read_to_string(path)?)?;
// `None` starts a new library. Pass the text of an existing one to add to it.
let library = put_symbol(None, &parts.symbols[0], false)?;
assert!(library.text.starts_with("(kicad_symbol_lib"));
# let folder = std::env::temp_dir().join(format!("kicad-tools-readme-{}", std::process::id()));
# std::fs::create_dir_all(&folder)?;
std::fs::write(folder.join("QFN-16-1EP_3x3mm_P0.5mm.kicad_mod"), &file.text)?;
std::fs::write(folder.join("mine.kicad_sym"), &library.text)?;
# std::fs::remove_dir_all(&folder)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

`library::update_symbol` and `library::update_footprint` change an item that exists: pass a changed
copy of what the reader gives, and only what differs is written into the file.
`library::remove_symbol` takes a symbol out. `library::list_library` finds or adds a library in a project's table, and
`library::FootprintFolder` tells which files of a `.pretty` folder a change writes.

`library::extract_symbol` and `library::extract_footprint` take a part out of a `.kicad_sch` or `.kicad_pcb` file as a
library item, also when the library it came from is lost.

`library_project` works on whole projects without a running KiCad: it finds where a library really is and what uses it, and
renames, moves or deletes libraries and items with all their uses, writing all files or none and keeping the old ones where
you choose.

`pcb::change_stackup` gives a board file another stack-up: materials, thicknesses, finish, and added or removed copper layers.
It changes the text in place. Refill the zones in KiCad after a change of copper layers.

`design_rules` gives the clearances, track widths and via sizes of a project from its files.

With the feature `edit`, change a board or a schematic that is not open in KiCad, and save it. KiCad does not have to be installed:

```rust
# #[cfg(feature = "edit")]
# {
use ecad_edit::{Change, Options, Target, run};
use ecad_model::Point;
use kicad_tools::edit::{BoardFile, FieldChange, Keep, change_fields_in_file};
# let folder = std::env::temp_dir().join(format!("kicad-tools-readme-edit-{}", std::process::id()));
# std::fs::create_dir_all(&folder)?;
# for name in ["sensor-module.kicad_pcb", "sensor-module.kicad_sch"] {
#     std::fs::copy(format!("docs/samples/{name}"), folder.join(name))?;
# }

let mut file = BoardFile::new(folder.join("sensor-module.kicad_pcb"));
let read = file.read()?;
// Move R1 by 1 mm. Changes can also add and remove tracks and vias, such as an autorouter plans.
let parts = &read.board.components;
let r1 = parts.iter().position(|p| p.designator == "R1").ok_or("no R1")?;
let changes = vec![Change::MoveComponent {
    id: read.ids.components[r1].clone().ok_or("R1 is locked")?,
    position: parts[r1].position + Point::from_mm(1.0, 0.0),
    rotation: parts[r1].rotation,
}];
// Merges them with what is in the file by now, and saves it.
let report = run(&mut file, &read, changes, &Options::default(), |_, _| Vec::new())?;
assert_eq!(report.applied.len(), 1);
for note in &report.diagnostics {
    println!("{}: {}", note.code, note.message);
}

let value = FieldChange {
    part: "R3".into(),
    field: "Value".into(),
    text: "4k7".into(),
    ..FieldChange::default()
};
change_fields_in_file(&folder.join("sensor-module.kicad_sch"), &[value], Keep::Beside)?;
# assert!(std::fs::read_to_string(folder.join("sensor-module.kicad_sch"))?.contains("\"4k7\""));
# std::fs::remove_dir_all(&folder)?;
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

Every byte that no change is about stays. A file that is open in KiCad or changed meanwhile is not written, and the version from before
stays beside it as `.bak` unless you say otherwise. Zones keep their old fill: fill them again in KiCad. `edit::change_board` and
`edit::change_fields` do the same to text in memory, also on the web.

`edit::change_electrical_in_file` sets electrical properties, such as the rise time of an output or the noise that a net bears, on parts, pins and
labels of KiCad 11 files. `live::ops::change_electrical` does so in the open schematic. See [specs/EM-AWARE.md](specs/EM-AWARE.md).

Find out what a folder or an upload holds, and open it. The reader for each design is chosen for you:

```rust
use ecad_model::files::Folder;
use kicad_tools::{DesignOptions, find_designs, open_design};

let mut folder = Folder::new("docs/samples");
for found in find_designs(&folder.paths()?, &mut folder) {
    let loaded = open_design(&found, &mut folder, &DesignOptions::default())?;
    println!("{}: read from {} files", found.name, loaded.read.len());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

A map of paths and bytes takes the place of `Folder` for files in memory. `files::FileKind::of` tells a file by its name and
`FileKind::of_bytes` by its content. For Altium's files, `altium-tools` has functions with the same names and results.

`project_files` lists the board and the sheets of a project, and `read_project_from` reads them from bytes in memory.
The routed lengths of a board are measured when you call `Board::update_lengths`, not when it is read.
`install` finds the installed KiCad, its programs, and with `Environment::places` its libraries, 3D models and settings, for
`library_project` and for the 3D scenes of pcb-viewer-rust.

With the feature `live`, work on the board that is open in KiCad 11:

```rust,no_run
# #[cfg(feature = "live")]
# {
let board = kicad_tools::live::Client::connect()?.board()?;
let mut tracks = board.items_by_net(&["GND"], &["KOT_PCB_TRACE"])?;
for track in &mut tracks {
    track.set("width.value_nm", 500_000);
}
// One undo step in KiCad.
board.commit("Widen GND", |board| board.update(&tracks))?;
println!("{} errors", board.check()?.errors());
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

For many changes that take a while to plan, such as an autorouted board, `live::BurstBoard` merges them with what
the user did in KiCad meanwhile and applies them as one undo step, with `ecad-edit` of pcb-viewer-rust. Its `use_tuning_patterns` turns the meanders of an
autorouter into KiCad's own tuning patterns.

[examples/](examples) has three programs: `summary` prints what a file holds, `connectivity` finds
loose wire ends, and `add_symbol` changes a library while KiCad is open.

## Documentation

- [Specification](specs/README.md): formats, mapping, versions, limits and diagnostic codes.
- [Changes](CHANGELOG.md): what a program has to change for a new version.
- API: `cargo doc --locked --no-deps --all-features --open`.

## Build and test

With `pcb-viewer-rust` beside this checkout, plain Cargo is all it takes:

```sh
cargo test --locked --features live-tools
cargo clippy --locked --all-targets --features live-tools -- -D warnings
cargo run --locked --example summary -- docs/samples/sensor-module.kicad_pcb
```

Run `cargo test --locked --test input_integrity --test write_roundtrip --test symbol_roundtrip`
for project and library comparisons. Never modify installed libraries,
`Documents/kicad-libs`, models, submodules or original project files. Keep prior
`verify-devmerge-diff` snapshots and logs in `target/evidence`.

Live project tests allocate separate temporary directories before copying
samples or opening sockets. The test owns each copy through setup and teardown.
Run `cargo test --locked --test input_integrity` to check interrupted
writes and cleanup after setup fails without starting KiCad. An older project
in the temporary directory is never reused or removed by name.

The viewer runner creates a marked `.pcb-test-*` directory for synthetic file
tests. Tests hold a shared file lock. The runner removes known outputs on
success or failure and checks interrupted runs again on the next test.
Busy, redirected, unmarked or unexpected files stay in place.

### Clean builds, as in CI

CI builds through a script that starts each build with a clean `target`. It needs Python 3.11 or newer.
It is a launcher for the one in the `pcb-viewer-rust` checkout next to this folder.
On Windows write `python` for `python3`.

```sh
cargo fmt --check
python3 scripts/clean-build.py clippy --locked --all-targets --features live-tools -- -D warnings ::: test --locked --features live-tools
python3 scripts/clean-build.py run --locked --example summary -- docs/samples/sensor-module.kicad_pcb
```

- `:::` separates stages that share one clean `target`. A new command cleans again.
- `--preview` before the command shows what would be cleaned and changes nothing.
- `check`, `bench`, `build --release` and `check --target wasm32-unknown-unknown` work the same way.
- Plain Cargo and IDE tasks do not go through the script. Do not run them while it works.
- The script cleans only this repository's `target`, never a sibling's, and ignores inherited output
  directories. If it stops, wait for other builds and look at the paths it names.

Tests never change their input files. `input_integrity` checks that.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. [THIRD-PARTY.md](THIRD-PARTY.md) lists material that is not the project's own.

This is an independent reader and writer of KiCad's file formats. Where the format leaves drawing to
the program, KiCad's behaviour was studied, including its source; no KiCad code is included.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
