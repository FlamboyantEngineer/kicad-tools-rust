//! Round 8: small hostile schematics and libraries stay small when read.

use ecad_model::geometry::Shape;
use ecad_model::{Design, Diagnostic};

fn doc(uuid: &str, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version 20250114) (generator \"eeschema\") (uuid \"{uuid}\") (paper \"A4\")
         (lib_symbols {lib}) {body})"
    )
}

fn read(text: &str) -> Design {
    kicad_tools::read_any("one.kicad_sch", text).unwrap()
}

/// The messages of the only code these tests expect.
fn unsupported(diagnostics: &[Diagnostic]) -> Vec<&str> {
    let of_code = diagnostics
        .iter()
        .filter(|d| d.code == "kicad.sch.unsupported");
    of_code.map(|d| d.message.as_str()).collect()
}

/// KS8-5: every placement copies its library body, in one sheet and over all sheets.
#[test]
fn placed_bodies_have_a_budget_per_schematic() {
    let limit = 1 << 21;
    let points = "(xy 1 1) (xy 2 2)".repeat(1_000);
    let lib = format!(r#"(symbol "A" (symbol "A_1_1" (polyline (pts {points}))))"#);
    let body = |n: usize| {
        r#"(symbol (lib_id "A") (at 1 1 0) (property "Reference" "U1" (at 0 0 0)))"#.repeat(n)
    };
    let drawn = |design: &Design| -> (usize, usize) {
        let sheets = &design.schematic.as_ref().unwrap().sheets;
        let symbols = || sheets.iter().flat_map(|s| &s.symbols);
        let points = symbols().flat_map(|s| &s.graphics).map(|g| match &g.shape {
            Shape::Polyline { points } => points.len(),
            _ => 0,
        });
        (points.sum(), symbols().map(|s| s.fields.len()).sum())
    };
    let design = read(&doc("U", &lib, &body(1_200)));
    assert_eq!(drawn(&design), (limit / 2_000 * 2_000 + 2_000, 1_200));
    assert_eq!(
        unsupported(&design.diagnostics),
        ["placed symbol bodies over the schematic's budget omitted: 151 item(s)"]
    );

    let place = |file: &str| {
        format!(
            r#"(sheet (at 1 1) (size 5 5) (uuid "{file}") (property "Sheetname" "{file}")
               (property "Sheetfile" "{file}"))"#
        )
    };
    let child = doc("C", &lib, &body(300));
    let root = doc(
        "U",
        "",
        &(0..5).map(|i| place(&i.to_string())).collect::<String>(),
    );
    let design = kicad_tools::read_schematic_with("r", &root, |_| Some(child.replace("U1", "U2")));
    // The sheets have equal text but other names, so each is read.
    let design = design.unwrap();
    assert_eq!(design.schematic.as_ref().unwrap().sheets.len(), 6);
    assert!(drawn(&design).0 <= limit + 2_000, "{:?}", drawn(&design));
    // Each sheet with symbols left out says so.
    let places = design
        .diagnostics
        .iter()
        .filter(|d| d.code == "kicad.sch.unsupported");
    let files: Vec<_> = places.map(|d| d.file.as_deref()).collect();
    assert_eq!(files.len(), 2);
    assert_ne!(files[0], files[1]);
}

/// KS8-15: a long chain of derived symbols, the last one first, is not merged without end.
#[test]
fn a_chain_of_derived_symbols_has_a_budget() {
    let chain = |n: usize| {
        let derived = (1..n).rev().map(|i| {
            let parent = i - 1;
            format!(r#"(symbol "S{i}" (extends "S{parent}") (property "P{i}" "v"))"#)
        });
        let derived: String = derived.collect();
        let text = format!(
            r#"(kicad_symbol_lib (version 20241209) {derived} (symbol "S0" (symbol "S0_1_1")))"#
        );
        kicad_tools::read_symbol_library("a.kicad_sym", &text).unwrap()
    };
    // Below the limit every field is inherited.
    let design = chain(100);
    assert_eq!(design.symbols[0].fields.len(), 99);
    assert_eq!(unsupported(&design.diagnostics), [""; 0]);
    // The first symbol read stands on all others: 8 million merged fields without a limit.
    let design = chain(4_000);
    assert_eq!(design.symbols.len(), 4_000);
    assert_eq!(design.symbols[0].fields[0].name, "P3999");
    let inherited = "inherited symbol fields over the file's budget omitted: 2975 item(s)";
    assert_eq!(unsupported(&design.diagnostics)[0], inherited);
}

/// KS8-6: many texts that name one long variable share a budget.
#[test]
fn expanded_texts_have_a_budget_per_schematic() {
    let long = "x".repeat(100_000);
    let body = format!(
        r#"(title_block (comment 1 "{long}")) {}"#,
        r#"(text "${COMMENT1}" (at 1 1 0))"#.repeat(1_000)
    );
    let design = read(&doc("U", "", &body));
    let sheet = &design.schematic.as_ref().unwrap().sheets[0];
    let bytes: usize = sheet.texts.iter().map(|t| t.text.len()).sum();
    assert!(bytes < 18 << 20, "{bytes} bytes");
    assert_eq!(sheet.texts[0].text, long);
    assert_eq!(sheet.texts[999].text, "${COMMENT1}");
    assert_eq!(
        unsupported(&design.diagnostics),
        ["text variable expansion too large: 832 item(s)"]
    );
}
