//! What the readers say about files that are not quite right.

use std::collections::HashMap;

use kicad_tools::{
    Error, read_any, read_board, read_footprint, read_footprints, read_project_with,
    read_schematic_sheet, read_symbol_library,
};

type Diagnostics = Vec<ecad_model::Diagnostic>;

fn codes(diagnostics: &Diagnostics) -> Vec<&str> {
    diagnostics.iter().map(|d| d.code.as_str()).collect()
}

#[test]
fn text_after_the_document_is_reported() {
    let board = "(kicad_pcb (version 20241229))";
    let footprint = r#"(footprint "A" (layer "F.Cu"))"#;
    for end in ["", " \n", "\n# a comment ) (\n"] {
        let d = read_board("b", &format!("{board}{end}")).unwrap();
        assert!(d.diagnostics.is_empty(), "{:?}", d.diagnostics);
    }
    for end in [")", "\n(footprint \"B\")", " x"] {
        let d = read_board("b.kicad_pcb", &format!("{board}{end}")).unwrap();
        assert_eq!(codes(&d.diagnostics), ["kicad.pcb.trailing-text"]);
        assert!(d.diagnostics[0].message.starts_with("b.kicad_pcb"));
        let text = format!("{footprint}{end}");
        for d in [read_footprint("f", &text), read_footprints("f", &text)] {
            assert_eq!(codes(&d.unwrap().diagnostics), ["kicad.pcb.trailing-text"]);
        }
        let text = format!("(kicad_symbol_lib (version 20241209)){end}");
        let d = read_symbol_library("l", &text).unwrap();
        assert_eq!(codes(&d.diagnostics), ["kicad.sch.trailing-text"]);
        let mut diagnostics = Diagnostics::new();
        let text = format!("(kicad_sch (version 20250114)){end}");
        read_schematic_sheet("s", &text, &mut diagnostics).unwrap();
        assert_eq!(codes(&diagnostics), ["kicad.sch.trailing-text"]);
    }
}

#[test]
fn a_footprint_file_names_its_generator() {
    let text = r#"(footprint "A" (version 20241229) (generator "pcbnew") (layer "F.Cu"))"#;
    let d = read_footprint("f", text).unwrap();
    assert_eq!(d.source.generator.as_deref(), Some("pcbnew"));
}

#[test]
fn an_unknown_document_names_every_kind_that_is_read() {
    let error = read_any("x", "(kicad_wks (version 1))").unwrap_err();
    assert_eq!(
        error.to_string(),
        "expected a `kicad_pcb, footprint, kicad_sch or kicad_symbol_lib` document, found `kicad_wks`"
    );
    assert!(matches!(error, Error::NotKicad { .. }));
}

#[test]
fn unknown_items_of_a_footprint_are_reported() {
    let text = r#"(footprint "A" (version 20241229) (generator "x") (generator_version "9.0") (layer "F.Cu")
        (locked yes) (placed yes) (uuid "u") (path "/a") (sheetname "S") (sheetfile "s.kicad_sch")
        (descr "d") (tags "t") (attr smd) (units (unit (name "A") (pins "1"))) (net_tie_pad_groups "1,2")
        (clearance 0.1) (zone_connect 2) (thermal_width 0.2) (thermal_gap 0.2) (private_layers "F.Fab")
        (component_classes (class "c")) (embedded_fonts no) (group "" (uuid "g") (members "u"))
        (fp_future (a 1)) (fp_future (a 2)))"#;
    let d = read_footprint("f", text).unwrap();
    assert_eq!(codes(&d.diagnostics), ["kicad.pcb.skipped"]);
    assert_eq!(
        d.diagnostics[0].message,
        "skipped 2 unsupported `fp_future` item(s)"
    );
}

#[test]
fn a_broken_rules_file_is_reported() {
    let read = |rules: &str| {
        let files = HashMap::from([
            ("p.kicad_pcb", "(kicad_pcb (net 1 \"A\"))"),
            ("p.kicad_dru", rules),
        ]);
        let load = |path: &str| files.get(path).map(|t| (*t).to_owned());
        let mut d = read_project_with("p.kicad_pro", load).unwrap();
        d.diagnostics
            .retain(|d| d.code != "kicad.project.no-schematic");
        (d.board.unwrap().length_rules.len(), d.diagnostics)
    };
    let rule = "(version 1) (rule a (constraint length (max 1mm)))";
    assert_eq!(read(rule), (1, Vec::new()));
    let (rules, diagnostics) = read(&format!("{rule} (rule b"));
    assert_eq!(rules, 0);
    assert_eq!(codes(&diagnostics), ["kicad.project.invalid-rules-file"]);
    let (rules, diagnostics) = read(&format!("{rule}) (rule b (constraint skew (max 1mm)))"));
    assert_eq!(rules, 1);
    assert_eq!(codes(&diagnostics), ["kicad.project.invalid-rules-file"]);
}

#[test]
fn an_embedded_model_that_cannot_be_read_is_reported_once() {
    let text = r#"(kicad_pcb
        (footprint "A" (model "kicad-embed://bad.step") (model "kicad-embed://none.step"))
        (footprint "B" (model "kicad-embed://bad.step") (model "${KIPRJMOD}/file.step"))
        (embedded_files (file (name "bad.step") (type model) (data |AAAA|))))"#;
    let d = read_board("b", text).unwrap();
    let messages: Vec<&str> = d.diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "the embedded 3D model bad.step is damaged or too large",
            "the embedded 3D model none.step is not in the file"
        ]
    );
    assert!(
        codes(&d.diagnostics)
            .iter()
            .all(|c| *c == "kicad.pcb.embedded-model")
    );
}

#[test]
fn a_schematic_table_without_lines_takes_both_words_for_no() {
    let lines = |off: &str| {
        let text = format!(
            r#"(kicad_sch (version 20250114) (table (column_count 1)
              (border (external {off}) (header {off}) (stroke (width 0.1) (type solid)))
              (separators (rows {off}) (cols {off}) (stroke (width 0.1) (type solid)))
              (column_widths 10) (row_heights 5 5)
              (cells
                (table_cell "a" (at 0 0 0) (size 10 5) (span 1 1) (effects (font (size 1 1))))
                (table_cell "b" (at 0 5 0) (size 10 5) (span 1 1) (effects (font (size 1 1)))))))"#
        );
        read_schematic_sheet("s", &text, &mut Diagnostics::new())
            .unwrap()
            .sheet
            .graphics
            .len()
    };
    assert_eq!(lines("no"), 0);
    assert_eq!(lines("false"), 0);
    assert!(lines("yes") > 0);
}
