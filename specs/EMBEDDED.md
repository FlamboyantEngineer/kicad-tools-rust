# Embedded files

## KT-EMBED-1 Reading

- **1.1** Models with the path `kicad-embed://<name>` are taken from `embedded_files` records of type `model`. Fonts,
  worksheets, datasheets and other records are not read.
- **1.2** On a board, the board's own store comes first, then the footprint's, then that of another footprint when the
  name stands for the same data everywhere. In a footprint file, the footprint's store comes before the library's.
  `models::ModelFiles` returns the corresponding file record without decoding the data. The first model record
  with data for a name wins in each store. Sharing data keeps each local record's own metadata.
- **1.3** The data is base64 between `|` bars or in quotes, holding one Zstandard frame. The frame must state its size, use no
  dictionary, and have nothing after it. The checksum KiCad writes is not checked.
- **1.4** Limits: 32 MiB per file and window, and 128 MiB in all. A file used by many footprints is decoded once and
  shared. A damaged file counts with the size it states, and a block that expands past the format's 128 KiB is damage.
- **1.5** Hidden models and models of an unknown format are not decoded.
- **1.6** A record that is missing, damaged or over a limit leaves the model's path as it is and gives
  `kicad.pcb.embedded-model`, once for each name.

- **1.7** The models for analysis (KT-EMBED-3) have a limit of 128 MiB of their own, so that they never take the place of a model
  to show. When a file exceeds the remaining space for one use, the reader can still load it for the other.
- **1.8** With `ReadOptions::without_embedded_models` nothing is decoded: every model keeps its path, and nothing is reported.

## KT-EMBED-2 Writing

- **2.1** Unless `FootprintOptions::embed_models` is off, the data of embedded models is written into the footprint as one
  Zstandard frame that states its size, in base64 lines of 76 characters.
- **2.2** The checksum is MurmurHash3 (x64, 128 bits, seed `0xABBA2345`) in upper-case hexadecimal.
- **2.3** STEP and VRML text is filled up with line ends to a multiple of 16 bytes, because KiCad 9 and later versions hash
  an incomplete last block differently, and KiCad drops a file whose checksum is not its own.
- **2.4** Two models of one name with different data get different names (`name_2.step`). A compression suffix stays with
  the format extension when adding a number or an analysis marker, as in `name_2.analysis.stp.gz`.
- **2.5** Data that cannot be compressed gives `WriteError::Model`.
- **2.6** A name without the extension of the model's format gets it, and a model without data is not stored but reported.

## KT-EMBED-3 Models for analysis

A footprint can carry a detailed model for analysis beside the simplified one that KiCad shows. KiCad keeps the file in the
footprint and in a board, lists it under Embedded Files, and does not draw it. Checked
with KiCad 9.0.8: saving a library and a board twice kept both files, and the STEP export of the board had the simplified one alone.

- **3.1** A stored file of type `model` whose name is `<part>.analysis.<extension>`, such as `SOIC-8.analysis.step`, is a model for
  analysis (`Component::analysis_models`) when no `(model …)` of the footprint names it. `Component::models` holds the others.
  A user can add one in KiCad's Embedded Files by that name. When an attached file already has the name,
  the writer chooses a distinct name for the analysis file even if the two files have identical bytes.
- **3.2** On a board, the footprint's own table names the file and the board's store has its data.
- **3.3** It sits where the first model for rendering sits, or where the footprint property `Analysis model placement` says:
  `offset x y z rotate x y z scale x y z`, with the numbers of a `(model …)`. A part that is left out keeps the value of the first
  model for rendering. A text that is not understood gives `kicad.pcb.embedded-model` once for the footprint
  and leaves the entire inherited placement intact.
- **3.4** The writer stores the models for analysis with or without `embed_models`, without a `(model …)`, and adds `.analysis` to a
  name that lacks it. The property is written when the first stored model for analysis is not where the reader
  would put it. Only models actually written to the file count toward this placement.
- **3.5** A model for analysis without data, one that is a generated body, and a place other than that of the first one are
  reported as left out.

## KT-EMBED-4 Models as files

- **4.1** `models::unpack_models` gives a board or footprint with paths of files in place of its visible embedded models, and what each
  file has to hold. The caller names the folder and writes the files. The names are numbered, so that none of the design is used as a
  path. Parts with the same model share its file. A model that is hidden, missing or damaged keeps its path,
  even when a visible model names the same file. A compound extension stays intact, as in `model-0.stp.gz`. All other text stays.
