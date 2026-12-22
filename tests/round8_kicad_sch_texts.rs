//! Round 8: names, fields and texts of schematics and symbol libraries.

use std::collections::HashMap;

use ecad_model::schematic::Sheet;
use ecad_model::{Design, Diagnostic};

fn doc(version: u32, uuid: &str, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"{uuid}\") (paper \"A4\")
         (lib_symbols {lib}) {body})"
    )
}

fn one(text: &str) -> (Sheet, Vec<Diagnostic>) {
    let design = kicad_tools::read_any("one.kicad_sch", text).unwrap();
    (
        design.schematic.unwrap().sheets.remove(0),
        design.diagnostics,
    )
}

/// Reads the project `p` from files in memory.
fn project(files: &[(&str, String)]) -> Design {
    let files: HashMap<_, _> = files.iter().cloned().collect();
    kicad_tools::read_project_with("p.kicad_pro", |n| files.get(n).cloned()).unwrap()
}

fn sheet(uid: &str, name: &str, file: &str) -> String {
    format!(
        r#"(sheet (at 1 1) (size 5 5) (uuid "{uid}") (property "Sheetname" "{name}" (at 0 0 0))
           (property "Sheetfile" "{file}" (at 0 0 0)))"#
    )
}

/// KS8-2: a sheet name is unescaped, so nets below the sheet agree with the board.
#[test]
fn sheet_names_are_unescaped() {
    let design = project(&[
        (
            "p.kicad_sch",
            doc(
                20_250_114,
                "ROOT",
                "",
                &sheet("A", "In{slash}Out", "c.kicad_sch"),
            ),
        ),
        ("c.kicad_sch", doc(20_250_114, "C", "", "")),
        (
            "p.kicad_pcb",
            r#"(kicad_pcb (version 20241229) (net 1 "/In{slash}Out/N"))"#.into(),
        ),
    ]);
    let sch = design.schematic.unwrap();
    assert_eq!(sch.sheets[0].sheet_symbols[0].name, "In/Out");
    assert_eq!(sch.instances[1].name, "In/Out");
    assert_eq!(sch.instances[1].path, "/A");
    assert_eq!(design.board.unwrap().nets[0].name, "/In/Out/N");
}

/// KS8-3: an alias and its members are spelled like the labels that use them.
#[test]
fn bus_aliases_are_unescaped() {
    let (sheet, _) = one(&doc(
        20_230_121,
        "U",
        "",
        r#"(bus_alias "C{slash}D" (members "RD{slash}WR" "CS")) (label "RD{slash}WR" (at 1 1 0))"#,
    ));
    assert_eq!(sheet.bus_aliases["C/D"], ["RD/WR", "CS"]);
    assert_eq!(sheet.labels[0].text.text, "RD/WR");
}
