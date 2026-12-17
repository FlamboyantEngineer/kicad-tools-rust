//! Schematic reader behaviour, checked on small synthetic files.

use std::collections::HashMap;

use ecad_model::Design;
use ecad_model::schematic::{FieldRole, SchSymbol};

/// A schematic file with the given root uuid and body items.
fn sheet(uuid: &str, body: &str) -> String {
    format!(
        r#"(kicad_sch (version 20250114) (generator "eeschema") (generator_version "9.0") (uuid "{uuid}") (paper "A4")
  (lib_symbols
    (symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0))
      (property "Reference" "R" (at 2 0 90) (effects (font (size 1.27 1.27))))
      (symbol "R_1_1"
        (pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27))))))))
{body})"#
    )
}

/// A placed resistor with uuid `uid`, Reference property `reference` and the given
/// `(instances …)` text.
fn resistor(uid: &str, reference: &str, instances: &str) -> String {
    format!(
        r#"  (symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "{uid}")
    (property "Reference" "{reference}" (at 102 49 0) (effects (font (size 1.27 1.27))))
    (property "Value" "10k" (at 102 51 0) (effects (font (size 1.27 1.27))))
    (instances {instances}))
"#
    )
}

fn sheet_symbol(uid: &str, name: &str, file: &str) -> String {
    format!(
        r#"  (sheet (at 150 30) (size 20 10) (uuid "{uid}")
    (property "Sheetname" "{name}" (at 150 29 0) (effects (font (size 1.27 1.27))))
    (property "Sheetfile" "{file}" (at 150 41 0) (effects (font (size 1.27 1.27)))))
"#
    )
}

fn read_files(root: &str, files: &HashMap<&str, String>) -> Design {
    kicad_tools::read_schematic_with(root, &files[root], |p| files.get(p).cloned())
        .expect("readable")
}

fn reference_text(sym: &SchSymbol) -> &str {
    &sym.fields
        .iter()
        .find(|f| f.role == FieldRole::Reference)
        .expect("reference field")
        .text
        .text
}

#[test]
fn instance_data_of_other_projects_is_ignored() {
    // KS1: the first project listed is a stale one with another root UUID.
    let text = sheet(
        "ROOT",
        &resistor(
            "S1",
            "R5",
            r#"(project "other" (path "/AAAA" (reference "R?") (unit 1)))
               (project "this" (path "/ROOT" (reference "R5") (unit 1)))"#,
        ),
    );
    let design = kicad_tools::read_any("this.kicad_sch", &text).unwrap();
    let schematic = design.schematic.unwrap();
    let sym = &schematic.sheets[0].symbols[0];
    assert_eq!(sym.designator, "R5");
    assert_eq!(reference_text(sym), "R5");
    assert_eq!(sym.designator_in("/"), "R5");
    assert_eq!(sym.instance_designators.len(), 1);

    // Paths that only belong to another project leave the Reference property standing.
    let text = sheet(
        "ROOT",
        &resistor(
            "S1",
            "R7",
            r#"(project "other" (path "/AAAA" (reference "R1") (unit 1)))"#,
        ),
    );
    let design = kicad_tools::read_any("this.kicad_sch", &text).unwrap();
    let sym = &design.schematic.unwrap().sheets[0].symbols[0];
    assert_eq!(sym.designator, "R7");
    assert_eq!(sym.designator_in("/"), "R7");
    assert_eq!(design.source.version.as_deref(), Some("20250114"));
    assert_eq!(design.source.generator.as_deref(), Some("eeschema"));
}

#[test]
fn child_sheets_resolve_against_their_parents_folder() {
    // KS2: root -> sub/a.kicad_sch -> b.kicad_sch, which lives next to a.
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet("ROOT", &sheet_symbol("SA", "A", "sub/a.kicad_sch")),
        ),
        (
            "sub/a.kicad_sch",
            sheet("A", &sheet_symbol("SB", "B", "b.kicad_sch")),
        ),
        (
            "sub/b.kicad_sch",
            sheet(
                "B",
                &resistor(
                    "S1",
                    "R?",
                    r#"(project "p" (path "/ROOT/SA/SB" (reference "R3") (unit 1)))"#,
                ),
            ),
        ),
    ]
    .into();
    let design = read_files("root.kicad_sch", &files);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 3);
    assert_eq!(schematic.instances.len(), 3);
    let b = schematic
        .sheets
        .iter()
        .find(|s| s.file_name == "sub/b.kicad_sch")
        .expect("b read from the sub-folder");
    assert_eq!(b.symbols[0].designator_in("/SA/SB"), "R3");
    assert_eq!(
        schematic.sheets[1].sheet_symbols[0].file_name,
        "sub/b.kicad_sch"
    );

    // Two different files of one name in different folders are two sheets.
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet(
                "ROOT",
                &(sheet_symbol("SX", "X", "x/c.kicad_sch")
                    + &sheet_symbol("SY", "Y", "./y/../y/c.kicad_sch")),
            ),
        ),
        ("x/c.kicad_sch", sheet("CX", &resistor("S1", "R1", ""))),
        ("y/c.kicad_sch", sheet("CY", &resistor("S2", "R2", ""))),
    ]
    .into();
    let design = read_files("root.kicad_sch", &files);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 3);
    assert_eq!(schematic.instances.len(), 3);
    let designators: Vec<_> = schematic.instances[1..]
        .iter()
        .map(|i| schematic.sheets[i.sheet].symbols[0].designator.clone())
        .collect();
    assert_eq!(designators, ["R1", "R2"]);
}

#[test]
fn projects_with_several_top_level_sheets_read_each_of_them() {
    // KS3: KiCad 10 lists its top-level sheets in the project file; the project's UUID is the
    // root of the instance paths, even when the file carries another one.
    let pro = r#"{"meta": {"version": 1}, "schematic": {"drawing": {"text_offset_ratio": 0.2},
      "top_level_sheets": [
        {"filename": "demo.kicad_sch", "name": "Main", "uuid": "U1"},
        {"filename": "second.kicad_sch", "name": "Second", "uuid": "U2"},
        {"filename": "third.kicad_sch", "name": "Third", "uuid": "00000000-0000-0000-0000-000000000000"}]}}"#;
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", pro.to_owned()),
        (
            "demo.kicad_sch",
            sheet(
                "U1",
                &resistor(
                    "S1",
                    "R?",
                    r#"(project "demo" (path "/U1" (reference "R1")))"#,
                ),
            ),
        ),
        (
            "second.kicad_sch",
            sheet(
                "FILE2",
                &(resistor(
                    "S2",
                    "R?",
                    r#"(project "demo" (path "/U2" (reference "R2")))"#,
                ) + &sheet_symbol("SS", "Child", "child.kicad_sch")),
            ),
        ),
        (
            "child.kicad_sch",
            sheet(
                "C",
                &resistor(
                    "S4",
                    "R?",
                    r#"(project "demo" (path "/U2/SS" (reference "R4")))"#,
                ),
            ),
        ),
        (
            "third.kicad_sch",
            sheet(
                "U3",
                &resistor(
                    "S3",
                    "R?",
                    r#"(project "demo" (path "/U3" (reference "R3")))"#,
                ),
            ),
        ),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 4);
    let roots: Vec<_> = schematic
        .instances
        .iter()
        .filter(|i| i.parent.is_none())
        .map(|i| i.path.as_str())
        .collect();
    assert_eq!(roots, ["/", "/Second", "/Third"]);
    assert_eq!(schematic.instances.len(), 4);
    let designator = |path: &str| {
        let inst = schematic.instances.iter().find(|i| i.path == path).unwrap();
        schematic.sheets[inst.sheet].symbols[0]
            .designator_in(path)
            .to_owned()
    };
    assert_eq!(designator("/"), "R1");
    assert_eq!(designator("/Second"), "R2");
    assert_eq!(designator("/Second/SS"), "R4");
    assert_eq!(designator("/Third"), "R3");
    assert_eq!(schematic.sheets[0].label_offset_ratio, Some(0.2));
    assert_eq!(design.source.version.as_deref(), Some("20250114"));
}

#[test]
fn a_project_without_top_level_sheets_reads_the_schematic_named_after_it() {
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", r#"{"schematic": {}}"#.to_owned()),
        ("demo.kicad_sch", sheet("U1", "")),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    assert_eq!(design.schematic.unwrap().sheets.len(), 1);
    assert_eq!(design.source.generator.as_deref(), Some("eeschema"));
}
