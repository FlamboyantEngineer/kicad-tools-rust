//! Single items of libraries, read and changed without reading the rest again.

use std::path::{Path, PathBuf};

use ecad_model::schematic::SchSymbol;
use kicad_tools::library::{self, LibraryError, read_symbol, update_footprint, update_symbol};
use kicad_tools::{read_footprint, read_symbol_library};

/// The sample files with this ending.
fn samples(extension: &str) -> Vec<PathBuf> {
    fn collect(folder: &Path, extension: &str, out: &mut Vec<PathBuf>) {
        for entry in folder.read_dir().unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, extension, out);
            } else if path.extension().is_some_and(|e| e == extension) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    for folder in ["docs/samples", "tests"] {
        collect(Path::new(folder), extension, &mut out);
    }
    assert_ne!(out, [""; 0].map(PathBuf::from));
    out
}

/// KT-TABLE-2.7
#[test]
fn one_symbol_is_what_the_whole_library_has() {
    for path in samples("kicad_sym") {
        let text = std::fs::read_to_string(&path).unwrap();
        for symbol in read_symbol_library("", &text).unwrap().symbols {
            assert_eq!(read_symbol(&text, &symbol.lib_id).unwrap().item, symbol);
            let mut after = symbol.clone();
            after.properties.insert("Added".into(), "yes".into());
            let changed = update_symbol(&text, &symbol.lib_id, &after).unwrap();
            let all = read_symbol_library("", &changed.text).unwrap().symbols;
            let whole = all.into_iter().find(|s| s.lib_id == symbol.lib_id);
            assert_eq!(whole.unwrap(), changed.item);
            assert_eq!(changed.item.properties["Added"], "yes");
        }
    }
}

/// KT-TABLE-2.7
#[test]
fn a_derived_symbol_brings_its_parents_and_the_last_definition_counts() {
    let pin = |x: u32| {
        format!(
            r#"(symbol "A_1_1" (pin input line (at {x} 0 0) (length 1) (name "P{x}") (number "1")))"#
        )
    };
    let text = format!(
        r#"(kicad_symbol_lib (version 20241209)
            (symbol "A" (property "Value" "old") {}) (symbol "A" (property "Value" "new") {})
            (symbol "Other" (property "Value" "o"))
            (symbol "B" (extends "A")) (symbol "C" (extends "B"))
            (symbol "X" (extends "Y")) (symbol "Y" (extends "X")) (symbol "Z" (extends "Gone")))"#,
        pin(1),
        pin(2)
    );
    for symbol in read_symbol_library("", &text).unwrap().symbols {
        assert_eq!(read_symbol(&text, &symbol.lib_id).unwrap().item, symbol);
    }
    assert_eq!(read_symbol(&text, "C").unwrap().item.pins[0].name, "P2");
    assert_eq!(
        read_symbol(&text, "D"),
        Err(LibraryError::Missing("D".into()))
    );
    assert!(matches!(
        read_symbol("(kicad_pcb)", "A"),
        Err(LibraryError::WrongFile { .. })
    ));
}

/// KT-TABLE-2.7
#[test]
fn a_changed_footprint_is_what_its_file_has() {
    for path in samples("kicad_mod") {
        let text = std::fs::read_to_string(&path).unwrap();
        let Some(board) = read_footprint("", &text).unwrap().footprints.pop() else {
            continue;
        };
        let mut after = board.clone();
        after.components[0].footprint = "Renamed".into();
        for pad in &mut after.pads {
            pad.position.x += 10_000;
        }
        // Copies of one position in the model would no longer agree.
        if after.pads.iter().any(|p| p.drill.is_some()) {
            after.pads.clone_from(&board.pads);
        }
        let changed = update_footprint(&text, &after).unwrap();
        let whole = read_footprint("", &changed.text).unwrap().footprints.pop();
        assert_eq!(whole.unwrap(), changed.item);
        assert_eq!(changed.item.components[0].footprint, "Renamed");
    }
}

/// KT-SYMBOL-1.7: a library of KiCad 6 spells a slash in a name as `{slash}`, a sheet as it is.
#[test]
fn a_slash_in_a_name_is_found_in_either_spelling() {
    let text = r#"(kicad_symbol_lib (version 20231120) (generator "x")
  (symbol "A{slash}B" (property "Reference" "U" (at 0 0 0)) (property "Value" "A{slash}B" (at 0 0 0))
    (symbol "A{slash}B_1_1" (pin input line (at 0 0 0) (length 2) (name "IN") (number "1"))))
  (symbol "C" (extends "A{slash}B") (property "Reference" "U" (at 0 0 0)) (property "Value" "C" (at 0 0 0)))
)
"#;
    assert_eq!(library::symbol_names(text).unwrap(), ["A/B", "C"]);
    let all = read_symbol_library("x.kicad_sym", text).unwrap();
    let pins = |s: &SchSymbol| (s.lib_id.clone(), s.pins.len());
    let symbols: Vec<_> = all.symbols.iter().map(pins).collect();
    assert_eq!(symbols, [("A/B".to_owned(), 1), ("C".to_owned(), 1)]);
    assert_eq!(all.diagnostics, []);
    for name in ["A/B", "A{slash}B"] {
        let own = read_symbol(text, name).unwrap().item;
        assert_eq!(pins(&own), ("A/B".to_owned(), 1));
        assert!(library::symbol_text(text, name).unwrap().contains("IN"));
        let mut changed = own;
        "Buffer".clone_into(&mut changed.value);
        let new = update_symbol(text, name, &changed).unwrap();
        assert!(new.text.contains(r#"(symbol "A{slash}B" "#), "{}", new.text);
        assert_eq!(new.item.value, "Buffer");
        let renamed = library::rename_symbol(text, name, "D").unwrap();
        assert!(renamed.contains(r#"(extends "D")"#), "{renamed}");
        assert_eq!(read_symbol(&renamed, "C").unwrap().item.pins.len(), 1);
        assert!(library::remove_symbol(text, name).is_err(), "C needs it");
    }
}

/// KT-WSYM-5.11
#[test]
fn symbols_derived_from_a_changed_one_are_named() {
    let library = |pin: &str| {
        format!(
            r#"(kicad_symbol_lib (version 20241209)
  (symbol "A{{slash}}B" (property "Value" "v") (symbol "A{{slash}}B_1_1" (pin input line (at 0 0 0) (length 1) (name "{pin}") (number "1"))))
  (symbol "C" (extends "A{{slash}}B")) (symbol "D" (extends "C"))
  (symbol "Other" (property "Value" "o")) (symbol "E" (extends "Other")))"#
        )
    };
    let changed = |to: &str| library::changed_descendants(&library("IN"), &library(to), "A/B");
    assert_eq!(changed("EN").unwrap(), ["C", "D"]);
    assert_eq!(changed("IN").unwrap(), [""; 0]);
}
