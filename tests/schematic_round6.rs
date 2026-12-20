//! Round-6 review fixes of the schematic and symbol reader (KS6-1 … KS6-7).

use ecad_model::schematic::Sheet;

fn read_one(text: &str) -> (Sheet, Vec<ecad_model::Diagnostic>) {
    let design = kicad_tools::read_any("one.kicad_sch", text).expect("readable");
    let mut schematic = design.schematic.expect("schematic");
    (schematic.sheets.remove(0), design.diagnostics)
}

fn sheet_v(version: u32, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"ROOT\") (paper \"A4\")\n(lib_symbols {lib})\n{body})"
    )
}

const PAIR: &str = r#"(symbol "L:Pair"
      (symbol "Pair_1_1" (pin input line (at 0 0 0) (number "1")))
      (symbol "Pair_2_1" (pin output line (at 1 0 0) (number "2"))))"#;

/// KS6-6: a sheet path listed twice takes its last entry for both reference and unit, as
/// KiCad's `AddHierarchicalReference` replaces the earlier instance.
#[test]
fn a_repeated_instance_path_uses_its_last_entry() {
    let body = r#"(symbol (lib_id "L:Pair") (unit 1) (uuid "S1") (property "Reference" "U?")
        (instances (project "demo"
          (path "/ROOT" (reference "R1") (unit 1))
          (path "/ROOT" (reference "R9") (unit 2)))))
      (symbol (lib_id "L:Pair") (unit 1) (uuid "S2") (property "Reference" "U?")
        (instances (project "demo"
          (path "/ROOT" (reference "R2") (unit 2))
          (path "/ROOT" (reference "R3") (unit 1)))))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, PAIR, body));
    let sym = &sheet.symbols[0];
    assert_eq!(sym.designator_in("/"), "R9");
    assert_eq!(sym.designator, "R9");
    assert_eq!(sym.unit_in("/"), 2);
    let sym = &sheet.symbols[1];
    assert_eq!(sym.designator_in("/"), "R3");
    assert_eq!(sym.unit_in("/"), 1);
}

/// KS6-1: KiCad 10 keeps bus aliases in the project file; when it has them they reach every
/// sheet and replace stale sheet-level ones. Without them the sheet-level ones stay.
#[test]
fn project_bus_aliases_reach_every_sheet() {
    use std::collections::{BTreeMap, HashMap};
    let root = r#"(kicad_sch (version 20250114) (generator "eeschema") (uuid "ROOT") (paper "A4")
  (lib_symbols)
  (bus_alias "DATA" (members "X0" "X1"))
  (label "{DATA}" (at 10 10 0))
  (sheet (at 150 30) (size 20 10) (uuid "CHILD")
    (property "Sheetname" "child" (at 150 29 0))
    (property "Sheetfile" "child.kicad_sch" (at 150 41 0))))"#;
    let child = r#"(kicad_sch (version 20250114) (generator "eeschema") (uuid "C") (paper "A4")
  (lib_symbols)
  (label "{DATA}" (at 10 10 0)))"#;
    let with_aliases =
        r#"{"schematic": {"bus_aliases": {"DATA": [" D0 ", "D1", "", 5], " ": ["Z"], "BAD": 1}}}"#;
    let read = |project: &str| {
        let files = HashMap::from([
            ("demo.kicad_pro", project.to_owned()),
            ("demo.kicad_sch", root.to_owned()),
            ("child.kicad_sch", child.to_owned()),
        ]);
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned())
            .expect("readable")
            .schematic
            .expect("schematic")
    };
    let schematic = read(with_aliases);
    assert_eq!(schematic.sheets.len(), 2);
    let expected = BTreeMap::from([("DATA".to_owned(), vec!["D0".to_owned(), "D1".to_owned()])]);
    for sheet in &schematic.sheets {
        assert_eq!(sheet.bus_aliases, expected);
    }
    // A KiCad 9 project has none: the sheet keeps its own.
    let schematic = read("{}");
    let old = BTreeMap::from([("DATA".to_owned(), vec!["X0".to_owned(), "X1".to_owned()])]);
    assert_eq!(schematic.sheets[0].bus_aliases, old);
    assert!(
        schematic.sheets[1].bus_aliases.is_empty(),
        "{:?}",
        schematic.sheets[1].bus_aliases
    );
}
