//! Limits and texts that boards and schematics share.

use kicad_tools::{read_board, read_schematic_with};

/// CX8-11, KT-LIMIT-2.1.
#[test]
fn many_unknown_words_share_one_diagnostic() {
    let items: Vec<String> = (0..20_000).map(|i| format!("(blorp{i} 1)")).collect();
    let items = items.concat();
    let board = read_board(
        "b.kicad_pcb",
        &format!("(kicad_pcb (version 20241229) {items})"),
    );
    let sheet = read_schematic_with(
        "s.kicad_sch",
        &format!("(kicad_sch (version 20250114) {items})"),
        |_| None,
    );
    for design in [board.unwrap(), sheet.unwrap()] {
        let messages: Vec<_> = design.diagnostics.iter().map(|d| &d.message).collect();
        assert_eq!(messages.len(), 9, "{messages:?}");
        assert_eq!(messages[0], "skipped 1 unsupported `blorp0` item(s)");
        assert_eq!(messages[8], "and 19992 more kinds: 19992 item(s)");
    }
}

/// KS8-16, KT-PROJECT-5.2.
#[test]
fn title_block_fields_a_board_does_not_set_are_blank() {
    let board = r#"(kicad_pcb (version 20241229) (title_block (title "") (rev "B"))
        (gr_text "[${TITLE}|${REVISION}|${COMPANY}|${COMMENT3}|${OTHER}]" (at 0 0) (layer "F.SilkS")))"#;
    let design = read_board("b.kicad_pcb", board).unwrap();
    assert_eq!(design.board.unwrap().texts[0].text.text, "[|B|||${OTHER}]");
}

/// FZ8-5, KT-PROJECT-3.8.
#[test]
fn a_schematic_loader_that_answers_by_file_name_ends() {
    let sheet = r#"(kicad_sch (version 20250114) (uuid "1") (sheet (at 0 0) (size 9 9) (uuid "2")
        (property "Sheetname" "f") (property "Sheetfile" "sub/f.kicad_sch")))"#;
    let mut loads = 0;
    let design = read_schematic_with("f.kicad_sch", sheet, |_| {
        loads += 1;
        assert!(loads < 100, "a hundred copies of one sheet");
        Some(sheet.to_owned())
    })
    .unwrap();
    let codes: Vec<_> = design.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["kicad.sch.instance-limit"]);
}
