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
fn a_project_without_files_is_an_error() {
    assert!(kicad_tools::read_project_with("none.kicad_pro", |_| None).is_err());
}
