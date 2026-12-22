# Embedded files

## KT-EMBED-1 Reading

- **1.1** Models with the path `kicad-embed://<name>` are taken from `embedded_files` records of type `model`. Fonts,
  worksheets, datasheets and other records are not read.
- **1.2** On a board, the board's own store comes first, then the footprint's, then that of another footprint when the
  name stands for the same data everywhere. In a footprint file, the footprint's store comes before the library's.
- **1.3** The data is base64 between `|` bars or in quotes, holding one Zstandard frame. The frame must state its size, use no
  dictionary, and have nothing after it. The checksum KiCad writes is not checked.
- **1.4** Limits: 32 MiB per file and window, and 128 MiB in all. A file used by many footprints is decoded once and
  shared. A damaged file counts with the size it states, and a block that expands past the format's 128 KiB is damage.
- **1.5** Hidden models and models of an unknown format are not decoded.
- **1.6** A record that is missing, damaged or over a limit leaves the model's path as it is and gives
  `kicad.pcb.embedded-model`, once for each name.

## KT-EMBED-2 Writing

- **2.1** With `FootprintOptions::embed_models`, the data of embedded models is written into the footprint as one
  Zstandard frame that states its size, in base64 lines of 76 characters.
- **2.2** The checksum is MurmurHash3 (x64, 128 bits, seed `0xABBA2345`) in upper-case hexadecimal.
- **2.3** STEP text is filled up with line ends to a multiple of 16 bytes, because KiCad 9 and later versions hash an
  incomplete last block differently.
- **2.4** Two models of one name with different data get different names (`name_2.step`).
- **2.5** Data that cannot be compressed gives `WriteError::Model`.
- **2.6** A name without the extension of the model's format gets it, and a model without data is not stored but reported.
