//! Projects read the same from memory as from disk.

use std::collections::HashMap;

const SCH: &str = r#"(kicad_sch (version 20231120) (generator "eeschema")
  (paper "A4")
  (lib_symbols)
  (wire (pts (xy 10 10) (xy 20 10)))
)"#;

const PCB: &str = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
  (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
  (net 0 "")
  (net 1 "GND")
  (gr_rect (start 0 0) (end 20 10) (layer "Edge.Cuts") (stroke (width 0.1) (type solid)))
  (segment (start 1 1) (end 5 1) (width 0.25) (layer "F.Cu") (net 1))
)"#;

#[test]
fn automatic_reader_and_document_lexer_agree_on_the_first_keyword() {
    for keyword in [
        "kicad_pcb",
        "kicad_sch",
        "footprint",
        "module",
        "kicad_symbol_lib",
    ] {
        let source = format!("\u{feff} # generated\r(\r\n  # metadata\r\n {keyword} \"X\")");
        let plain = format!("({keyword} \"X\")");
        assert_eq!(
            kicad_tools::read_any("demo", &source).unwrap(),
            kicad_tools::read_any("demo", &plain).unwrap()
        );
    }
    let error = kicad_tools::sexpr::parse("\u{feff} (a \"").unwrap_err();
    assert_eq!(error.offset, 7);
}

#[test]
fn reads_a_project_from_memory() {
    let files: HashMap<&str, &str> = [("demo.kicad_sch", SCH), ("demo.kicad_pcb", PCB)].into();
    let mut asked = Vec::new();
    let d = kicad_tools::read_project_with("demo.kicad_pro", |p| {
        asked.push(p.to_owned());
        files.get(p).map(|s| (*s).to_owned())
    })
    .expect("project");
    assert!(asked.contains(&"demo.kicad_sch".to_owned()));
    assert_eq!(d.schematic.as_ref().map(|s| s.sheets.len()), Some(1));
    let board = d.board.expect("board");
    assert_eq!(board.tracks.len(), 1);
    assert!(board.net_by_name("GND").is_some());
}

#[test]
fn named_root_sheets_and_the_board_use_the_same_project_directory() {
    let config = r#"{"schematic":{"top_level_sheets":[{"filename":"docs/main.kicad_sch"}]}}"#;
    let files = HashMap::from([
        ("archive/demo.kicad_pro", config),
        ("archive/docs/main.kicad_sch", SCH),
        ("archive/demo.kicad_pcb", PCB),
    ]);
    let design = kicad_tools::read_project_with("archive/demo.kicad_pro", |p| {
        files.get(p).map(|s| (*s).to_owned())
    })
    .unwrap();
    assert!(design.board.is_some());
    assert_eq!(
        design.schematic.unwrap().sheets[0].file_name,
        "archive/docs/main.kicad_sch"
    );
}

#[test]
fn board_only_projects_keep_their_declared_assembly_variants() {
    let config = r#"{"schematic":{"variants":[
        {"name":"Basic","description":"Retail"},{"name":"Basic"},{"name":""},{"name":"Plus"}
    ]}}"#;
    let files = HashMap::from([("demo.kicad_pro", config), ("demo.kicad_pcb", PCB)]);
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).map(|s| (*s).to_owned()))
            .unwrap();
    assert!(design.schematic.is_none());
    assert_eq!(design.variants.len(), 2);
    assert_eq!(design.variants[0].name, "Basic");
    assert_eq!(design.variants[0].description.as_deref(), Some("Retail"));
    assert_eq!(design.variants[1].name, "Plus");
}

#[test]
fn a_project_without_files_is_an_error() {
    assert!(kicad_tools::read_project_with("none.kicad_pro", |_| None).is_err());
}

// The reference model hashes predate the finish and custom properties, the ids of labels, the version of the board and the elements of a circuit
// simulation. Check those fields
// separately.
fn model_hash(design: &ecad_model::Design) -> u64 {
    let finishes: [ecad_model::stackup::MaterialProperties; 2] = Default::default();
    for board in design.board.iter().chain(&design.footprints) {
        assert_eq!(board.fabrication.finishes, finishes);
    }
    let empty = format!(", finishes: {finishes:?}");
    // A board says its own version twice, and a file without a board has none.
    let of_board = design.board.as_ref().and(design.source.version.clone());
    let of_board = design.source.board_version.clone().or(of_board);
    assert_eq!(design.source.board_version, of_board);
    let version = format!("board_version: {of_board:?}, ");
    let mut text = format!("{design:?}");
    for new in [
        &empty,
        &version,
        ", uid: None, custom: {}",
        ", custom: None",
        "exclude_from_simulation: false, ",
        ", probes: []",
    ] {
        text = text.replace(new, "");
    }
    assert!(!text.contains("custom: "), "{text}");
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn assert_model(name: &str, text: &str, expected: u64) {
    let design = kicad_tools::read_any(name, text).expect("readable");
    let got = model_hash(&design);
    assert_eq!(
        got, expected,
        "{name}: model changed, hash is now {got:#018x}"
    );
}

const GOLDEN_SCH: &str = r#"(kicad_sch (version 20231120) (generator "eeschema")
  (uuid "0b6c1f7e-0000-4000-8000-000000000001")
  (paper "A4")
  (title_block (title "Golden \"sheet\"") (rev "B") (comment 1 "line\none"))
  (lib_symbols
    (symbol "Device:R" (pin_numbers hide) (pin_names (offset 0)) (in_bom yes) (on_board yes)
      (property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
      (property "Value" "R" (at 0 0 90) (effects (font (size 1.27 1.27) bold) (justify left top)))
      (symbol "R_0_1"
        (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type dash)) (fill (type background))))
      (symbol "R_1_1"
        (pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
        (pin passive line (at 0 -3.81 90) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27))))))))
  (junction (at 50.8 50.8) (diameter 0) (color 0 0 0 0))
  (wire (pts (xy 50.8 50.8) (xy 50.8 40.64)) (stroke (width 0) (type default)))
  (polyline (pts (xy 10 10) (xy 20 10) (xy 20 20) (xy 10 10)) (stroke (width 0.2) (type dot)) (fill (type color) (color 255 0 0 0.5)))
  (arc (start 30 30) (mid 35 25) (end 40 30) (stroke (width 0.1) (type solid)))
  (text "Note {slash} \\ \q" (at 100 20 0) (effects (font (size 2 2) italic (color 0 0 255 1)) (justify right bottom)))
  (label "SDA" (at 50.8 40.64 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
  (global_label "VBUS" (shape input) (at 60 60 180) (effects (font (size 1.27 1.27)) (justify right)))
  (symbol (lib_id "Device:R") (at 50.8 54.61 0) (mirror y) (unit 1) (in_bom yes) (on_board yes) (dnp no)
    (property "Reference" "R1" (at 53.34 53.34 0) (effects (font (size 1.27 1.27)) (justify left)))
    (property "Value" "10k" (at 53.34 55.88 0) (effects (font (size 1.27 1.27)) (justify left)))
    (property "Footprint" "Resistor_SMD:R_0603" (at 50.8 54.61 0) (effects (font (size 1.27 1.27)) hide))
    (pin "1" (uuid "0b6c1f7e-0000-4000-8000-000000000002"))
    (pin "2" (uuid "0b6c1f7e-0000-4000-8000-000000000003")))
  (symbol (lib_id "Device:R") (at 80 54.61 90) (unit 1) (in_bom no) (on_board yes) (dnp yes)
    (property "Reference" "R2" (at 80 50 0) (effects (font (size 1.27 1.27)) (hide yes)))
    (property "Value" "1µ" (at 80 58 0) (effects (font (size 1.27 1.27)))))
)"#;

#[test]
fn board_model_is_unchanged() {
    let text = include_str!("samples/connector-demo.kicad_pcb");
    assert_model("connector-demo.kicad_pcb", text, 0xb440_0fe6_8787_f749);
}

#[test]
fn schematic_model_is_unchanged() {
    assert_model("golden.kicad_sch", GOLDEN_SCH, 0x26a8_0b83_c274_2e33);
}

#[test]
fn footprint_and_symbol_library_models_are_unchanged() {
    let fp = r#"(footprint "R_0603" (version 20240108) (layer "F.Cu")
      (property "Reference" "REF**" (at 0 -1.43 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
      (fp_line (start -0.8 -0.4) (end 0.8 -0.4) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
      (fp_circle (center 0 0) (end 0.2 0) (stroke (width 0.1) (type solid)) (fill none) (layer "F.Fab"))
      (fp_poly (pts (xy -1 -1) (xy 1 -1) (arc (start 1 -1) (mid 1.4 0) (end 1 1)) (xy -1 1)) (stroke (width 0) (type solid)) (fill solid) (layer "F.CrtYd"))
      (pad "1" smd roundrect (at -0.8 0) (size 0.8 0.95) (layers "F.Cu" "F.Paste" "F.Mask") (roundrect_rratio 0.25))
      (pad "2" thru_hole circle (at 0.8 0 45) (size 1.2 1.2) (drill 0.6) (layers "*.Cu" "*.Mask"))
      (model "${KICAD8_3DMODEL_DIR}/Resistor_SMD.3dshapes/R_0603.wrl" (offset (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 90))))"#;
    assert_model("R_0603.kicad_mod", fp, 0x73a8_4676_ffe7_fae1);
    let lib = r#"(kicad_symbol_lib (version 20231120) (generator "kicad_symbol_editor")
      (symbol "LED" (in_bom yes) (on_board yes)
        (property "Reference" "D" (at 0 2.54 0) (effects (font (size 1.27 1.27))))
        (symbol "LED_0_1" (polyline (pts (xy -1.27 -1.27) (xy -1.27 1.27) (xy 1.27 0) (xy -1.27 -1.27)) (stroke (width 0.254) (type default)) (fill (type outline))))
        (symbol "LED_1_1" (pin passive line (at -3.81 0 0) (length 2.54) (name "K" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27))))))))"#;
    assert_model("leds.kicad_sym", lib, 0xc37d_6d36_dddd_fb8e);
}

/// KC1 (round 3): board texts expand the title block, the file and project names, their own
/// layer and the project's text variables, as KiCad shows them; footprint fields come first.
#[test]
fn board_text_variables_expand() {
    let pro = r#"{"text_variables": {"MYVAR": "v1", "TITLE": "not used"}}"#;
    let pcb = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
  (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user "F.Silkscreen"))
  (title_block (title "Demo") (rev "B") (date "2026-12-18") (company "ACME") (comment 2 "c2"))
  (gr_text "${TITLE} rev ${REVISION} ${ISSUE_DATE} ${COMPANY} ${COMMENT2} ${PROJECTNAME} ${FILENAME} ${LAYER} ${MYVAR} ${UNKNOWN}"
    (at 10 10) (layer "F.SilkS") (effects (font (size 1 1))))
  (gr_text_box "${MYVAR} box" (start 0 0) (end 10 5) (layer "F.SilkS") (effects (font (size 1 1))))
  (footprint "L:R" (layer "F.Cu") (at 0 0)
    (property "Reference" "R1" (at 0 0) (layer "F.SilkS"))
    (property "MYVAR" "own" (at 0 0) (layer "F.SilkS"))
    (fp_text user "${REFERENCE} ${MYVAR} ${REVISION}" (at 0 1) (layer "F.SilkS"))))"#;
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", pro.to_owned()),
        ("demo.kicad_pcb", pcb.to_owned()),
    ]
    .into();
    let d = kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned())
        .expect("project");
    let board = d.board.expect("board");
    let texts: Vec<&str> = board.texts.iter().map(|t| t.text.text.as_str()).collect();
    assert!(
        texts.contains(
            &"Demo rev B 2026-12-18 ACME c2 demo demo.kicad_pcb F.Silkscreen v1 ${UNKNOWN}"
        ),
        "{texts:?}"
    );
    assert!(texts.contains(&"v1 box"), "{texts:?}");
    assert!(texts.contains(&"R1 own B"), "{texts:?}");
    // Read on its own, the board still knows its title block and file name.
    let d = kicad_tools::read_board("boards/demo.kicad_pcb", pcb).unwrap();
    let board = d.board.unwrap();
    assert!(
        board
            .texts
            .iter()
            .any(|t| t.text.text.starts_with("Demo rev B ")
                && t.text.text.contains(" demo demo.kicad_pcb ")
                && t.text.text.ends_with("${MYVAR} ${UNKNOWN}")),
        "{:?}",
        board.texts
    );
}

/// MD7 (round 3): the schematic keeps the Footprint field as written (`Lib:Name`); the board
/// splits the same id into `Component.footprint` (`Name`, never prefixed) and
/// `Component.library` (`Lib`), so the part after the colon is the same on both sides.
#[test]
fn schematic_and_board_footprints_use_the_documented_forms() {
    let sch = r#"(kicad_sch (version 20231120) (generator "eeschema") (uuid "R00T") (paper "A4")
  (lib_symbols (symbol "Device:R" (symbol "R_1_1")))
  (symbol (lib_id "Device:R") (at 10 10 0) (unit 1) (uuid "S1")
    (property "Reference" "R1" (at 0 0 0))
    (property "Value" "10k" (at 0 0 0))
    (property "Footprint" "Resistor_SMD:R_0603_1608Metric" (at 0 0 0)))
  (symbol (lib_id "Device:R") (at 20 10 0) (unit 1) (uuid "S2")
    (property "Reference" "R2" (at 0 0 0))
    (property "Value" "10k" (at 0 0 0))
    (property "Footprint" "R_0805" (at 0 0 0))))"#;
    let pcb = r#"(kicad_pcb (version 20240108) (layers (0 "F.Cu" signal) (31 "B.Cu" signal))
  (footprint "Resistor_SMD:R_0603_1608Metric" (layer "F.Cu") (at 0 0) (path "/S1")
    (property "Reference" "R1") (property "Value" "10k"))
  (footprint "R_0805" (layer "F.Cu") (at 5 0) (path "/S2")
    (property "Reference" "R2") (property "Value" "10k"))
  (footprint ":Odd" (layer "F.Cu") (at 9 0)))"#;
    let files: HashMap<&str, &str> = [("demo.kicad_sch", sch), ("demo.kicad_pcb", pcb)].into();
    let d =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).map(|s| (*s).to_owned()))
            .expect("project");
    let symbols = &d.schematic.as_ref().unwrap().sheets[0].symbols;
    let sch_fp: Vec<Option<&str>> = symbols.iter().map(|s| s.footprint.as_deref()).collect();
    assert_eq!(
        sch_fp,
        [Some("Resistor_SMD:R_0603_1608Metric"), Some("R_0805")]
    );
    let board = d.board.unwrap();
    let parts: Vec<(&str, Option<&str>)> = board
        .components
        .iter()
        .map(|c| (c.footprint.as_str(), c.library.as_deref()))
        .collect();
    assert_eq!(
        parts,
        [
            ("R_0603_1608Metric", Some("Resistor_SMD")),
            ("R_0805", None),
            ("Odd", None)
        ]
    );
    for (sym, comp) in symbols.iter().zip(&board.components) {
        let fp = sym.footprint.as_deref().unwrap();
        assert_eq!(fp.rsplit(':').next(), Some(comp.footprint.as_str()));
    }
}

#[test]
fn project_rules_use_the_final_net_classes_and_pair_names() {
    let pcb = r#"(kicad_pcb
        (net 1 "/CLK_P") (net 2 "/CLK_N") (net 3 "IO")
        (net 4 "FEED_P") (net 5 "FEED_N") (net 6 "Free"))"#;
    let pro = r#"{"net_settings": {
        "netclass_assignments": {"/CLK_P": ["Clock", "Fast"], "IO": "Default"},
        "netclass_patterns": [
            {"pattern": "/CLK_?", "netclass": "Bus"},
            {"pattern": "FEED_*", "netclass": "Power"}]}}"#;
    let dru = r#"# comment with (unmatched parentheses
        (version 1)
        (rule extra (condition "A.hasNetclass('Fast')") (constraint length (max 5mm)))
        (rule bus (condition "A.NetClass == 'Bus'") (constraint length (max 5mm)))
        (rule pair (condition "A.inDiffPair('/CLK')") (constraint skew (max 1mm)))
        (rule fallback (condition "A.NetClass == 'Default'") (constraint length (min 2mm))
            (severity ignore))"#;
    let files: HashMap<_, _> = [
        ("demo.kicad_pcb", pcb),
        ("demo.kicad_pro", pro),
        ("demo.kicad_dru", dru),
    ]
    .into();
    let board =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).map(|s| (*s).to_owned()))
            .unwrap()
            .board
            .unwrap();
    assert_eq!(board.nets[0].class.as_deref(), Some("Clock"));
    assert_eq!(board.nets[2].class.as_deref(), Some("Default"));
    assert_eq!(board.diff_pairs.len(), 1);
    assert_eq!(board.diff_pairs[0].name, "CLK");
    assert_eq!(board.length_rules.len(), 4);
    assert_eq!(board.length_rules[0].nets, [0]);
    assert_eq!(board.length_rules[1].nets, [0, 1]);
    assert_eq!(board.length_rules[2].nets, [0, 1]);
    assert_eq!(board.length_rules[3].nets, [2, 5]);
    assert!(!board.length_rules[3].enabled);
}

#[test]
fn project_net_classes_reach_the_board_nets() {
    // RC K4-13: KiCad 6+ keeps net classes in the project: assignments first, then patterns.
    let pcb = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
  (layers (0 "F.Cu" signal) (31 "B.Cu" signal))
  (net 0 "") (net 1 "GND") (net 2 "/12Vext") (net 3 "VCC") (net 4 "D0") (net 5 "SIG")
  (net 6 "Old"))"#;
    let pro = r#"{"net_settings": {
      "classes": [{"name": "Default"}, {"name": "power"}, {"name": "data"},
                  {"name": "legacy", "nets": ["Old"]}],
      "netclass_assignments": {"VCC": ["data", "power"]},
      "netclass_patterns": [
        {"netclass": "power", "pattern": "GND"},
        {"netclass": "power", "pattern": "/12V*"},
        {"netclass": "power", "pattern": "VCC"},
        {"netclass": "data", "pattern": "D?"},
        {"netclass": "data", "pattern": "^S[0-9]+$"}]}}"#;
    let files: HashMap<&str, &str> = [("demo.kicad_pro", pro), ("demo.kicad_pcb", pcb)].into();
    let d =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).map(|s| (*s).to_owned()))
            .expect("project");
    let board = d.board.as_ref().expect("board");
    let class = |name: &str| {
        board
            .nets
            .iter()
            .find(|n| n.name == name)
            .and_then(|n| n.class.as_deref())
    };
    assert_eq!(class("GND"), Some("power"));
    assert_eq!(class("/12Vext"), Some("power"));
    // The assignment wins over the pattern; of several classes the first is kept.
    assert_eq!(class("VCC"), Some("data"));
    assert_eq!(class("D0"), Some("data"));
    assert_eq!(class("SIG"), None);
    assert_eq!(class("Old"), Some("legacy"));
    assert!(
        d.diagnostics
            .iter()
            .any(|x| x.message.contains("regular expressions")),
        "{:?}",
        d.diagnostics
    );
}
