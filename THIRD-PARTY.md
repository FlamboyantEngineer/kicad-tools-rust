# Third-party material

## Files

| File | Origin | License |
| --- | --- | --- |
| `tests/samples/connector-demo.kicad_pcb` | Not recorded | Not recorded |

`docs/samples` was written for this repository and has its license. It was checked with this library,
not opened in KiCad. The small files in `tests/fixtures` were added together with the tests that use them.
The pictures in `docs/images` are drawn from `docs/samples` with
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust). No font file is in this repository.

## Data

`src/pcb.rs` maps the names of KiCad's solder mask and silkscreen colors to RGB values. The
code describes them as KiCad's own; their source is not recorded.

## Dependencies

Cargo downloads these; no source of theirs is in this repository. `Cargo.lock` has the exact versions.

| Crate | License |
| --- | --- |
| `base64` | MIT OR Apache-2.0 |
| `ruzstd` | MIT |
