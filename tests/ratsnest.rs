//! What a board and its project say about missing connections (KT-BOARD-2.4, KT-PROJECT-2.5).

use std::collections::HashMap;

use ecad_model::board::{Board, Jumper};
use ecad_model::geometry::{Color, Point};
use ecad_model::ratsnest::Ratsnest;

const TOP: &str = r#"(kicad_pcb (version 20260206) (generator "pcbnew")
  (layers (0 "F.Cu" signal) (2 "B.Cu" signal))"#;

fn pads(numbers: &[(&str, i32)]) -> String {
    let pad = |(number, x): &(&str, i32)| {
        format!(r#"(pad "{number}" smd rect (at {x} 0) (size 1 1) (layers "F.Cu") (net "A"))"#)
    };
    numbers.iter().map(pad).collect()
}

fn read(footprints: &str) -> Board {
    let text = format!("{TOP}\n{footprints})");
    let design = kicad_tools::read_board("demo.kicad_pcb", &text).unwrap();
    assert_eq!(design.diagnostics, []);
    design.board.unwrap()
}

/// The x of both ends of each missing connection, millimetres.
fn open(board: &Board) -> Vec<(f64, f64)> {
    let mm = |p: Point| p.x as f64 / 1e6;
    let lines = Ratsnest::of(board).open;
    lines.iter().map(|c| (mm(c.from), mm(c.to))).collect()
}

#[test]
fn pads_that_a_part_joins_miss_no_connection() {
    let four = pads(&[("1", 0), ("2", 5), ("3", 10), ("3", 15)]);
    let part = |more: &str, x: i32| {
        format!(r#"(footprint "Test:Jumper" (layer "F.Cu") (at {x} 0) {more} {four})"#)
    };
    let b = read(&part("", 0));
    assert_eq!(b.jumpers, []);
    assert_eq!(open(&b), [(0.0, 5.0), (5.0, 10.0), (10.0, 15.0)]);

    let b = read(&part(r#"(jumper_pad_groups ("1" "2") ("9"))"#, 0));
    assert_eq!(open(&b), [(5.0, 10.0), (10.0, 15.0)]);
    let b = read(&part("(duplicate_pad_numbers_are_jumpers yes)", 0));
    assert_eq!(open(&b), [(0.0, 5.0), (5.0, 10.0)]);
    let b = read(&part("(duplicate_pad_numbers_are_jumpers no)", 0));
    assert_eq!(b.jumpers, []);

    // Pads of the part itself, not those of the part before it; and KiCad draws no wire.
    let both = [part("", 100), part(r#"(jumper_pad_groups ("1" "2"))"#, 0)].concat();
    let jumper = Jumper {
        pads: vec![4, 5],
        drawn: false,
    };
    let b = read(&both);
    assert_eq!(b.jumpers, [jumper]);
    assert_eq!(Ratsnest::of(&b).jumpers, []);
}

#[test]
fn a_project_gives_nets_the_colours_of_their_lines() {
    let board = format!(
        "{TOP}\n(footprint \"Test:R\" (layer \"F.Cu\") (at 0 0) {}))",
        pads(&[("1", 0), ("2", 5)])
    );
    let project = r#"{"net_settings": {
        "classes": [{"name": "Default", "pcb_color": "rgb(7, 8, 9)"}],
        "net_colors": {"A": "rgb(10, 20, 30)"}}}"#;
    let mut files: HashMap<&str, &str> = [
        ("demo.kicad_pcb", board.as_str()),
        ("demo.kicad_pro", project),
    ]
    .into();
    let read = |files: &HashMap<&str, &str>| {
        let read = |path: &str| files.get(path).map(|text| (*text).to_owned());
        let design = kicad_tools::read_project_with("demo.kicad_pro", read).unwrap();
        design.board.unwrap().net_display.colors
    };
    assert_eq!(read(&files), [(0, Color::rgba(10, 20, 30, 255))].into());
    let class_only = project.replace(r#""A""#, r#""B""#);
    files.insert("demo.kicad_pro", &class_only);
    assert_eq!(read(&files), [(0, Color::rgba(7, 8, 9, 255))].into());
}
