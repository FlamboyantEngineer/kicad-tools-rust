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
