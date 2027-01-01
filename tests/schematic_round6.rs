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
/// KiCad replaces the earlier instance.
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

const RESISTOR_LIB: &str = r#"(symbol "Device:R"
      (property "Reference" "R" (at 2 0 90))
      (symbol "R_0_1" (rectangle (start -1 -2.5) (end 1 2.5)))
      (symbol "R_1_1" (pin passive line (at 0 3.81 270) (length 1.27) (number "1"))))"#;

fn placed(uid: &str, reference: &str, x: f64, y: f64) -> String {
    format!(
        r#"(symbol (lib_id "Device:R") (at {x} {y} 0) (unit 1) (uuid "{uid}")
        (property "Reference" "{reference}" (at {x} {y} 0)))
      "#
    )
}

/// KS6-2: a rule area's `dnp`, `in_bom no`, `on_board no` and `exclude_from_sim` reach the symbols and sheets
/// that meet it, and through a sheet every symbol below; items outside keep their own flags.
#[test]
fn rule_area_flags_reach_the_symbols_inside() {
    use std::collections::HashMap;
    let body = format!(
        r#"(rule_area (dnp yes) (in_bom no) (exclude_from_sim yes)
        (polyline (pts (xy 0 0) (xy 50 0) (xy 50 50) (xy 0 50))
          (stroke (width 0) (type dash)) (fill (type none))))
      (rule_area (on_board no)
        (polyline (pts (xy 100 100) (xy 120 100) (xy 120 120))
          (stroke (width 0) (type dash)) (fill (type none))))
      {inside}{outside}{edge}
      (sheet (at 20 20) (size 10 10) (uuid "CHILD")
        (property "Sheetname" "child" (at 20 19 0))
        (property "Sheetfile" "child.kicad_sch" (at 20 31 0)))
      (sheet (at 60 60) (size 10 10) (uuid "OTHER")
        (property "Sheetname" "other" (at 60 59 0))
        (property "Sheetfile" "other.kicad_sch" (at 60 71 0)))"#,
        inside = placed("S1", "R1", 10.0, 10.0),
        outside = placed("S2", "R2", 200.0, 200.0),
        // The body reaches 0.5 mm into the area: it counts.
        edge = placed("S3", "R3", 50.5, 25.0),
    );
    let root = sheet_v(20_250_610, RESISTOR_LIB, &body);
    let child = sheet_v(20_250_610, RESISTOR_LIB, &placed("C1", "R10", 10.0, 10.0));
    let other = sheet_v(20_250_610, RESISTOR_LIB, &placed("O1", "R20", 10.0, 10.0));
    let files = HashMap::from([
        ("root.kicad_sch", root),
        ("child.kicad_sch", child),
        ("other.kicad_sch", other),
    ]);
    let design =
        kicad_tools::read_schematic_with("root.kicad_sch", &files["root.kicad_sch"], |p| {
            files.get(p).cloned()
        })
        .expect("readable");
    let schematic = design.schematic.expect("schematic");
    let find = |reference: &str| {
        schematic
            .sheets
            .iter()
            .flat_map(|s| &s.symbols)
            .find(|s| s.designator == reference)
            .unwrap_or_else(|| panic!("{reference}"))
    };
    let flags = |reference: &str| {
        let s = find(reference);
        [
            s.do_not_populate,
            s.exclude_from_bom,
            s.exclude_from_board,
            s.exclude_from_simulation,
        ]
    };
    assert_eq!(flags("R1"), [true, true, false, true]);
    assert_eq!(flags("R3"), [true, true, false, true]);
    assert_eq!(flags("R10"), [true, true, false, true]);
    assert_eq!(flags("R2"), [false; 4]);
    assert_eq!(flags("R20"), [false; 4]);
}

/// The per-file budget of `MAX_EXPANDED_ITEMS` in the reader, with room for the pins that
/// are always kept.
const EXPANSION_BUDGET: usize = 1 << 19;

fn expansion_notes(diagnostics: &[ecad_model::Diagnostic]) -> usize {
    diagnostics
        .iter()
        .filter(|d| d.message.contains("over the file's budget"))
        .count()
}

/// KS6-3: stacked pin numbers expand within one budget for the whole file; past it a stacked
/// pin stays one pin, with one note.
#[test]
fn stacked_pin_expansion_stops_at_the_file_budget() {
    use std::fmt::Write;
    let mut lib = String::from(r#"(symbol "L:Wide" (symbol "Wide_1_1""#);
    for i in 0..100 {
        write!(
            lib,
            r#" (pin passive line (at 0 {i} 0) (length 1) (number "[A{i}_1-A{i}_4096]"))"#
        )
        .unwrap();
    }
    lib.push_str("))");
    let mut body = String::new();
    for i in 0..5 {
        write!(body, r#"(symbol (lib_id "L:Wide") (at {i}0 0 0) (unit 1))"#).unwrap();
    }
    let text = sheet_v(20_250_901, &lib, &body);
    assert!(text.len() < 16 * 1024, "{}", text.len());
    let (sheet, diagnostics) = read_one(&text);
    let pins: usize = sheet.symbols.iter().map(|s| s.pins.len()).sum();
    assert!(pins <= EXPANSION_BUDGET + 500, "{pins}");
    // The budget holds whole stacks: 127 of the 500, the rest as written.
    assert!(pins > EXPANSION_BUDGET - 4096, "{pins}");
    assert_eq!(expansion_notes(&diagnostics), 1, "{diagnostics:?}");
}

/// KS6-3: the bodies of the other units that instances show come within the same budget.
#[test]
fn unit_bodies_stop_at_the_file_budget() {
    use std::fmt::Write;
    let mut lib = String::from(r#"(symbol "L:Many" (symbol "Many_0_1""#);
    for i in 0..600 {
        write!(
            lib,
            r#" (pin passive line (at 0 {i} 0) (length 1) (number "{i}"))"#
        )
        .unwrap();
    }
    lib.push_str(r#") (symbol "Many_1000_1"))"#);
    let mut paths = String::new();
    for u in 1..=1000 {
        write!(paths, r#" (path "/ROOT/S{u}" (reference "U1") (unit {u}))"#).unwrap();
    }
    let body = format!(
        r#"(symbol (lib_id "L:Many") (at 0 0 0) (unit 1) (uuid "S")
        (instances (project "p"{paths})))"#
    );
    let text = sheet_v(20_250_114, &lib, &body);
    assert!(text.len() < 128 * 1024, "{}", text.len());
    let (sheet, diagnostics) = read_one(&text);
    let sym = &sheet.symbols[0];
    let pins: usize = sym.other_units.iter().map(|u| u.pins.len()).sum();
    assert!(pins <= EXPANSION_BUDGET + 600, "{pins}");
    assert!(sym.other_units.len() > 500, "{}", sym.other_units.len());
    assert!(sym.other_units.len() < 999, "{}", sym.other_units.len());
    assert_eq!(expansion_notes(&diagnostics), 1, "{diagnostics:?}");
}

const DERIVED_LIB: &str = r#"(kicad_symbol_lib (version 20241209) (generator "kicad_symbol_editor")
  (symbol "Base" (in_bom no) (pin_names (offset 1.016)) (pin_numbers hide)
    (property "Reference" "U")
    (property "Value" "Base")
    (property "Footprint" "Package_SO:SOIC-8")
    (property "Datasheet" "http://base.pdf")
    (property "Description" "Base part")
    (property "Note" "from base")
    (symbol "Base_1_1" (pin input line (at 0 0 0) (length 2.54) (name "IN") (number "1"))))
  (symbol "Child" (extends "Base") (in_bom yes) (pin_names (offset 0) hide) (pin_numbers)
    (property "Reference" "")
    (property "Value" "Child")
    (property "Footprint" "")
    (property "Datasheet" "")
    (property "Description" "")
    (property "Note" "")))"#;

/// KS6-4 (`derived_symbol_with_empty_mandatory_fields_shows_the_parents`): KiCad writes every
/// mandatory field of a derived symbol, usually empty, and keeps the parent's value for
/// an empty one. Other fields replace the parent's, even when empty.
#[test]
fn derived_symbol_with_empty_mandatory_fields_shows_the_parents() {
    let design = kicad_tools::read_symbol_library("ext.kicad_sym", DERIVED_LIB).unwrap();
    let child = &design.symbols[1];
    assert_eq!(child.lib_id, "Child");
    assert_eq!(child.designator, "U");
    assert_eq!(child.value, "Child");
    assert_eq!(child.footprint.as_deref(), Some("Package_SO:SOIC-8"));
    assert_eq!(child.properties["datasheet"], "http://base.pdf");
    assert_eq!(child.properties["description"], "Base part");
    assert_eq!(child.properties["Note"], "");
}

/// KS6-4 (`derived_symbol_flags_and_pin_text_come_from_the_root`): the exclusion flags and
/// the pin name and number settings are the root symbol's.
#[test]
fn derived_symbol_flags_and_pin_text_come_from_the_root() {
    let design = kicad_tools::read_symbol_library("ext.kicad_sym", DERIVED_LIB).unwrap();
    let child = &design.symbols[1];
    assert!(child.exclude_from_bom);
    let pin = &child.pins[0];
    assert!(pin.show_name);
    assert!(!pin.show_number);
    assert_eq!(pin.name_offset, ecad_model::geometry::mm(1.016));
}

/// KS6-5: units 2..N of a part store `(pin_map_override (mode delegate))` and follow the
/// override of unit 1 of the same reference; without one the library default applies.
#[test]
fn delegated_pin_map_override_follows_unit_one() {
    let lib = r#"(symbol "L:Dual"
      (pin_maps (pin_map "Alt" (entry "1" "7") (entry "2" "8")))
      (symbol "Dual_1_1" (pin input line (at 0 0 0) (number "1")))
      (symbol "Dual_2_1" (pin output line (at 1 0 0) (number "2"))))"#;
    let body = r#"(symbol (lib_id "L:Dual") (at 0 0 0) (unit 2) (uuid "B")
        (property "Reference" "U1") (pin_map_override (mode delegate)))
      (symbol (lib_id "L:Dual") (at 10 0 0) (unit 1) (uuid "A")
        (property "Reference" "U1") (pin_map_override (mode named_map) (map "Alt")))
      (symbol (lib_id "L:Dual") (at 20 0 0) (unit 2) (uuid "C")
        (property "Reference" "U5") (pin_map_override (mode delegate)))"#;
    let (sheet, diagnostics) = read_one(&sheet_v(20_261_015, lib, body));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), ["8"]);
    assert_eq!(sheet.symbols[1].pins[0].pad_numbers(), ["7"]);
    assert_eq!(sheet.symbols[2].pins[0].pad_numbers(), ["2"]);
}

/// KS6-7: KiCad sets a label's spin from its angle kept upright and from `justify right`, so
/// `180` alone points right, and `0` with `justify right` points left like KiCad's own
/// `180` with `justify right`.
#[test]
fn label_spin_follows_angle_and_justification() {
    use std::fmt::Write;
    let cases = [
        ("0", "", 0.0),
        ("180", "", 0.0),
        ("0", "(justify right)", 180.0),
        ("180", "(justify right)", 180.0),
        ("90", "(justify left)", 90.0),
        ("270", "", 90.0),
        ("90", "(justify right)", 270.0),
        ("270", "(justify right bottom)", 270.0),
    ];
    let mut body = String::new();
    for (angle, justify, _) in &cases {
        write!(
            body,
            r#"(global_label "N" (shape input) (at 10 10 {angle})
              (effects (font (size 1.27 1.27)) {justify}))
            "#
        )
        .unwrap();
    }
    let (sheet, _) = read_one(&sheet_v(20_250_114, "", &body));
    let directions: Vec<f64> = sheet.labels.iter().map(|l| l.text.rotation).collect();
    let expected: Vec<f64> = cases.iter().map(|c| c.2).collect();
    assert_eq!(directions, expected);
}

/// A small library of symbols derived from one large symbol stays within the file's budget.
#[test]
fn derived_library_symbols_stay_within_the_budget() {
    use std::fmt::Write as _;
    let count = 800;
    let mut text =
        String::from("(kicad_symbol_lib (version 20241209) (symbol \"P\" (symbol \"P_1_1\"");
    for i in 0..count {
        let _ = write!(
            text,
            "(pin passive line (at 0 {i} 0) (length 1) (name \"A\") (number \"{i}\"))"
        );
    }
    text.push_str("))");
    for i in 0..count {
        let _ = write!(
            text,
            "(symbol \"D{i}\" (extends \"P\") (property \"Value\" \"V{i}\" (at 0 0 0)))"
        );
    }
    text.push(')');
    let design = kicad_tools::read_symbol_library("big.kicad_sym", &text).unwrap();
    assert_eq!(design.symbols.len(), count + 1);
    assert_eq!(design.symbols[1].pins.len(), count);
    let pins: usize = design.symbols.iter().map(|s| s.pins.len()).sum();
    assert!(pins <= (1 << 19) + count, "{pins}");
    // The symbols past the budget keep their fields.
    let last = design.symbols.last().unwrap();
    assert!(last.pins.is_empty(), "{:?}", last.pins);
    assert_eq!(last.value, format!("V{}", count - 1));
    assert_eq!(design.diagnostics.len(), 1, "{:?}", design.diagnostics);
    assert_eq!(design.diagnostics[0].code, "kicad.sch.unsupported");
}
