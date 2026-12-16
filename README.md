# KiCad Tools Rust

Reads KiCad files into the format-neutral `ecad-model`:

- boards (`.kicad_pcb`, including KiCad 10.99 footprint transforms): stack-up, outline, pads of every shape,
  tracks and arcs, vias, filled zones, graphics, text, footprints with 3D models;
- schematics (`.kicad_sch`) with hierarchy and per-instance designators;
- footprint (`.kicad_mod`) and symbol (`.kicad_sym`) libraries, including single-footprint
  `kicad_footprint_lib` wrappers;
- projects: `read_project` loads the root schematic hierarchy and the board together.

```rust
let design = kicad_tools::read_any("board.kicad_pcb", &std::fs::read_to_string(path)?)?;
let project = kicad_tools::read_project(std::path::Path::new("design.kicad_pro"))?;
```

## Building

The format-neutral model lives in
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust) (`crates/ecad-model`).
pcb-viewer-rust uses SHA-256 git objects, which Cargo cannot fetch as a git dependency, so
the readers use the model from a sibling checkout:

```text
work/
├── pcb-viewer-rust/      # ecad-model, ecad-project, ecad-svg, pcb-scene3d
├── kicad-tools-rust/
├── altium-tools-rust/
└── gerbers-tools-rust/
```

```sh
cargo test
cargo clippy --all-targets
```

Once the crates are published to crates.io the path dependency can become a version
dependency.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. This is a clean-room implementation written from file format documentation
and observed file contents; it contains no code from GPL-licensed ECAD libraries.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion
in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
