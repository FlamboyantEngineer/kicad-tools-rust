//! Symbol libraries changed as a whole.

use ecad_model::schematic::{Pin, SchSymbol};
use kicad_tools::library::{LibraryError, put_symbol, remove_symbol, symbol_names};
use kicad_tools::read_symbol_library;

fn named(name: &str) -> SchSymbol {
    SchSymbol {
        lib_id: name.into(),
        unit: 1,
        pins: vec![Pin {
            number: "1".into(),
            show_name: true,
            ..Pin::default()
        }],
        ..SchSymbol::default()
    }
}

#[test]
fn a_library_without_a_version_has_the_newest_rules() {
    for text in ["(kicad_symbol_lib)", "(kicad_symbol_lib (version x))"] {
        let new = put_symbol(Some(text), &named("A"), false).unwrap().text;
        let read = read_symbol_library("", &new).unwrap();
        assert_eq!(read.symbols[0].pins[0].name, "", "{new}");
    }
}

#[test]
fn a_symbol_defined_twice_goes_as_a_whole() {
    let text = "(kicad_symbol_lib (version 20241209)\n  (symbol \"D\" (property \"Value\" \"a\"))\n  (symbol \"E\")\n  (symbol \"D\" (extends \"D\")))";
    let new = remove_symbol(text, "D").unwrap();
    assert_eq!(symbol_names(&new).unwrap(), ["E"]);
}

#[test]
fn a_symbol_added_or_replaced_keeps_the_line_ends() {
    let text = "(kicad_symbol_lib (version 20241209)\r\n)\r\n";
    let one = put_symbol(Some(text), &named("A"), false).unwrap().text;
    let two = put_symbol(Some(&one), &named("A"), true).unwrap().text;
    for new in [one, two] {
        assert_eq!(
            new.matches('\n').count(),
            new.matches("\r\n").count(),
            "{new:?}"
        );
    }
}

#[test]
fn an_angle_that_is_not_finite_is_refused() {
    let mut s = named("A");
    s.pins[0].direction = f64::NAN;
    let result = put_symbol(None, &s, false);
    assert!(
        matches!(result, Err(LibraryError::Unsupported(_))),
        "{result:?}"
    );
}
