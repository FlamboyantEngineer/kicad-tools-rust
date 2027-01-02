# S-expressions and file versions

## KT-SEXPR-1 Text

- **1.1** A file is one list `( … )` of lists, bare atoms and strings in double quotes. `sexpr::parse`
  returns the first expression of the text and ignores what follows its closing parenthesis. The file readers report
  text there, other than blanks and comments, with `kicad.pcb.trailing-text` or `kicad.sch.trailing-text`.
- **1.2** A UTF-8 byte order mark at the start is skipped. Error offsets still count from the first byte
  of the text.
- **1.3** Items are separated by ASCII whitespace. An atom also ends at `(`, `)` and `"`.
- **1.4** A `#` that is the first non-blank character of a line comments out the rest of that line. Any
  other `#` belongs to its atom.
- **1.5** In strings `\n`, `\t`, `\r`, `\\` and `\"` are escapes. A backslash before any other character
  is kept together with that character.
- **1.6** Atoms and strings without escapes borrow from the text.
- **1.7** KiCad 9.0 wrote `(teardrops … (curved_edges no)filter_ratio 0.9) … )` without the `(` before `filter_ratio`, in
  boards and footprints, and KiCad reads it. There the word opens a list. Its byte range starts at the word.
- **1.8** The marks of an unresolved Git conflict (`<<<<<<<`, `=======` and `>>>>>>>`, each at the start of a line and outside a
  string) give the error `kicad.file.merge-conflict`. `sexpr::merge_conflict` finds them. A syntax error of such a file names the
  conflict and its place. Quoted marks and quotes in comment lines do not hide a later conflict.
  The offset includes any byte order mark.

## KT-SEXPR-2 Values

- **2.1** A number is read from an atom or a string. `nan`, infinities and numbers that overflow are not
  numbers: the item counts as missing.
- **2.2** A flag `x` is set by a bare `x`, `(x)`, or `(x v)` for any `v` other than `no` and `false`.
- **2.3** A lookup by keyword takes the first child of that name unless a requirement says otherwise.

## KT-SEXPR-3 Errors

- **3.1** `ParseError` carries a byte offset and a message. Causes: empty input, unexpected end of input,
  unbalanced `)`, an unterminated string (offset of its opening quote), and lists nested deeper than
  1,000 (`MAX_DEPTH`).

## KT-SEXPR-4 Root keyword and version

- **4.1** `read_any` chooses the reader by the root keyword, never by the file name: `kicad_pcb`,
  `footprint` or `module`, `kicad_footprint_lib`, `kicad_sch`, `kicad_symbol_lib`. Any other gives
  `Error::NotKicad`, whose `expected` lists the keywords.
- **4.2** `read_any` does not follow the child sheets of a schematic.
- **4.3** The readers accept every version. Rules that changed are chosen by the version in the file. A
  file without a readable version gets the newest rules.
- **4.4** `Design::source` keeps the version and the generator as written.
