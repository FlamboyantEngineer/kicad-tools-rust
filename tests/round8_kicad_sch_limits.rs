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
    assert_eq!(unsupported(&design.diagnostics).len(), 1);
}
