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

The generator needs a renderer that the library does not, so it is not part of this workspace.
Copy it beside the checkouts of this repository and of pcb-viewer-rust, and build it there:

```sh
cp -r docs/images/generator ../kicad-tools-pictures
cd ../kicad-tools-pictures
cargo run --release --locked -- ../kicad-tools-rust ../kicad-tools-rust/docs/images
```

Look at each picture before you commit it, then delete the copy.
