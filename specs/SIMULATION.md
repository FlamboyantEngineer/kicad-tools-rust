# Circuit simulation

Feature `simulation`: what KiCad keeps of its simulator beside the fields of the symbols (KT-SYM, KT-EDIT-5) and the texts of the sheets (KT-EDIT-7).
KiCad's API and `kicad-cli` of 11.0.0-rc1 run no simulation and give no results. They give the SPICE netlist, which a program can run in ngspice.

What the files hold was read from projects that KiCad 11.0.0-rc1 and its demonstration projects saved.

## KT-SIM-1 Project settings

- **1.1** `SimulatorSettings` are `schematic.ngspice.model_mode` and `.workbook_filename` of a `.kicad_pro`. A value that is missing is that of a new project: 4, for `PSpice` and `LTspice`, and no workbook.
- **1.2** The same settings give the same bytes. Others are written into the JSON, and everything else of the project keeps its value.

## KT-SIM-2 Workbooks

A `.wbk` file is JSON with `tabs`, one for each analysis. KiCad has no probes on the sheet: the plotted signals of a tab have their part.

- **2.1** A tab has the line of its analysis and its signals with their colours. `V(/out)` is the voltage of a net, `I(R1)` a current, `P(Q1)` a power, and anything else an expression. Gain and phase of one
  signal count once. When setting a plot, the first request for each nonempty signal counts. Repeating it cannot multiply its curves.
- **2.2** `set` changes the tab of the same analysis or adds one. Both `set` and `remove` match the analysis name regardless of case.
  Measurements, margins, other commands and the curves that stay keep what they have. A new curve gets the next of KiCad's colours, and its
  `trace_type`: 1 for a voltage, 2 for a current and 16 for a power, with 256 over time. Over frequency there are two, with 512 and 4 for the gain or 8 for the phase.
- **2.3** An expression is also put among `user_defined_signals`.
- **2.4** What is no JSON object, or has no version as the workbooks before KiCad 7, is `Damaged`. A version over 6 is `Newer`.
  Tabs must be objects. The lists `tabs`, `user_defined_signals`, `commands` and `traces` may be absent. A list that is present
  and is no array makes the workbook `Damaged`, so changing a plot cannot overwrite an unrecognised value.
  The first command, if present, must be a string. Each trace must have a nonempty string for its `signal`.

## KT-SIM-3 Directives

- **3.1** KiCad puts a text into the netlist when one of its lines starts with a dot and a letter. `directives` gives the lines of such a text without comments.
