//! What the readers say in a form that a program can use: files, lines, items and counts, values that were
//! replaced, ids, net classes and options.

use std::collections::BTreeMap;

use ecad_model::board::ModelSource;
use ecad_model::{Design, Diagnostic, Severity};
use kicad_tools::library::{
    LibraryError, LibraryKind, LibraryPlace, SymbolCopy, TableRow, check_name, copy_symbol,
    list_library, put_symbol, read_footprint_folder, read_symbol, simulation, table_rows,
};
use kicad_tools::pcb::hidden_layers;
use kicad_tools::{
    ReadOptions, project_files, read_any_bytes, read_board, read_footprint, read_footprints_with,
    read_project, read_project_from, read_schematic, read_symbol_library,
};

/// A folder of the test's own, removed when it is dropped.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new(name: &str, files: &[(&str, &[u8])]) -> Self {
        let id = std::process::id();
        let root = std::env::temp_dir().join(format!("kicad-tools-reports-{name}-{id}"));
        for (file, bytes) in files {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        Self(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read_files(name: &str, files: &[(&str, &str)]) -> Design {
    let mut files: BTreeMap<String, Vec<u8>> = files
        .iter()
        .map(|(name, text)| ((*name).to_owned(), text.as_bytes().to_vec()))
        .collect();
    read_project_from(name, &mut files).unwrap().design
}

/// Code, file, line, items and count of each.
/// Code, file, line, items and count.
type Place<'a> = (&'a str, &'a str, Option<u32>, Vec<&'a str>, Option<u32>);

fn places(diagnostics: &[Diagnostic]) -> Vec<Place<'_>> {
    let place = |d: &'_ Diagnostic| {
        assert!(d.message.len() > 10, "{d:?}");
    };
    diagnostics.iter().for_each(place);
    diagnostics
        .iter()
        .map(|d| {
            (
                d.code.as_str(),
                d.file.as_deref().unwrap_or(""),
                d.line,
                d.items.iter().map(String::as_str).collect(),
                d.count,
            )
        })
        .collect()
}

/// KT-LIMIT-2.3, KT-LIMIT-2.4
#[test]
fn values_a_board_does_not_mean_are_reported_with_their_place() {
    let board = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
      (footprint "L:R" (layer "F.Cu") (at 10 10)
        (property "Reference" "R1" (at 0 0) (layer "F.SilkS"))
        (pad "1" weird rect (at 0 0) (size 1 1) (layers "F.Cu"))
        (pad "2" smd rect (at abc 0) (size 1 1) (layers "F.Cu"))
        (pad "3" smd rect (at 1 0) (size 1 oops) (layers "F.Cu")))
      (segment (start 0 0) (width 0.2) (layer "F.Cu"))
      (segment (start 0 0) (end 1 0) (width oops) (layer "F.Cu"))
      (segment (start 0 0) (end 9999999 0) (width 0.2) (layer "F.Cu"))
      (via (at 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu")))"#;
    let design = read_board("b.kicad_pcb", board).unwrap();
    let number = "kicad.pcb.invalid-number";
    assert_eq!(
        places(&design.diagnostics),
        [
            (number, "b.kicad_pcb", Some(6), vec!["R1.2"], Some(1)),
            (number, "b.kicad_pcb", Some(11), vec![], Some(1)),
            (number, "b.kicad_pcb", Some(10), vec![], Some(1)),
            (number, "b.kicad_pcb", Some(7), vec!["R1.3"], Some(1)),
            (number, "b.kicad_pcb", Some(9), vec![], Some(1)),
            ("kicad.pcb.skipped", "b.kicad_pcb", Some(8), vec![], Some(1)),
            (
                "kicad.pcb.unknown-value",
                "b.kicad_pcb",
                Some(5),
                vec!["R1.1"],
                Some(1)
            ),
        ],
        "{:#?}",
        design.diagnostics
    );
    let warnings = design.diagnostics.iter();
    let warnings = warnings.filter(|d| d.severity == Severity::Warning);
    assert_eq!(warnings.count(), 6);
    // The rest of the items is read.
    let board = design.board.unwrap();
    assert_eq!(
        (board.pads.len(), board.tracks.len(), board.vias.len()),
        (3, 2, 1)
    );
}

/// KT-LIMIT-2.3, KT-SYMBOL-5.2
#[test]
fn values_a_symbol_does_not_mean_are_reported_once() {
    let symbol = |name: &str| {
        format!(
            r#"(symbol "{name}" (symbol "{name}_1_1"
              (pin banana line (at 0 0 0) (length 2.54) (name "A") (number "1"))
              (pin input wavy (at 0 5 0) (length q) (name "B") (number "2")
                (alternate "C" output line)))
            (symbol "{name}_1_2" (pin input line (at 0 0 0) (length 1) (name "A") (number "1"))))"#
        )
    };
    let library = format!("(kicad_symbol_lib (version 20241209)\n{}\n)", symbol("U"));
    let design = read_symbol_library("l.kicad_sym", &library).unwrap();
    let file = "l.kicad_sym";
    assert_eq!(
        places(&design.diagnostics),
        [
            (
                "kicad.sch.invalid-number",
                file,
                Some(4),
                vec!["U"],
                Some(1)
            ),
            ("kicad.sch.unknown-value", file, Some(4), vec!["U"], Some(1)),
            ("kicad.sch.unknown-value", file, Some(3), vec!["U"], Some(1)),
            ("kicad.sch.unsupported", file, Some(6), vec!["U"], Some(1)),
            ("kicad.sch.unsupported", file, Some(5), vec!["U"], Some(1)),
        ],
        "{:#?}",
        design.diagnostics
    );
    assert_eq!(design.symbols[0].pins.len(), 2);

    // Placed three times, its faults count once, and what a sheet can choose is no loss.
    let placed = r#"(symbol (lib_id "U") (at 0 0 0) (unit 1) (property "Reference" "U1" (at 0 0 0))
        (pin "1" (uuid "p")))"#;
    let sheet = format!(
        "(kicad_sch (version 20250114) (lib_symbols {}) {})",
        symbol("U"),
        placed.repeat(3)
    );
    let mut diagnostics = Vec::new();
    kicad_tools::read_schematic_sheet("s.kicad_sch", &sheet, &mut diagnostics).unwrap();
    let counts: Vec<_> = diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.count))
        .collect();
    assert_eq!(
        counts,
        [
            ("kicad.sch.invalid-number", Some(1)),
            ("kicad.sch.unknown-value", Some(1)),
            ("kicad.sch.unknown-value", Some(1)),
        ]
    );
}

/// KT-LIMIT-2.3
#[test]
fn numbers_as_kicad_writes_them_are_no_faults() {
    let footprint = r#"(footprint "F" (layer "F.Cu")
      (property "Reference" "REF**" (at 0 0 90 unlocked) (layer "F.SilkS"))
      (fp_text user "x" (at 0 0 unlocked) (layer "F.SilkS"))
      (fp_line (start -1e-05 0) (end +1 .5) (width 0.1) (layer "F.SilkS"))
      (pad "1" thru_hole oval (at 0 0) (size 1 2) (drill oval 0.5 1 (offset 0.1 0)) (layers "*.Cu"))
      (pad "2" smd rect (at 0 3) (size 1 2) (drill (offset 0.1 0)) (layers "F.Cu"))
      (model "a.step" (at (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0))))"#;
    assert_eq!(
        read_footprint("f.kicad_mod", footprint)
            .unwrap()
            .diagnostics,
        []
    );
}

/// KT-LIMIT-2.2, KT-LIMIT-2.4, KT-PROJECT-3.2
#[test]
fn each_sheet_reports_for_itself() {
    let root = r#"(kicad_sch (version 20250114) (uuid "r")
      (sheet (at 0 0) (size 1 1) (uuid "a") (property "Sheetname" "A") (property "Sheetfile" "a.kicad_sch"))
      (sheet (at 0 0) (size 1 1) (uuid "b") (property "Sheetname" "B") (property "Sheetfile" "b.kicad_sch"))
      (sheet (at 0 0) (size 1 1) (uuid "c") (property "Sheetname" "C") (property "Sheetfile" "c.kicad_sch"))
      (sheet (at 0 0) (size 1 1) (uuid "d") (property "Sheetname" "D") (property "Sheetfile" "d.kicad_sch")))"#;
    let design = read_files(
        "p.kicad_pro",
        &[
            ("p.kicad_sch", root),
            ("a.kicad_sch", "(kicad_sch (uuid \"1\")\n(blob))"),
            ("b.kicad_sch", "(kicad_sch (uuid \"2\")\n\n(blob) (blob))"),
            ("c.kicad_sch", "(kicad_sch\n(oops"),
        ],
    );
    let mut found = places(&design.diagnostics);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("kicad.project.no-board", "", None, vec![], None),
            ("kicad.sch.missing-sheet", "d.kicad_sch", None, vec![], None),
            ("kicad.sch.skipped", "a.kicad_sch", Some(2), vec![], Some(1)),
            ("kicad.sch.skipped", "b.kicad_sch", Some(3), vec![], Some(2)),
            (
                "kicad.sch.unreadable-sheet",
                "c.kicad_sch",
                Some(2),
                vec![],
                None
            ),
        ]
    );
}

/// KT-PROJECT-1.3, KT-PROJECT-3.2
#[test]
fn a_sheet_that_cannot_be_read_is_reported_once_and_alike() {
    let sheet = |file: &str| {
        format!(
            r#"(kicad_sch (sheet (at 0 0) (size 1 1) (uuid "a") (property "Sheetname" "A") (property "Sheetfile" "{file}")))"#
        )
    };
    // One is a folder, the other has a file where its path has a folder.
    for (child, code) in [
        ("sub", "kicad.sch.unreadable-sheet"),
        ("p.kicad_sch/b.kicad_sch", "kicad.sch.missing-sheet"),
    ] {
        let folder = Folder::new(
            "sheet",
            &[("p.kicad_sch", sheet(child).as_bytes()), ("sub/x", b"")],
        );
        let path = folder.0.join("p.kicad_sch");
        for design in [read_schematic(&path).unwrap(), read_project(&path).unwrap()] {
            let about = design
                .diagnostics
                .iter()
                .filter(|d| d.code.contains(".sch."));
            let about: Vec<_> = about
                .map(|d| (d.code.as_str(), d.file.as_deref()))
                .collect();
            assert_eq!(about, [(code, Some(child))]);
        }
    }
}

/// KT-PROJECT-1.6, KT-PROJECT-1.9, KT-TABLE-5.1
#[test]
fn bytes_that_are_no_utf8_are_replaced_with_one_warning_everywhere() {
    let board =
        b"(kicad_pcb (version 20241229) (gr_text \"10 \xb5F\" (at 0 0) (layer \"F.SilkS\")))";
    let sheet = b"(kicad_sch (text \"10 \xb5F\" (at 0 0 0)))";
    let folder = Folder::new("text", &[("a.kicad_pcb", board), ("s.kicad_sch", sheet)]);
    let from_disk = read_project(&folder.0.join("a.kicad_pcb")).unwrap();
    let mut files = BTreeMap::from([("a.kicad_pcb".to_owned(), board.to_vec())]);
    let from_bytes = read_project_from("a.kicad_pcb", &mut files).unwrap().design;
    assert_eq!(from_disk, from_bytes);

    let sheet = read_schematic(&folder.0.join("s.kicad_sch")).unwrap();
    let footprint = b"(footprint \"C\" (descr \"10 \xb5F\"))";
    let alone = read_any_bytes("C.kicad_mod", footprint).unwrap();
    let library = read_footprint_folder("P.pretty", [("P.pretty/C.kicad_mod", footprint)]);
    assert_eq!(library.footprints.len(), 1);
    for (design, file) in [
        (&from_disk, "a.kicad_pcb"),
        (&sheet, "s.kicad_sch"),
        (&alone, "C.kicad_mod"),
        (&library, "P.pretty/C.kicad_mod"),
    ] {
        let notes = design.diagnostics.iter();
        let notes: Vec<_> = notes
            .filter(|d| d.code == "kicad.project.invalid-text")
            .collect();
        assert_eq!(notes.len(), 1, "{:?}", design.diagnostics);
        assert_eq!(notes[0].file.as_deref(), Some(file));
    }
}

/// KT-FOOTPRINT-2.3
#[test]
fn parts_and_pads_have_ids_of_their_own() {
    let part = |own: &str, path: &str, locked: &str| {
        format!(
            r#"(footprint "R" {locked} (layer "F.Cu") (uuid "{own}") (path "{path}")
              (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (uuid "{own}-p")))"#
        )
    };
    let text = format!(
        "(kicad_pcb (version 20241229) {} {})",
        part("own-1", "/sheet1/sym", ""),
        part("own-2", "/sheet2/sym", "(locked yes)")
    );
    let board = read_board("b.kicad_pcb", &text).unwrap().board.unwrap();
    let ids: Vec<_> = board.components.iter().map(|c| c.id.as_deref()).collect();
    assert_eq!(ids, [Some("own-1"), Some("own-2")]);
    assert!(
        board
            .components
            .iter()
            .all(|c| c.uid.as_deref() == Some("sym"))
    );
    let ids: Vec<_> = board.pads.iter().map(|p| p.id.as_deref()).collect();
    assert_eq!(ids, [Some("own-1-p"), Some("own-2-p")]);
}

/// KT-FOOTPRINT-2.3, KT-FOOTPRINT-2.6, KT-BOARD-1.7
#[test]
fn drawn_items_and_copper_have_ids_and_pads_their_function() {
    let text = r#"(kicad_pcb (version 20241229)
      (footprint "R" (layer "F.Cu") (uuid "part")
        (fp_text user "T" (at 0 0) (layer "F.SilkS") (uuid "text"))
        (fp_line (start 0 0) (end 1 0) (layer "F.SilkS") (uuid "line"))
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (pinfunction "SDA") (uuid "pad"))
        (pad "2" smd rect (at 2 0) (size 1 1) (layers "F.Cu") (pinfunction "")))
      (gr_circle (center 5 5) (end 6 5) (layer "F.Fab") (uuid "circle"))
      (segment (start 1 1) (end 2 1) (width 0.2) (layer "F.Cu") (uuid "track"))
      (via (at 4 2) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (uuid "via"))
      (via locked (at 5 2) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (tstamp old))
      (zone (layer "F.Cu") (uuid "zone") (polygon (pts (xy 0 0) (xy 9 0) (xy 9 9)))))"#;
    let board = read_board("b.kicad_pcb", text).unwrap().board.unwrap();
    let ids = |ids: Vec<&Option<String>>| -> Vec<String> {
        ids.into_iter()
            .map(|id| id.clone().unwrap_or_default())
            .collect()
    };
    assert_eq!(
        ids(board.graphics.iter().map(|g| &g.id).collect()),
        ["line", "circle"]
    );
    assert_eq!(ids(board.texts.iter().map(|t| &t.id).collect()), ["text"]);
    assert_eq!(ids(board.tracks.iter().map(|t| &t.id).collect()), ["track"]);
    assert_eq!(
        ids(board.vias.iter().map(|v| &v.id).collect()),
        ["via", "old"]
    );
    assert_eq!(ids(board.zones.iter().map(|z| &z.id).collect()), ["zone"]);
    let functions: Vec<_> = board.pads.iter().map(|p| p.function.as_deref()).collect();
    assert_eq!(functions, [Some("SDA"), None]);
}

/// KT-PROJECT-2.3, KT-PROJECT-2.5, KT-PROJECT-7.2
#[test]
fn net_names_with_escapes_find_their_settings() {
    let board = r#"(kicad_pcb (version 20241229) (net 1 "/A{slash}B") (net 2 "/C"))"#;
    let settings = |key: &str, value: &str| {
        format!(
            r#"{{"net_settings": {{"{key}": {value}, "net_colors": {{"/A{{slash}}B": "rgb(9, 9, 9)"}}}}}}"#
        )
    };
    for (key, value) in [
        ("netclass_assignments", r#"{"/A{slash}B": "HS"}"#),
        (
            "netclass_patterns",
            r#"[{"pattern": "/A{slash}*", "netclass": "HS"}]"#,
        ),
        ("classes", r#"[{"name": "HS", "nets": ["/A{slash}B"]}]"#),
    ] {
        let project = settings(key, value);
        let files = [("p.kicad_pro", project.as_str()), ("p.kicad_pcb", board)];
        let design = read_files("p.kicad_pro", &files);
        let codes = design.diagnostics.iter().map(|d| d.code.as_str());
        assert_eq!(codes.collect::<Vec<_>>(), ["kicad.project.no-schematic"]);
        let mut board = design.board.unwrap();
        assert_eq!(board.nets[0].name, "/A/B");
        assert_eq!(board.nets[0].class.as_deref(), Some("HS"), "{key}");
        assert_eq!(board.nets[1].class, None);
        assert_eq!(board.net_display.colors[&0].r, 9);
        let local = r#"{"board": {"hidden_nets": ["/A{slash}B"]}}"#;
        kicad_tools::pcb::apply_ratsnest_settings(&mut board, local);
        assert!(board.net_display.hidden.contains(&0) && !board.net_display.hidden.contains(&1));
    }
}

const CLASSES: &str = r#"{"net_settings": {
    "netclass_assignments": {"D1+": ["HS", "Pair"], "D1-": "HS", "D2+": "HS", "D2-": "HS", "X": "Slow"},
    "netclass_patterns": [{"pattern": "D1*", "netclass": "Wide"}, {"pattern": "*", "netclass": "Default"}]}}"#;
const PAIRS: &str = r#"(kicad_pcb (version 20241229) (net 1 "D1+") (net 2 "D1-") (net 3 "D2+") (net 4 "D2-") (net 5 "X") (net 6 "Y"))"#;

/// KT-PROJECT-2.3
#[test]
fn a_net_keeps_all_its_classes() {
    let files = [("p.kicad_pro", CLASSES), ("p.kicad_pcb", PAIRS)];
    let board = read_files("p.kicad_pro", &files).board.unwrap();
    let classes = |net: usize| board.nets[net].all_classes().collect::<Vec<_>>();
    assert_eq!(classes(0), ["HS", "Pair", "Wide"]);
    assert_eq!(classes(1), ["HS", "Wide"]);
    assert_eq!(classes(4), ["Slow"]);
    assert_eq!(classes(5), ["Default"]);
    assert_eq!(board.nets[4].classes, [""; 0]);
}

/// KT-PROJECT-4.5, KT-PROJECT-4.6, KT-LIMIT-2.4
#[test]
fn rules_within_pairs_and_preferred_delays() {
    let rules = "(version 1)\n\
        (rule pairs (condition \"A.NetClass == 'HS'\")\n\
          (constraint skew (max 0.1mm) (within_diff_pairs)))\n\
        (rule group (condition \"A.NetClass == 'HS'\") (constraint skew (max 1mm)))\n\
        (rule none (condition \"A.NetClass == 'Slow'\") (constraint skew (max 1mm) (within_diff_pairs)))\n\
        (rule delay (constraint length (min 90ps) (opt 100ps) (max 110ps)))\n\
        (rule bad (constraint length (max soon)))";
    let files = [
        ("p.kicad_pro", CLASSES),
        ("p.kicad_pcb", PAIRS),
        ("p.kicad_dru", rules),
    ];
    let design = read_files("p.kicad_pro", &files);
    let board = design.board.unwrap();
    let nets: Vec<_> = board
        .length_rules
        .iter()
        .map(|r| (r.name.as_str(), r.nets.clone(), r.priority))
        .collect();
    let pairs = nets.iter().filter(|(name, ..)| *name == "pairs");
    let mut pairs: Vec<_> = pairs
        .map(|(_, nets, place)| (nets.clone(), *place))
        .collect();
    pairs.sort();
    assert_eq!(pairs, [(vec![0, 1], Some(5)), (vec![2, 3], Some(5))]);
    assert!(nets.contains(&("group", vec![0, 1, 2, 3], Some(4))));
    assert!(nets.contains(&("none", vec![], Some(3))));
    let found = places(&design.diagnostics);
    let code = "kicad.project.unsupported";
    for (line, rule) in [(7, "bad"), (6, "delay"), (5, "none")] {
        let expected = (code, "p.kicad_dru", Some(line), vec![rule], Some(1));
        assert!(found.contains(&expected), "{found:#?}");
    }
}

/// KT-PROJECT-1.10
#[test]
fn lengths_are_left_to_the_host() {
    let text = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) (net 1 "A")
        (footprint "F" (layer "F.Cu") (at 0 0)
          (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "A"))
          (pad "2" smd rect (at 10 0) (size 1 1) (layers "F.Cu") (net 1 "A")))
        (segment (start 0 0) (end 10 0) (width 0.2) (layer "F.Cu") (net 1)))"#;
    let mut board = read_board("b.kicad_pcb", text).unwrap().board.unwrap();
    assert_eq!(board.lengths.nets, []);
    board.update_lengths();
    assert_eq!(board.lengths.nets.len(), 1);
}

/// KT-EMBED-1.8, KT-PROJECT-1.11
#[test]
fn stored_models_stay_packed_when_nobody_wants_them() {
    let text = r#"(footprint "F" (layer "F.Cu") (model "kicad-embed://a.step")
        (embedded_files (file (name "a.step") (type model) (data |AAAA|))))"#;
    let codes = |design: &Design| -> Vec<String> {
        design.diagnostics.iter().map(|d| d.code.clone()).collect()
    };
    let all = read_footprint("f.kicad_mod", text).unwrap();
    assert_eq!(codes(&all), ["kicad.pcb.embedded-model"]);
    assert_eq!(all.diagnostics[0].items, ["F"]);
    let options = ReadOptions::default().without_embedded_models();
    let packed = read_footprints_with("f.kicad_mod", text, &options).unwrap();
    assert_eq!(codes(&packed), Vec::<String>::new());
    let path = "kicad-embed://a.step".to_owned();
    let model = &packed.footprints[0].components[0].models[0];
    assert_eq!(model.source, ModelSource::Path { path });
}

/// KT-PROJECT-7.1
#[test]
fn hidden_layers_of_every_kind() {
    let text = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (2 "B.Cu" signal)
        (5 "F.SilkS" user) (7 "B.SilkS" user) (31 "F.CrtYd" user) (29 "B.CrtYd" user) (35 "F.Fab" user) (39 "User.1" user)))"#;
    let board = read_board("b.kicad_pcb", text).unwrap().board.unwrap();
    let hidden = |bits: &[u32]| {
        let mask = bits.iter().fold(u128::MAX, |mask, bit| mask & !(1 << bit));
        let mask = format!("{mask:032x}");
        let parts = [&mask[..8], &mask[8..16], &mask[16..24], &mask[24..]].join("_");
        let settings = format!(r#"{{"board": {{"visible_layers": "{parts}"}}}}"#);
        let layers = hidden_layers(&board, &settings)?.into_iter();
        Some(
            layers
                .map(kicad_tools::common::layer_name)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(hidden(&[]), Some(vec![]));
    assert_eq!(hidden(&[5]).unwrap(), ["F.SilkS"]);
    assert_eq!(hidden(&[4, 7]).unwrap(), ["In1.Cu", "B.SilkS"]);
    assert_eq!(
        hidden(&[29, 35, 39]).unwrap(),
        ["B.CrtYd", "F.Fab", "User.1"]
    );
    // Old, damaged and missing settings leave the choice to the caller.
    for settings in [
        "{}",
        "no",
        r#"{"board": {"visible_layers": "ffffffff_ffffffaf"}}"#,
    ] {
        assert_eq!(hidden_layers(&board, settings), None, "{settings}");
    }
}

/// KT-PROJECT-1.7
#[test]
fn files_of_a_project_are_found_from_kept_names() {
    let quoted = r#"sub/a "b".kicad_sch"#;
    let names = BTreeMap::from([
        ("p.kicad_sch", vec![quoted, "gone.kicad_sch"]),
        (quoted, vec!["../c.kicad_sch"]),
        ("c.kicad_sch", vec![]),
    ]);
    let found = project_files("p.kicad_pro", None, |_| false, |path| names.get(path));
    assert_eq!(found.sheets, ["p.kicad_sch", quoted, "c.kicad_sch"]);
    assert_eq!(found.missing, ["gone.kicad_sch"]);
    // A source that answers for every path comes to an end.
    let endless = project_files("p.kicad_pro", None, |_| false, |_| Some(["x/y.kicad_sch"]));
    assert!(endless.sheets.len() < 100);
}

/// KT-TABLE-1.2, KT-TABLE-4.1
#[test]
fn a_row_that_is_switched_off_is_told_apart() {
    let row = |name: &str, more: &str| {
        format!(
            r#"(lib (name "{name}")(type "Legacy")(uri "${{KIPRJMOD}}/P.kicad_sym")(options "o")(descr "d"){more})"#
        )
    };
    let at = LibraryPlace {
        project: "demo",
        library: "demo/P.kicad_sym",
        root: None,
    };
    let kind = LibraryKind::Symbol;
    let table = format!(
        "(sym_lib_table (version 7) {})",
        row("P", "(disabled)(hidden)")
    );
    let rows = table_rows(&table, kind).unwrap();
    let TableRow {
        kind: format,
        options,
        description,
        disabled,
        hidden,
        ..
    } = &rows[0];
    assert_eq!(
        (format.as_str(), options.as_str(), description.as_str()),
        ("Legacy", "o", "d")
    );
    assert!(*disabled && *hidden);
    let listed = list_library(Some(&table), kind, &at, |_| None).unwrap();
    assert_eq!((listed.nickname.as_str(), listed.disabled), ("P", true));
    // One that is loaded goes first.
    let table = format!(
        "(sym_lib_table {} {})",
        row("P", "(disabled)"),
        row("Q", "")
    );
    let listed = list_library(Some(&table), kind, &at, |_| None).unwrap();
    assert_eq!((listed.nickname.as_str(), listed.disabled), ("Q", false));
}

/// KT-TABLE-2.6, KT-TABLE-2.8
#[test]
fn refusals_say_what_would_help() {
    assert_eq!(
        check_name("a/b"),
        Err(LibraryError::BadName("a/b".to_owned()))
    );
    let copy = SymbolCopy {
        from: r#"(kicad_symbol_lib (symbol "A") (symbol "B" (extends "A")))"#,
        name: "B",
        into: None,
        new_name: "B",
    };
    let refused = copy_symbol(&copy).unwrap_err();
    let expected = LibraryError::MissingParent {
        symbol: "B".to_owned(),
        parent: "A".to_owned(),
    };
    assert_eq!(refused, expected);
    assert_eq!(
        refused.to_string(),
        "B is derived from A, which has to be in the library first"
    );
}

/// KT-TABLE-2.7
#[test]
fn one_symbol_comes_with_its_own_diagnostics() {
    let text = "(kicad_symbol_lib (version 20241209)\n\
        (symbol \"Clean\")\n\
        (symbol \"Child\" (extends \"Parent\"))\n\n\
        (symbol \"Parent\" (symbol \"Parent_1_1\"\n(blob)))\n)";
    let whole = read_symbol_library("", text).unwrap();
    let read = read_symbol(text, "Child").unwrap();
    assert_eq!(read.item, whole.symbols[1]);
    let lines: Vec<_> = read
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.line))
        .collect();
    assert_eq!(lines, [("kicad.sch.skipped", Some(6))]);
    assert_eq!(read_symbol(text, "Clean").unwrap().diagnostics, []);
}

/// KT-SYMBOL-5.1
#[test]
fn a_model_for_simulation_is_read_from_its_fields() {
    use ecad_model::schematic::{SchSymbol, SimModel, SimNode};
    let node = |name: &str, pin: &str| SimNode {
        name: name.to_owned(),
        pin: Some(pin.to_owned()),
    };
    let model = SimModel {
        name: "OP 1".to_owned(),
        kind: "SUBCKT".to_owned(),
        nodes: vec![node("in+", "1"), node("a \"b\"=c", "A 2"), node("", "3")],
        params: vec![
            ("GAIN".to_owned(), "1e6".to_owned()),
            ("A=B".to_owned(), "in\tout".to_owned()),
            ("DIR".to_owned(), "a b\\".to_owned()),
            ("TXT".to_owned(), "say \"x=1\" now".to_owned()),
        ],
        file: "models/op.lib".to_owned(),
        text: ".subckt".to_owned(),
        ..SimModel::default()
    };
    let symbol = SchSymbol {
        lib_id: "U".to_owned(),
        unit: 1,
        simulation: Some(model.clone()),
        ..SchSymbol::default()
    };
    let library = put_symbol(None, &symbol, false).unwrap().text;
    let read = read_symbol(&library, "U").unwrap().item;
    assert_eq!(read.simulation, None);
    let expected = SimModel {
        text: String::new(),
        ..model
    };
    assert_eq!(simulation(&read), Some(expected));
    assert_eq!(simulation(&SchSymbol::default()), None);
}

/// KT-LIMIT-1.4
#[test]
fn an_error_names_its_cause() {
    use std::error::Error as _;
    // A folder in the place of the board.
    let folder = Folder::new("cause", &[("p.kicad_pcb/x", b"")]);
    let locked = read_project(&folder.0.join("p.kicad_pro")).unwrap_err();
    assert!(locked.source().unwrap().is::<std::io::Error>());
    let damaged = read_board("b", "(kicad_pcb").unwrap_err();
    assert!(
        damaged
            .source()
            .unwrap()
            .is::<kicad_tools::sexpr::ParseError>()
    );
}
