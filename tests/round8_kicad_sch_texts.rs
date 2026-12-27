//! Round 8: names, fields and texts of schematics and symbol libraries.

use std::collections::HashMap;

use ecad_model::geometry::Shape;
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

fn texts(sheet: &Sheet) -> Vec<&str> {
    sheet.texts.iter().map(|t| t.text.as_str()).collect()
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

/// KS8-4: KiCad 6 called the field of the inter-sheet references by another name.
#[test]
fn intersheet_references_of_version_6_are_not_a_text() {
    let field = r#"(property "Intersheet References" "${INTERSHEET_REFS}" (id 0) (at 20 10 0))"#;
    let body = format!(
        r#"(global_label "SDA" (shape input) (at 10 10 0) {field}) (netclass_flag "" (at 5 5 0) {field})"#
    );
    let (sheet, _) = one(&doc(20_211_123, "U", "", &body));
    assert_eq!(texts(&sheet), [""; 0]);
    assert_eq!(sheet.labels[1].parameters.len(), 0);
}

/// KS8-8: fields of labels and sheets that show their name keep it.
#[test]
fn label_and_sheet_fields_show_their_names() {
    let body = r#"(directive_label "" (length 2.54) (shape round) (at 5 5 0)
        (property "Netclass" "HV" (at 5 1 0) (show_name yes)) (property "Class" "X" (at 5 1 0)))
      (sheet (at 1 1) (size 5 5) (property "Sheetname" "n" (at 0 0 0)) (property "Sheetfile" "" (at 0 0 0))
        (property "Owner" "Ann" (at 0 9 0) (show_name yes)) (property "Team" "T" (at 0 9 0) (show_name no)))"#;
    let (sheet, _) = one(&doc(20_250_114, "U", "", body));
    assert_eq!(texts(&sheet), ["Netclass: HV", "X", "Owner: Ann", "T"]);
    assert_eq!(sheet.labels[0].parameters["Netclass"], "HV");
}

/// KS8-13: a hidden power pin without a name does not take the symbol's net away.
#[test]
fn an_old_power_symbol_with_an_unnamed_pin_keeps_its_value() {
    for (name, value) in [("~", "+3V3"), ("", "+3V3"), ("VDD", "VDD")] {
        let lib = format!(
            r#"(symbol "P:VCC" (power) (symbol "VCC_1_1"
                 (pin power_in line (at 0 0 90) (length 0) hide (name "{name}") (number "1"))))"#
        );
        let body =
            r#"(symbol (lib_id "P:VCC") (at 1 1 0) (unit 1) (property "Value" "+3V3" (at 0 0 0)))"#;
        let (sheet, _) = one(&doc(20_211_123, "U", &lib, body));
        assert_eq!(sheet.labels[0].text.text, value);
        assert_eq!(sheet.symbols[0].value, value);
    }
}

/// KS8-18: the box of an image is ordered, whatever its scale.
#[test]
fn a_negative_image_scale_counts_as_one() {
    let image = |scale: &str| {
        let gif = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        let body = format!(r#"(image (at 5 5) (scale {scale}) (data "{gif}"))"#);
        let (sheet, diagnostics) = one(&doc(20_250_114, "U", "", &body));
        let image = &sheet.images[0];
        (image.min, image.max, diagnostics.len())
    };
    let (min, max, notes) = image("1");
    assert!(min.x < max.x && min.y < max.y && notes == 0);
    assert_eq!(image("-2"), (min, max, 1));
}

/// KS8-18: a page has a positive size or none.
#[test]
fn a_page_size_that_is_not_positive_is_ignored() {
    for (size, expected) in [
        ("-10 20", None),
        ("0 0", None),
        ("", None),
        ("10 20", Some(0)),
    ] {
        let text = format!("(kicad_sch (version 20231120) (paper \"User\" {size}) (lib_symbols))");
        let (sheet, diagnostics) = one(&text);
        assert_eq!(sheet.paper.is_some(), expected.is_some(), "{size}");
        assert_eq!(diagnostics.len(), usize::from(expected.is_none()), "{size}");
    }
}

/// The middle of the first arc of an old library, in degrees.
fn middle_of_arc(points: &str) -> f64 {
    let text = format!(
        r#"(kicad_symbol_lib (version 20211014) (symbol "L" (symbol "L_0_1" (arc {points}))))"#
    );
    let design = kicad_tools::read_symbol_library("a.kicad_sym", &text).unwrap();
    let Shape::Arc {
        start_angle, sweep, ..
    } = design.symbols[0].graphics[0].shape
    else {
        panic!("not an arc")
    };
    (start_angle + sweep / 2.0).rem_euclid(360.0)
}

/// KS8-7: rounding does not turn a half circle to its other side.
#[test]
fn half_circles_of_old_libraries_keep_their_side() {
    for mid in ["0.6349", "0.635", "0.6351"] {
        let middle = middle_of_arc(&format!("(start 0 0.635) (mid {mid} 0) (end 0 -0.635)"));
        assert!(!(1.0..=359.0).contains(&middle), "{mid}: {middle}");
    }
    // Exact to 1 nm, turned by 30 degrees.
    let middle =
        middle_of_arc("(start 1.0795 1.599956) (mid 1.599956 1.4605) (end 1.4605 0.940044)");
    assert!((0.0..90.0).contains(&middle), "{middle}");
    // Clearly more than half a turn still goes the short way round.
    let middle = middle_of_arc("(start 0 0.635) (mid 0.9 0) (end 0 -0.635)");
    assert!((middle - 180.0).abs() < 1.0, "{middle}");
}

/// KS8-14: names of files before version 20210606 agree with those of the board.
#[test]
fn old_overbars_are_converted() {
    let lib = r#"(symbol "P:VCC" (power) (symbol "VCC_1_1"
        (pin power_in line (at 0 0 90) (length 0) (name "~{X}") (number "1"))))
      (symbol "D:R" (symbol "R_1_1" (pin input line (at 0 0 0) (length 1) (name "~OE~") (number "~1")
        (alternate "~WE~" input line))))"#;
    let body = r#"(label "~CS~" (at 1 1 0)) (text "~A~ b" (at 1 1 0)) (bus_alias "B" (members "~RD~"))
      (sheet (at 1 1) (size 5 5) (uuid "A") (property "Sheet name" "~S~" (at 0 0 0))
        (property "Sheet file" "" (at 0 0 0)) (pin "~IN~" input (at 1 2 180)))
      (symbol (lib_id "P:VCC") (at 9 9 0) (unit 1) (uuid "V") (property "Value" "x" (at 0 0 0)))
      (symbol (lib_id "D:R") (at 1 1 0) (unit 1) (uuid "S") (property "Value" "~" (at 0 0 0))
        (property "Datasheet" "http://x/~me/~you" (at 0 0 0)))
      (symbol (lib_id "D:R") (at 1 1 0) (unit 1) (uuid "T") (pin "~1" (alternate "~WE~")))
      (symbol_instances (path "/V" (reference "PWR") (unit 1) (value "~EN~") (footprint "")))"#;
    let (sheet, _) = one(&doc(20_201_015, "U", lib, body));
    let board = r#"(kicad_pcb (version 20201116) (net 1 "~CS~"))"#;
    let board = kicad_tools::read_board("b.kicad_pcb", board)
        .unwrap()
        .board
        .unwrap();
    assert_eq!(board.nets[0].name, "~{CS}");
    let labels: Vec<_> = sheet.labels.iter().map(|l| l.text.text.as_str()).collect();
    assert_eq!(labels, ["~{CS}", "~{EN}"]);
    assert_eq!(texts(&sheet), ["~{A} b"]);
    assert_eq!(sheet.bus_aliases["B"], ["~{RD}"]);
    let child = &sheet.sheet_symbols[0];
    assert_eq!(
        (child.name.as_str(), child.pins[0].text.text.as_str()),
        ("~{S}", "~{IN}")
    );
    let [power, first, second] = &sheet.symbols[..] else {
        panic!("three symbols")
    };
    assert_eq!(
        (power.value.as_str(), power.pins[0].name.as_str()),
        ("~{EN}", "~{X}")
    );
    assert_eq!(
        (first.value.as_str(), first.properties["Datasheet"].as_str()),
        ("", "http://x/~me/~you")
    );
    assert_eq!(
        (first.pins[0].name.as_str(), first.pins[0].number.as_str()),
        ("~{OE}", "~1")
    );
    assert_eq!(second.pins[0].name, "~{WE}");
    // The later notation is left alone.
    let (sheet, _) = one(&doc(20_210_606, "U", "", r#"(label "~CS~" (at 1 1 0))"#));
    assert_eq!(sheet.labels[0].text.text, "~CS~");
}

/// KS8-14: changing an old library in place still finds its pins, and keeps their spelling.
#[test]
fn old_overbars_survive_a_change_in_place() {
    let library = r#"(kicad_symbol_lib (version 20201005) (generator x)
  (symbol "U" (property "Value" "~U~" (id 1) (at 0 0 0) (effects (font (size 1.27 1.27))))
    (symbol "U_1_1"
      (pin input line (at 0 0 0) (length 2.54) (name "~CS~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
      (pin input line (at 0 5 0) (length 2.54) (name "~RD~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))))
)
"#;
    let read = |text: &str| {
        let design = kicad_tools::read_symbol_library("l.kicad_sym", text).unwrap();
        design.symbols.into_iter().next().unwrap()
    };
    let mut symbol = read(library);
    assert_eq!(
        (symbol.value.as_str(), symbol.pins[0].name.as_str()),
        ("~{U}", "~{CS}")
    );
    let update = kicad_tools::library::update_symbol;
    assert_eq!(update(library, "U", &symbol).unwrap().text, library);
    symbol.pins[0].name = "~{WR}".into();
    let new = update(library, "U", &symbol).unwrap().text;
    assert_eq!(new, library.replace("~CS~", "~WR~"));
    assert_eq!(read(&new).pins, symbol.pins);
}

/// KS8-1: a designator that depends on the instance is left to the drawing.
#[test]
fn the_reference_variable_stays_when_instances_differ() {
    let read = |second: &str| {
        let lib =
            r#"(symbol "D:R" (symbol "R_1_1" (text_box "${REFERENCE}" (at 0 0 0) (size 5 5))))"#;
        let body = format!(
            r#"(symbol (lib_id "D:R") (at 1 1 0) (unit 1) (uuid "S")
                 (property "Reference" "R1" (at 0 0 0)) (property "Label" "TP_${{reference}}" (at 0 0 0))
                 (property "Value" "${{Label}}!" (at 0 0 0))
                 (instances (project "p" (path "/ROOT/A" (reference "R1") (unit 1))
                                         (path "/ROOT/B" (reference "{second}") (unit 1)))))"#
        );
        let root = sheet("A", "a", "c.kicad_sch") + &sheet("B", "b", "c.kicad_sch");
        let design = project(&[
            ("p.kicad_sch", doc(20_250_114, "ROOT", "", &root)),
            ("c.kicad_sch", doc(20_250_114, "CH", lib, &body)),
        ]);
        let symbol = design.schematic.unwrap().sheets[1].symbols.remove(0);
        let mut texts: Vec<_> = symbol.fields.into_iter().map(|f| f.text.text).collect();
        texts.push(symbol.text_boxes[0].text.text.clone());
        texts
    };
    assert_eq!(read("R1"), ["R1", "TP_R1", "TP_R1!", "R1"]);
    assert_eq!(
        read("R2"),
        ["R1", "TP_${reference}", "TP_${reference}!", "${REFERENCE}"]
    );
}

/// KS8-9, KS8-16: title block fields see each other, and a field that is not set is blank.
#[test]
fn title_block_variables_know_every_field() {
    let pro = r#"{"text_variables": {"COMPANY": "ACME"}}"#;
    let body = r#"(title_block (title "Board rev ${REVISION}") (rev "C") (comment 1 "${COMMENT1}")
        (comment 2 "${TITLE}, p${#}/${##} ${FILENAME}"))
      (text "${COMMENT2}: ${COMMENT3}|${ISSUE_DATE}|${COMPANY}|${COMMENT10}|${OTHER}" (at 1 1 0))
      (sheet_instances (path "/" (page "3")))"#;
    let design = project(&[
        ("p.kicad_pro", pro.into()),
        ("p.kicad_sch", doc(20_250_114, "U", "", body)),
    ]);
    let sheet = &design.schematic.unwrap().sheets[0];
    assert_eq!(sheet.title_block["title"], "Board rev C");
    assert_eq!(sheet.title_block["comment1"], "${COMMENT1}");
    assert_eq!(
        texts(sheet),
        ["Board rev C, p3/1 p.kicad_sch: ||ACME|${COMMENT10}|${OTHER}"]
    );
}
