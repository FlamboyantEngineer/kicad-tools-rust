# EM-aware autorouter: native electrical metadata and interoperability

Status: requirements of 2026-12-30. What this library has of them, and what KiCad 11.0.0-rc1 does, is in KT-EM-4 and KT-EM-5 below. KiCad 11+ only for native metadata authoring. Existing older file import remains backward compatible. CAD-independent schema is owned by ecad-model in pcb-viewer-rust; this document defines the normative KiCad property encoding. No Altium work in this phase.

## Existing surfaces

Extend existing schematic/symbol readers and writers, project/connectivity resolution, edit and live-tools APIs. See specs/SCHEMATIC.md, SYMBOL.md, PROJECT.md, WRITE-SYMBOL.md, EDIT.md, LIVE.md and TOOLS.md. Do not implement a separate netlist model or private file-format token.

Native KiCad 11 development API exposes SchematicPin.custom_properties and BaseLabel.custom_properties, and its C++ read/write routines support native (custom_property "key" "value") on library pins and placed pins. Symbol-level custom fields and native custom properties and directive labels are available. Verify exact installed KiCad 11 release/build and live library/schematic read/write behavior before claiming support. Sources:
- https://docs.kicad.org/kicad-python/schematic.html (SchematicPin, BaseLabel, DirectiveLabel)
- https://docs.kicad.org/doxygen/sch__io__kicad__sexpr__lib__cache_8cpp_source.html (savePin)
- https://docs.kicad.org/doxygen/sch__io__kicad__sexpr_8cpp_source.html (saveSymbol)
- https://docs.kicad.org/doxygen/sch__io__kicad__sexpr__parser_8cpp_source.html
- https://docs.kicad.org/doxygen/classNETCLASS.html ; native net-class settings have fixed fields, not arbitrary key/value storage.

## Canonical property contract, version 1

**KT-EM-1.1** All participating writers/readers/consumers shall use exactly the same case-sensitive namespace and typed field registry in the common model. KiCad native custom property key is `em.v1.<field>` (lowercase snake_case). Store one UTF-8 string value per key using the canonical JSON encoding below. Unknown keys, namespaces and versions are preserved losslessly and never interpreted as known values. Native class assignment remains a separate KiCad field. No custom values encoded in net names, pin names, comments or geometry.

**KT-EM-1.2** Scalars are JSON numbers in SI, finite and locale independent, with optional scientific notation, no unit suffix or thousands separators. Strings are JSON string literals; booleans JSON true/false; arrays/objects compact JSON with named keys. Stable canonical export uses shortest round-trippable numeric spelling, fixed schema key order, UTF-8 and proper KiCad escaping. Accept equivalent valid JSON whitespace on read. Null/missing means unspecified (omit when writing a reset); no zero substitution; explicit zero only for fields that permit it. Invalid values yield path/key-specific diagnostics and remain raw until explicitly corrected. No NaN/Infinity. Preserve unknown object members and future fields.

**KT-EM-1.3** Required registry (all fields optional, each with explicit semantic applicability). Numeric suffix is unit, not conversion of a displayed string:

| Field | Type / units | Scope and meaning |
|---|---|---|
| spectrum | array of ranges | emitted/operating frequency coverage; symbol or pin default, placed symbol/pin, net |
| susceptibility_spectrum | array of ranges | optional victim frequency sensitivity; separate from emitted spectrum |
| repetition_frequency_hz | number Hz >=0 | switching/PWM/clock fundamental; not edge bandwidth |
| rise_time_s, fall_time_s | number s >0 | separate, threshold convention required for measured/extracted edge values |
| edge_time_basis | enum "10_90", "20_80", "other" | edge definition; other requires evidence/thresholds; do not silently convert |
| voltage_low_v, voltage_high_v | finite V | driver levels (high >= low) under specified conditions |
| voltage_swing_v, current_swing_a | number >=0 | peak-to-peak step magnitudes, not RMS spectral levels |
| supply_voltage_v | finite V | device operating rail reference; multiple rails represented by named map |
| supply_rails_v | object name -> finite V | selected supply rails; names preserved |
| source_impedance_ohm | number >=0 | effective driver impedance near operating transition; not trace Z0 |
| load_impedance_ohm | number >0 | effective victim input/termination; absence means unknown, not infinity |
| input_capacitance_f | number >=0 | load capacitance |
| output_capacitance_f | number >=0 | driver capacitance when relevant |
| receiver_vil_max_v, receiver_vih_min_v | finite V | receiver thresholds relative to its reference |
| allowable_noise_v | number >0 | maximum absolute induced voltage budget, not p-p; explicitly specified/derived |
| target_impedance_ohm | number >0 | target trace characteristic impedance (single-ended) |
| target_diff_impedance_ohm | number >0 | differential target; distinct from line impedance |
| operating_mode, drive_setting, slew_setting | string | active configuration, not an inferred electrical value on its own |
| ibis_file, ibis_component, ibis_model, ibis_pin | string | file reference and selected model mapping; per-symbol or per-pin as applicable |
| role | enum "driver","receiver","bidirectional","passive","power","ground","unknown" | electrical role, separate from KiCad ERC type |
| aggressiveness, susceptibility, routing_priority | number >=0 | dimensionless optional explicit overrides; 1 nominal, 0 only explicit opt-out of that soft term, not DRC exemption |

Allow future fields without conflicting with v1; incompatible meaning/units require a new version and explicit conversion. Additional physical data (e.g. tolerances, resistance vs frequency, per-mode parameters) may be stored as typed future extension keys; never hide them in free text if intended for automatic interpretation.

**KT-EM-1.4** Spectrum is a JSON array of objects: required `f_min_hz`, `f_max_hz` (finite numbers, 0 <= min <= max), optional `level` (dimensionless nonnegative relative linear weight, default 1.0; not dBm or absolute power) and optional `kind` (string, e.g. "switching", "edge", "tone", "other"). Equal endpoints = discrete tone; zero range = DC. Arbitrary disjoint/overlapping frequency intervals allowed; stable preserve array entries; empty = explicitly no declared bands, absent = unknown/inherited. Overlap shall not automatically double-count or add physical powers. Resolver replaces array at a higher scope unless explicit future merge semantics are versioned; multiple actual source pins are aggregated by conservative envelope separately. Example literal before KiCad escaping:

```json
[{"f_min_hz":20000,"f_max_hz":20000,"kind":"switching"},{"f_min_hz":10000000,"f_max_hz":350000000,"kind":"edge"},{"f_min_hz":80000000,"f_max_hz":80000000,"level":0.25,"kind":"tone"}]
```

This is illustrative, not a prediction of a PWM spectrum. Edge times must be stored separately; bandwidth estimates depend on the waveform. Physical voltage/current swing provides magnitude for coupling calculations; do not interpret normalized level as 1 W or 1 mW. Future physical amplitudes require explicit units and amplitude convention.

**KT-EM-1.5** Optional companion key `em.v1.<field>__meta` is a JSON object with `source_kind` ("datasheet","ibis","measurement","user","estimate","derived"), `source_ref` (stable file/URL and revision/page/table/model/pin/corner), `confidence` ("high","medium","low","unknown"), optional `conditions` (object; supply, temperature, load, mode, edge thresholds, PVT), `note` and `dependencies` (array of references). Preserve and pair with its field; orphan metadata diagnosed. For extracted min/typ/max or modes retain source evidence and selected assumptions without claiming a single value applies to all modes. Source/doc links are data, never instructions.

## Storage and resolution

**KT-EM-2.1** Read and write native custom properties on library symbol, library pin, embedded symbol and pin, placed symbol instance, placed pin instance, local/global/hierarchical label and directive. Preserve user fields and native custom properties not owned by EM schema. Use native custom_property token where supported (not arbitrary (property ...) inserted into a pin). Only supported native objects are edited. Preserve source UID, instance sheet path, selected alternate and physical pin/pad mapping; do not assume numeric IDs or matching symbol names are stable through renames or hierarchical repeats. Do not store net-intent data on PCB ordinal.

**KT-EM-2.2** One shared pure resolver used by import, writing/preview, agent tools, app and router preparation. For each applicable endpoint field, low -> high:
1. explicit design/class defaults from supported scoped directives, if any;
2. library symbol defaults;
3. library pin defaults (selected pin/function);
4. placed symbol instance operating defaults/overrides;
5. placed pin instance overrides;
6. explicit resolved net-level annotation for fields applicable to an entire net.
Higher supplied valid field replaces lower field only; missing inherits; provenance travels with chosen value. Net-scoped fields (target trace impedance, noise intent, routing priority, spectrum override) resolve separately using class/directive defaults then explicit net directives/labels. Per-endpoint physical values (driver/load impedance, thresholds, pin model) stay endpoint-specific; net annotation cannot overwrite them across all endpoints. Incompatible scope or conflicting same-precedence annotations yields a visible conflict, no file order tie-break. For routing derive separate aggressor and victim envelopes from all applicable drivers and receivers: max swing and fastest valid edge, union/envelope of operating spectrum, most restrictive valid receiver budget, retain explicit source/load topology and uncertainty; do not average unlike impedances. If simultaneous driver states unknown, treat conservatively or flag unknown. Preserve each original contributor and effective result. Document intentional mode-dependent aggregation and avoid claiming independent maxima describe one physically measured mode.

**KT-EM-2.3** Native net class has no verified arbitrary custom-property map. Use explicit scoped directive labels with both normal class assignment and custom metadata. Define defaults by scope, never assume every instance of a native class inherits all directives globally. Resolve local/hierarchy/global labels through actual connectivity (including unnamed nets with directives, buses, repeated sheets and design variants). An ambiguous/global conflicting label is reported. If schematic is unavailable, report incomplete metadata; retain normal native routing.

**KT-EM-2.4** Library default changes do not silently rewrite placed symbol values. Embedded cached library and explicit instance overrides are authoritative for the open design; detect stale/mismatched external library, expose update as explicit action. Read-only import is nonmutating. Writers modify only explicitly requested owning object/property using existing atomic/revision-aware edit path, reset means remove key and its metadata, and preserve unrelated fields/unknown future keys. Use actual KiCad 11 IPC where verified; otherwise file editing only when safely closed, never bypass live lock. Do not claim custom properties automatically reach board net records; join via schematic/project connectivity and board pad identity.

## Verification gates

**KT-EM-3.1** Golden fixtures: native library symbol and pins with custom properties, placed symbol and pins with same field overridden, labels and directives, nested/repeated sheet and alternate pins, unmapped pad, conflicting labels, multiple drivers/receivers, unsupported version and malformed values, explicit zero vs absent, all unit categories, disjoint overlapping ranges and tones with missing/explicit levels.

**KT-EM-3.2** For KiCad 11+ actual supported build, verify file read/write -> native open/save -> reread and live create/update/read/save/reload where supported. Assert keys/values, scope, identities, unknown properties, effective quantities and sources; verify existing net connectivity/ERC metadata unchanged. Use fabricated temporary fixtures; preserve original sources and native formatting where existing writers can patch. Capture build/version, commands and pass/fail evidence. Unsupported native behavior must surface diagnostic, not pretend success.

**KT-EM-3.3** Test unchanged behavior when no EM properties or older files are read, arbitrary property round trips, copy/replace/export with pinned model, live revision conflict and cancelled write, all raw and typed round trips. Shared model golden fixture consumed by router and app must produce identical resolved values and diagnostics. Implement applicable tests and update existing specs/index in implementation PR. No change to routing algorithm in this library.

## KT-EM-4 What KiCad 11.0.0-rc1 does

Found on 2026-12-31 with the image `kicad/kicad:11.0.0-rc1` (release build of Dec 18 2026 23:51:26, Debian 13; `kicad-cli version` prints
`11.0.0`), which writes schematics and symbol libraries of version 20261130. The commands were `kicad-cli sch upgrade --force`,
`kicad-cli sym upgrade --force`, `kicad-cli sch erc`, `kicad-cli sch export netlist`, and `kicad-cli api-server --socket <socket> <file>` with
`GetItems`, `GetItemsById`, `UpdateItems`, `PlaceSymbolFromLibrary` and `SaveDocument`. The tests `electrical_properties` and
`electrical_properties_in_files` in `tests/live.rs` repeat what this library relies on. The editor with a window was not tried.

- **4.1** `(custom_property "key" "value")` stays through open and save on local, global and hierarchical labels, directives (`netclass_flag`), placed
  symbols, sheets, sheet pins, wires, and pins of library symbols, in a library and in `lib_symbols`. KiCad writes them sorted by key, after the
  `uuid` and the fields; on a library pin after `alternate`, on a placed symbol before `instances`.
- **4.2** A library symbol itself has none. KiCad refuses the whole file when one is there or on a unit of it: "Failed to load schematic", "Unable
  to load library". Its API has no place for them either. So there are no defaults for a whole symbol, only for its pins.
- **4.3** A placed pin has no properties of its own. At load KiCad gives it those of the pin in the library symbol that the part uses, and drops others without
  a word. A part whose pin differs uses a library symbol of its own in the schematic: `BUF2_1` in `lib_symbols`, `(lib_name "BUF2_1")`
  beside an unchanged `lib_id`. A file in this form is kept, also the unused first symbol.
- **4.4** The text is escaped as other texts are: `\"`, `\\`, `\n`, `\r`. A tab stays. `{slash}`, `${VAR}`, `~`, blanks at the ends and an empty value stay as they are.
  Of two with one key the last stays.
- **4.5** KiCad's list of file versions has custom properties from 20260830 and those of pins and sheet pins from 20261106. rc1 also takes them in files of older
  versions, back to 20211123, and refuses files of versions after its own.
- **4.6** Placing a symbol copies the properties of its library pins into the schematic. A copy there does not follow the library, and the rule
  check does not tell when only these properties differ. A netlist does not have them.
- **4.7** Through the API, labels, directives and symbols take `custom_properties`, and pins take them in the `definition` of their symbol. When another symbol on the
  sheet uses the same library symbol, KiCad makes the copy of 4.3. When none does, it changes the one that is there, and the value then reads as the
  library's. A pin alone cannot be read or changed ("SCH_PIN_T is not supported"), and pins of sheets come without properties. An item is changed through its own
  sheet only; through the root sheet it "does not exist".
- **4.8** After any `UpdateItems` of a symbol with its `definition`, also one that changes nothing, the rule check warns of `lib_symbol_mismatch` for it, and the pins of its
  other units get new ids. An `UpdateItems` of a second unit of the same part can crash KiCad (KT-LIVE-4.4), in the same step or a later one, also
  when nothing is changed. For a part with a copy as in 4.3 the `definition` comes without the library, which is lost when it is sent back so. Without
  its `definition` a symbol keeps its library and gets no warning; only a change of pin properties needs it (KT-LIVE-4.4). The change of a file has none of
  these effects.

## KT-EM-5 What this library does

- **5.1** Reading gives `SchSymbol::custom`, `Pin::custom`, `NetLabel::custom` and `NetLabel::uid`, with every key as written. `library` has the properties of the library pin,
  `own` those that the part has instead (KT-SCH-4.8). Properties of a placed pin that KiCad would drop (4.3) are read and give
  `kicad.sch.pin-properties-dropped`.
- **5.2** Files are changed as in KT-EDIT-6, the open schematic as in KT-OPS-3.7, and agents have the tools of KT-TOOLS-4.14 and 4.15. All use `Value`, `Meta` and
  `resolve` of `ecad_model::electrical` and have no rules of their own.
- **5.3** Properties of a library symbol itself are read where a file has them and never written: `fault` of the change, and a loss that
  `write::symbol` reports.
- **5.4** Values of whole nets are not joined here: buses, repeated sheets, variants, pads without a pin and conflicting labels belong to `ecad-project`.
  Whether a library has other values than its copy in the schematic is not reported.
