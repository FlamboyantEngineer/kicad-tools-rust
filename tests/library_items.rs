//! Single items of libraries, read and changed without reading the rest again.

use std::path::{Path, PathBuf};

use kicad_tools::library::{
    LibraryError, read_symbol, update_footprint, update_footprint_item, update_symbol,
    update_symbol_item,
};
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
            assert_eq!(read_symbol(&text, &symbol.lib_id).unwrap(), symbol);
            let mut after = symbol.clone();
            after.properties.insert("Added".into(), "yes".into());
            let changed = update_symbol_item(&text, &symbol.lib_id, &after).unwrap();
            assert_eq!(
                update_symbol(&text, &symbol.lib_id, &after).unwrap(),
                changed.text
            );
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
        assert_eq!(read_symbol(&text, &symbol.lib_id).unwrap(), symbol);
    }
    assert_eq!(read_symbol(&text, "C").unwrap().pins[0].name, "P2");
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
        let changed = update_footprint_item(&text, &after).unwrap();
        assert_eq!(update_footprint(&text, &after).unwrap(), changed.text);
        let whole = read_footprint("", &changed.text).unwrap().footprints.pop();
        assert_eq!(whole.unwrap(), changed.item);
        assert_eq!(changed.item.components[0].footprint, "Renamed");
    }
}
