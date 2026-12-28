# Library tables

## KT-TABLE-1 Tables

- **1.1** `LibraryKind::Symbol` is the table `sym-lib-table` with the root `sym_lib_table`; `LibraryKind::Footprint` is `fp-lib-table` with
  `fp_lib_table`. Another root gives `LibraryError::WrongFile`.
- **1.2** `table_rows` gives each `lib`, in file order, with its type, options, description and the flags `disabled` and `hidden`. Variables
  such as `${KIPRJMOD}` stay as written.
- **1.3** `put_table_row` adds a row before the closing parenthesis. The rest of the
  table stays.
- **1.4** A nickname that is listed gives `None`, also when its URI differs. Nothing is changed.
- **1.5** Without a text a new table of version 7 is made.
- **1.6** The functions work on text. Reading and writing the files, and the global table, is up to the caller.
- **1.7** `change_table_row` changes what differs in a row, such as its nickname, URI or the flag `disabled`, or takes it out with its line. The
  rest of the row and of the table stays.

## KT-TABLE-2 Libraries

- **2.1** `symbol_names` lists the symbols of a `.kicad_sym` in file order, derived ones included.
- **2.2** A footprint library is a folder `<name>.pretty` with one `.kicad_mod` per footprint. Save the text of `write::footprint` there as
  `<footprint name>.kicad_mod`. A footprint that `update_footprint` renames has to move to a file of its new name.
- **2.3** `remove_symbol` takes a symbol out with its line and leaves the rest of the file. It refuses a name that is not there
  (`LibraryError::Missing`) and a symbol that another one is derived from (`Unsupported`). Of several symbols of one name it takes the
  last, which is the one the reader uses.
- **2.4** `update_symbol` with a new `lib_id` renames a symbol, its units, and the `extends` of symbols derived from it. A name that is taken
  gives `LibraryError::Exists`, an empty one `NoName`. The Value field and the places that use the symbol keep the old name.
- **2.5** Changes inside a symbol follow [WRITE-SYMBOL.md](WRITE-SYMBOL.md) (KT-WSYM-5), inside a footprint
  [WRITE-FOOTPRINT.md](WRITE-FOOTPRINT.md) (KT-WFOOT-7).
- **2.6** `copy_symbol` puts a symbol into another library, or the same one under another name. The library has to have the symbol it is
  derived from, and must not be of an older format: `LibraryError::MissingParent` and `Unsupported`; a library without a version counts as the newest, as for the reader. `rename_symbol` and `rename_footprint` change the name, and the Value field when it
  repeats the name. Earlier symbols of the name, which the reader hides, go.

- **2.7** `read_symbol` gives one symbol as the whole library would, reading only it and those it is derived from, together with what the reader
  says about them, with the lines of the library. Adding and changing
  a symbol or footprint return `Changed`: the text of the file, the item as that text reads, and what it does not hold.
- **2.8** `check_name` refuses a blank name, and one with a control character or one of `/ \ : * ? " < > |`, which a file name cannot have, with `LibraryError::BadName`.
  `safe_name` puts `_` in their place.
- **2.9** `symbol_text` gives the text of one symbol and of those it is derived from. It is the same as long as nobody changes them, whatever
  happens to the other symbols and whether the reader sees the change or not.

## KT-TABLE-3 Uses

- **3.1** `links` lists the library ids in a sheet, board or symbol library: the symbols placed, the copies of symbols a sheet
  keeps, footprint fields, and the footprints on a board (`module` up to KiCad 5).
- **3.2** `relink` changes them by a function from the old id to the new one and leaves the rest of the text. A sheet's copy of a symbol
  gets the new name in its units and its Value too, so that KiCad's check finds no mismatch.

## KT-TABLE-4 Listing a library in a project

- **4.1** `list_library` finds the row of a library by its place: with `${KIPRJMOD}` or `$(KIPRJMOD)`, another variable the caller knows, `/` or
  `\`, or a full path when the caller says where its folder is. A row that differs in letter case alone counts when none fits to the letter.
  A disabled row, which KiCad does not load, counts when no other row has the library, and `Listed::disabled` says so.
- **4.2** A library without a row gets one, under the name of its file, or that with `_2`, `_3` and so on when the nickname is taken. Rows with
  a variable that is not known are named in `unclear` when the library's path ends in what follows the variable: they may be the library.
- **4.3** `library_uri` writes the place from the project's folder with `${KIPRJMOD}`, so that both can move together. A full path stays when it is more
  than two folders up, or shares nothing with the project but the root, the drive or the network share.

## KT-TABLE-5 Footprint folders

- **5.1** `read_footprint_folder` reads the `.kicad_mod` files of a `.pretty` folder as one library. Each footprint has the name of its file. A
  file that does not read gives the error `kicad.lib.unreadable-footprint`, and the others are read.
- **5.2** `FootprintFolder` tells which files a change writes and deletes. A name is found to the letter first, then in another case. The new file comes
  before the deletion of the old one; where they differ in case alone, which can be one file, the deletion comes first.
- **5.3** A name that another footprint has, in any case, gives `Exists`; one that `check_name` refuses is refused.
- **5.4** `footprint_summary` gives the name, the description and the number of contacts of a footprint file as the reader does, without
  decoding the files embedded in it.

## KT-TABLE-6 Taking items out of a design

- **6.1** `extract_symbol` gives a symbol as the sheet keeps it, also one that was changed there and has a `lib_name` of its own. A part is
  found by its reference, its id, or the library id; the last also finds a symbol that is kept and not placed. With `project`, the
  references of a sheet for other projects do not count, even if only other projects are listed. Without any named project the
  reference property also counts. A selection matching different library ids or different sheet copies is `Unsupported`.
  This includes a short name shared by two libraries, even when only one of the two symbols is placed. Repeated placements
  of the same symbol or footprint still select the first placement. In symbol IDs `{slash}` matches `/`.
  The export name keeps the original spelling unless a new name is supplied. A literal `/` in it is refused.
- **6.2** Without `keep_fields` the fields are those of the library symbol. With it, the value, the part number and the other fields of the
  placed part come along. Their values follow the sheet's escaping and version rules. A private field is
  copied under its own name. The reference stays the prefix.
- **6.3** The new library states the newest version of the symbol library format that is not after that of the sheet. `replace_symbol` puts
  it in the place of a symbol of its name, and leaves the rest of the library. `put_extracted_symbol` does either, and keeps the format of
  an older library: the symbol is written in it by [WRITE-SYMBOL.md](WRITE-SYMBOL.md), and `diagnostics` tell what does not fit, such as
  embedded files, further body styles and alternate pin functions.
- **6.4** `extract_footprint` gives a footprint at the origin and not turned, with its pads, texts, dimensions and zones. Zones are moved
  where the board has them in its own frame, before version 20260616. The reference becomes `REF**` and the value the name. Nets, ids,
  sheets, the lock and "do not populate" go. The other fields go too and are named in `diagnostics`, unless `keep_fields` is set.
- **6.5** One on the bottom is turned over from top to bottom, as KiCad does, with its layers, inner ones too; 3D models stay. A
  reference image is left out with a note. A table, or a pad with a shape for each layer, is `Unsupported` there.
- **6.6** Files that the item names and the design holds, such as 3D models, come along. `diagnostics` name those that the design does not hold,
  and 3D models that are named from the project's folder. The root sheet has the files of all sheets: give it as `root_sheet`.
- **6.7** `FootprintFolder::put_text` tells which files a footprint's text changes in a `.pretty` folder.
- **6.8** `SheetParts` and `BoardParts` read a design once to take many items out of it. Each item is the one the functions above give.
- **6.9** The new file names `ExtractOptions::generator` as the program that wrote it, else this crate.
- **6.10** A dimension that measures along an axis of the board becomes one between two points when the footprint was at an angle other
  than a quarter turn. Its value and the place of its line stay, and a diagnostic tells.
