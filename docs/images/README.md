# Pictures

Every picture is drawn from the files in [../samples](../samples) by the program in
[generator](generator), which reads them with this library and draws the model with the renderers of
[pcb-viewer-rust](https://github.com/FlamboyantEngineer/pcb-viewer-rust).

| Picture | Shows |
| --- | --- |
| `board.png` | `sensor-module.kicad_pcb`: copper, silkscreen and outline from the top |
| `board-net.png` | The same board with the net `+3V3` highlighted |
| `schematic.png` | `sensor-module.kicad_sch` |
| `symbol.png` | `SENSOR-QFN16` of `parts.kicad_sym`, written by `library::put_symbol` and read back |
| `footprint.png` | The QFN-16 of `parts.pretty`, written by `write::footprint` and read back |

## Making them again

Run from the repository root. The generator has its own manifest and lockfile.
The cold runner still checks and cleans only this repository's private `target`.

```sh
cd docs/images/generator
python3 ../../../scripts/clean-build.py run --release --locked -- ../../.. ..
```

Review the regenerated images in `docs/images` before committing them.
