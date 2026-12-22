# KiCad Tools Rust

Reads KiCad files into the format-neutral `ecad-model`, and writes footprints and symbols
from it. It reads:

- boards (`.kicad_pcb`, including KiCad 10.99 footprint transforms): stack-up, outline, pads of every shape,
  tracks and arcs, vias, filled zones, graphics, text, footprints with 3D models;
- schematics (`.kicad_sch`) with hierarchy, per-instance designators and units, and KiCad 10
  variants;
- footprint (`.kicad_mod`) and symbol (`.kicad_sym`) libraries; `read_footprints` reads every
  footprint of a multi-footprint `kicad_footprint_lib` file;
- projects: `read_project` loads the root schematic hierarchy, the board and the project's
  variants together.

```rust
let design = kicad_tools::read_any("board.kicad_pcb", &std::fs::read_to_string(path)?)?;
let project = kicad_tools::read_project(std::path::Path::new("design.kicad_pro"))?;
```

It writes library parts for KiCad 9 and later: `write::footprint` (with the 3D model inside
the file when `embed_models` is set) and `write::symbol`. `write::footprint_with_report` also
lists what the file does not hold; a pad whose hole or copper KiCad cannot express is an error.
`library::put_symbol` adds a symbol to a `.kicad_sym` library and leaves the rest of the file as
it is; it writes the symbol in the format version of that library, which can be older than
KiCad 9. Libraries of KiCad 6 and newer are written as that KiCad writes them. A replaced
symbol passes on what the model has no place for, such as alternate pin functions and further
body styles, and `library::put_symbol_with_report` lists what is gone. `library::put_table_row` lists a
library in a project's table.

`library::update_symbol` and `library::update_footprint` change an item that exists: pass a
changed copy of what the reader gives, and only what differs is written into the file.
`library::remove_symbol` takes a symbol out.

The `ipc` feature (native only, off by default) keeps an open KiCad in step: `ipc::prepare`
refuses when KiCad 9 or 10 is open, when any open KiCad does not answer, or when the library
has unsaved edits or KiCad does not say whether it has. `reload` tells KiCad 11 to load the
changed library again, which it does in the background. `examples/add_symbol.rs` shows the order.

For symbols with KiCad 10.99 pin maps, `Pin.number` is the logical number
shown on the schematic. Use `Pin::pad_numbers()` to match its physical pads.
The reader applies the footprint association, selected map and placement edits.

To serialize a parsed design, depend on `ecad-model` directly with its default
`serde` feature. The reader leaves that feature off.

## Building

Use Rust 1.95 or newer and Python 3.11 or newer. Keep a sibling checkout of
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) so Cargo can
resolve `../pcb-viewer-rust/crates/ecad-model`. Run the following commands from
`kicad-tools-rust`. This repository includes its own build script.

### PowerShell

```powershell
python scripts/clean-build.py --preview build --locked
python scripts/clean-build.py build --locked
python scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked
python scripts/clean-build.py test --locked --test input_integrity
python scripts/clean-build.py run --locked --example summary -- tests/samples/connector-demo.kicad_pcb
python scripts/test_clean_build.py
```

### Linux and WSL

```sh
python3 scripts/clean-build.py --preview build --locked
python3 scripts/clean-build.py build --locked
python3 scripts/clean-build.py clippy --locked --all-targets -- -D warnings ::: test --locked
python3 scripts/clean-build.py test --locked --test input_integrity
python3 scripts/clean-build.py run --locked --example summary -- tests/samples/connector-demo.kicad_pcb
python3 scripts/test_clean_build.py
```

Every top-level compilation starts with a clean local `target`. The script takes
an exclusive lock before cleanup and keeps it through the last stage. Use
`--preview` to inspect the planned cleanup without modifying files. A literal
`:::` separates Cargo stages sharing one cleanup. The Clippy and test command
above reuses its own intermediates. Separate invocations clean again, even for
identical arguments. Finished outputs remain available until the next invocation.

Use the same script for `check`, `run`, `bench`, examples, release builds
(`build --locked --release`) and WebAssembly
(`check --locked --target wasm32-unknown-unknown` with that Rust target installed).
Plain Cargo and IDE tasks that launch Cargo directly bypass cleanup. Configure
compiling tasks to use this script. Formatting alone can use
`cargo fmt --all --check`.

Inherited Cargo output directory settings are ignored. Only the private local
`target` is cleaned. Keep project files and anything you need to retain outside
it. If cleanup is blocked, wait for other builds to finish and inspect the
reported paths before retrying. Compiling this reader as a dependency never
starts cleanup. A standalone build leaves sibling targets alone.

Keep projects, installed KiCad files, `Documents/kicad-libs`, submodules, models and `tests/samples` read-only. Use a scoped temporary location for round-trip comparisons and clean it on interruption. The
`input_integrity` integration test checks the KiCad input hashes after
successful and failed operations.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. This is a clean-room implementation written from file format documentation
and observed file contents; it contains no code from GPL-licensed ECAD libraries.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
