//! Which designs there are among many files, and opening them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;

use ecad_model::files::{FoundDesign, FoundKind, SourceFiles};
use kicad_tools::{DesignOptions, find_designs, find_designs_with, open_design, read_project_from};

const PCB: &str = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal)))"#;
const FOOTPRINT: &str = r#"(footprint "Copy" (layer "F.Cu"))"#;

fn sheet(children: &[&str]) -> String {
    let children: Vec<String> = children
        .iter()
        .enumerate()
        .map(|(i, file)| {
            format!(
                r#"(sheet (at {i} 0) (size 1 1) (uuid "00000000-0000-0000-0000-00000000000{i}")
                   (property "Sheetname" "S{i}") (property "Sheetfile" "{file}"))"#
            )
        })
        .collect();
    let children = children.concat();
    format!(
        r#"(kicad_sch (version 20250114) (uuid "11111111-1111-1111-1111-111111111111") {children})"#
    )
}

fn disk(files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    let files = files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec()));
    files.collect()
}

fn find(files: &mut BTreeMap<String, Vec<u8>>) -> Vec<FoundDesign> {
    let paths: Vec<String> = files.keys().cloned().collect();
    find_designs(&paths, files)
}

fn summary(found: &[FoundDesign]) -> Vec<(FoundKind, &str, Vec<&str>)> {
    let found = found.iter();
    found
        .map(|d| {
            (
                d.kind,
                d.path.as_str(),
                d.files.iter().map(String::as_str).collect(),
            )
        })
        .collect()
}

/// KT-DESIGNS-1.1, KT-DESIGNS-1.2, KT-DESIGNS-1.3, KT-DESIGNS-1.4
#[test]
fn a_folder_of_everything_gives_each_design_once() {
    let (top, root) = (sheet(&["sub/Child.kicad_sch"]), sheet(&["A.kicad_sch"]));
    let mut files = disk(&[
        ("z/amp.kicad_pro", "{}"),
        ("z/amp.kicad_pcb", PCB),
        ("z/amp.kicad_sch", &top),
        ("z/sub/child.kicad_sch", &sheet(&[])),
        ("z/_autosave-amp.kicad_pcb", PCB),
        ("z/amp-backups/amp.kicad_pro", "{}"),
        // Read before the sheet that places it.
        ("b/a.kicad_sch", &sheet(&[])),
        ("b/root.kicad_sch", &root),
        ("c/board.kicad_pcb", PCB),
        ("c/board.kicad_sch", &sheet(&["more.kicad_sch"])),
        ("c/more.kicad_sch", &sheet(&[])),
        ("lib/R.pretty/R1.kicad_mod", FOOTPRINT),
        ("lib/R.pretty/R2.kicad_mod", FOOTPRINT),
        ("lib/loose.kicad_mod", FOOTPRINT),
        ("lib/parts.kicad_sym", "(kicad_symbol_lib)"),
        ("lib/sym-lib-table", "(sym_lib_table)"),
        ("other/Main.PcbDoc", ""),
        ("notes.txt", ""),
    ]);
    let found = find(&mut files);
    assert_eq!(
        summary(&found),
        [
            (
                FoundKind::Project,
                "z/amp.kicad_pro",
                vec![
                    "z/amp.kicad_pcb",
                    "z/amp.kicad_sch",
                    "z/sub/child.kicad_sch"
                ]
            ),
            (
                FoundKind::WithoutProject,
                "b/root.kicad_sch",
                vec!["b/root.kicad_sch", "b/a.kicad_sch"]
            ),
            (
                FoundKind::WithoutProject,
                "c/board.kicad_pcb",
                vec!["c/board.kicad_pcb", "c/board.kicad_sch", "c/more.kicad_sch"]
            ),
            (
                FoundKind::Library,
                "lib/R.pretty",
                vec!["lib/R.pretty/R1.kicad_mod", "lib/R.pretty/R2.kicad_mod"]
            ),
            (
                FoundKind::Document,
                "lib/loose.kicad_mod",
                vec!["lib/loose.kicad_mod"]
            ),
            (
                FoundKind::Library,
                "lib/parts.kicad_sym",
                vec!["lib/parts.kicad_sym"]
            ),
        ]
    );
    let names: Vec<_> = found.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "amp",
            "root.kicad_sch",
            "board.kicad_pcb",
            "R.pretty",
            "loose.kicad_mod",
            "parts.kicad_sym"
        ]
    );
}

/// KT-DESIGNS-1.1
#[test]
fn sheets_that_place_each_other_are_one_design() {
    let mut files = disk(&[
        ("a.kicad_sch", &sheet(&["b.kicad_sch"])),
        ("b.kicad_sch", &sheet(&["a.kicad_sch"])),
    ]);
    let found = find(&mut files);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].files.len(), 2);
}

/// KT-DESIGNS-1.5
#[test]
fn a_program_can_keep_the_names_of_the_sheets() {
    let paths = ["p/x.kicad_pro", "p/Top.kicad_sch", "p/x.kicad_pcb"];
    let asked = RefCell::new(Vec::new());
    let found = find_designs_with(
        &paths,
        |path| {
            asked.borrow_mut().push(path.to_owned());
            Some(r#"{"schematic": {"top_level_sheets": [{"filename": "top.kicad_sch"}]}}"#)
        },
        |path| {
            asked.borrow_mut().push(path.to_owned());
            Some(Vec::<String>::new())
        },
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].files, ["p/x.kicad_pcb", "p/Top.kicad_sch"]);
    assert_eq!(*asked.borrow(), ["p/x.kicad_pro", "p/Top.kicad_sch"]);
}

/// KT-DESIGNS-1.6
#[test]
fn a_locked_sheet_is_still_part_of_its_design() {
    let top = sheet(&["child.kicad_sch"]);
    let mut files = |path: &str| match path {
        "x.kicad_pro" => Ok(Some(b"{}".to_vec())),
        "x.kicad_sch" => Ok(Some(top.clone().into_bytes())),
        _ => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
    };
    let found = find_designs(
        &["x.kicad_pro", "x.kicad_sch", "child.kicad_sch"],
        &mut files,
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].files, ["x.kicad_sch", "child.kicad_sch"]);
}

/// KT-DESIGNS-2.1, KT-DESIGNS-2.2
#[test]
fn what_was_found_opens_with_its_reader() {
    let mut files = disk(&[
        ("d/x.kicad_pro", "{}"),
        ("d/x.kicad_pcb", PCB),
        ("d/x.kicad_sch", &sheet(&["gone.kicad_sch"])),
        ("p.pretty/A.kicad_mod", FOOTPRINT),
        ("p.pretty/Bad.kicad_mod", "(footprint"),
        ("q/one.kicad_mod", "(footprint \"C\" (descr \"\u{fffd}\"))"),
        ("s.kicad_sym", r#"(kicad_symbol_lib (symbol "U"))"#),
    ]);
    let found = find(&mut files);
    let all = DesignOptions::default();
    let mut open = |path: &str, options: &DesignOptions| {
        let found = found.iter().find(|d| d.path == path).unwrap();
        open_design(found, &mut files, options).unwrap()
    };
    let project = open("d/x.kicad_pro", &all);
    assert_eq!(
        project.design.source.board_file.as_deref(),
        Some("d/x.kicad_pcb")
    );
    assert_eq!(
        project.read,
        ["d/x.kicad_pcb", "d/x.kicad_pro", "d/x.kicad_sch"]
    );
    assert!(project.missing.contains(&"d/gone.kicad_sch".to_owned()));
    let sheets = DesignOptions {
        board: false,
        ..all.clone()
    };
    let project = open("d/x.kicad_pro", &sheets);
    assert!(project.design.board.is_none());
    assert!(!project.read.contains(&"d/x.kicad_pcb".to_owned()));

    let library = open("p.pretty", &all);
    assert_eq!(library.design.footprints.len(), 1);
    assert_eq!(library.design.footprints[0].components[0].footprint, "A");
    assert_eq!(
        library.design.diagnostics[0].file.as_deref(),
        Some("p.pretty/Bad.kicad_mod")
    );
    assert_eq!(library.read.len(), 2);
    assert_eq!(open("q/one.kicad_mod", &all).design.footprints.len(), 1);
    let symbols = open("s.kicad_sym", &all);
    assert_eq!(symbols.design.symbols.len(), 1);
    assert_eq!(symbols.read, ["s.kicad_sym"]);
}

/// KT-DESIGNS-2.1, KT-DESIGNS-2.3, KT-TABLE-5.1
#[test]
fn a_folder_reports_parse_errors_before_read_errors() {
    const LOCKED: &str = "x.pretty/Locked.kicad_mod";
    const MISSING: &str = "x.pretty/Missing.kicad_mod";
    const WRONG: &str = "x.pretty/Wrong.kicad_mod";
    let (a, z) = ("x.pretty/A.kicad_mod", "x.pretty/Z.kicad_mod");
    let mut files = |path: &str| match path {
        LOCKED => Err(io::Error::other("locked")),
        MISSING => Ok(None),
        WRONG => Ok(Some(b"(footprint".to_vec())),
        _ => Ok(Some(FOOTPRINT.as_bytes().to_vec())),
    };
    let found = find_designs(&[z, a, LOCKED, MISSING, WRONG], &mut files);
    let opened = open_design(&found[0], &mut files, &DesignOptions::default()).unwrap();
    assert_eq!(opened.read, [a, WRONG, z]);
    assert_eq!(opened.missing, [LOCKED, MISSING]);
    let names = opened
        .design
        .footprints
        .iter()
        .map(|board| board.components[0].footprint.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["A", "Z"]);
    let notes = &opened.design.diagnostics;
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .all(|note| note.code == "kicad.lib.unreadable-footprint")
    );
    assert_eq!(notes[0].file.as_deref(), Some(WRONG));
    assert_eq!(notes[1].file.as_deref(), Some(LOCKED));
    assert_eq!(notes[1].message, "Locked.kicad_mod: locked");
}

/// KT-DESIGNS-2.1: a folder before the name changes the paths only.
#[test]
fn a_project_is_the_same_design_in_any_folder() {
    let read = |name: &str| std::fs::read(format!("docs/samples/sensor-module.{name}")).unwrap();
    let mut files = BTreeMap::new();
    for ending in ["kicad_pro", "kicad_pcb", "kicad_sch"] {
        files.insert(format!("a/b/sensor-module.{ending}"), read(ending));
        files.insert(format!("sensor-module.{ending}"), read(ending));
    }
    let found = find(&mut files);
    let mut below = open_design(&found[0], &mut files, &DesignOptions::default())
        .unwrap()
        .design;
    let mut top = read_project_from("sensor-module.kicad_pro", &mut files)
        .unwrap()
        .design;
    let sheets = &mut below.schematic.as_mut().unwrap().sheets;
    assert_eq!(sheets[0].file_name, "a/b/sensor-module.kicad_sch");
    "sensor-module.kicad_sch".clone_into(&mut sheets[0].file_name);
    assert_eq!(below.schematic, top.schematic);
    for design in [&mut below, &mut top] {
        design.source.board_file = None;
    }
    assert_eq!(below.board, top.board);
}

/// KT-DESIGNS-2.3
#[test]
fn errors_name_the_file() {
    let mut files = disk(&[
        ("a/p.pretty/X.kicad_mod", FOOTPRINT),
        ("a/s.kicad_sym", "(other)"),
    ]);
    let found = find(&mut files);
    let options = DesignOptions::default();
    let wrong = open_design(&found[1], &mut files, &options).unwrap_err();
    assert!(
        matches!(wrong, kicad_tools::Error::NotKicad { .. }),
        "{wrong}"
    );
    let mut locked = |_: &str| -> io::Result<Option<Vec<u8>>> { Err(io::Error::other("locked")) };
    let locked: &mut dyn SourceFiles = &mut locked;
    let library = open_design(&found[0], locked, &options).unwrap();
    assert_eq!(
        library.design.diagnostics[0].code,
        "kicad.lib.unreadable-footprint"
    );
    assert_eq!(library.missing, ["a/p.pretty/X.kicad_mod"]);
    let gone = open_design(&found[1], &mut BTreeMap::<String, Vec<u8>>::new(), &options);
    assert_eq!(
        gone.unwrap_err().to_string(),
        "cannot read a/s.kicad_sym: entity not found"
    );
}

/// KT-DESIGNS-2.1, KT-DESIGNS-1.4: files whose names differ in case from what the design says, which Windows allows.
#[test]
fn files_in_another_case_are_read() {
    let mut files = disk(&[
        ("d/Amp.kicad_pro", "{}"),
        ("d/amp.kicad_pcb", PCB),
        ("d/AMP.kicad_sch", &sheet(&["Sub/Power.kicad_sch"])),
        ("d/sub/power.kicad_sch", &sheet(&[])),
    ]);
    let found = find(&mut files);
    assert_eq!(found.len(), 1);
    let opened = open_design(&found[0], &mut files, &DesignOptions::default()).unwrap();
    assert_eq!(
        opened.read,
        [
            "d/AMP.kicad_sch",
            "d/Amp.kicad_pro",
            "d/amp.kicad_pcb",
            "d/sub/power.kicad_sch"
        ]
    );
    let design = opened.design;
    assert_eq!(design.diagnostics, []);
    assert_eq!(design.source.board_file.as_deref(), Some("d/amp.kicad_pcb"));
    let schematic = design.schematic.unwrap();
    let names: Vec<_> = schematic
        .sheets
        .iter()
        .map(|s| s.file_name.as_str())
        .collect();
    assert_eq!(names, ["d/AMP.kicad_sch", "d/sub/power.kicad_sch"]);
    assert_eq!(schematic.instances.len(), 2);
}

/// KT-DESIGNS-2.2
#[test]
fn a_listed_sheet_skips_the_board_even_with_a_different_ending() {
    let mut files = disk(&[
        (
            "p.kicad_pro",
            r#"{"schematic":{"top_level_sheets":[{"filename":"top.sch"}]}}"#,
        ),
        ("top.sch", &sheet(&[])),
        ("p.kicad_pcb", "damaged"),
        ("p.kicad_dru", "(version 1)"),
    ]);
    let found = find(&mut files);
    let options = DesignOptions {
        board: false,
        ..DesignOptions::default()
    };
    let opened = open_design(&found[0], &mut files, &options).unwrap();
    assert_eq!(opened.read, ["p.kicad_pro", "top.sch"]);
    assert!(opened.design.board.is_none());
    let schematic = opened.design.schematic.unwrap();
    assert_eq!(schematic.sheets[0].file_name, "top.sch");
    let whole = open_design(&found[0], &mut files, &DesignOptions::default()).unwrap();
    assert!(whole.design.board.is_none() && whole.design.schematic.is_some());
    let mut notes = whole.design.diagnostics.iter();
    assert!(notes.any(|d| d.code == "kicad.pcb.unreadable-board"));
}

/// KT-DESIGNS-2.2
#[test]
fn a_board_alone_is_read_whatever_is_asked_for() {
    let mut files = disk(&[("x.kicad_pcb", PCB)]);
    let found = find(&mut files);
    let options = DesignOptions {
        board: false,
        ..DesignOptions::default()
    };
    let opened = open_design(&found[0], &mut files, &options).unwrap();
    assert!(opened.design.board.is_some());

    // Discovery can outlive a change to the file set.
    files.insert("x.kicad_sch".to_owned(), sheet(&[]).into_bytes());
    let opened = open_design(&found[0], &mut files, &options).unwrap();
    assert_eq!(opened.read, ["x.kicad_sch"]);
    let found = find(&mut files);
    files.remove("x.kicad_sch");
    let opened = open_design(&found[0], &mut files, &options).unwrap();
    assert_eq!(opened.read, ["x.kicad_pcb"]);
    assert!(opened.design.board.is_some());
}

/// KT-DESIGNS-1.1, KT-DESIGNS-2.1
#[test]
fn a_sheet_outside_the_projects_hierarchy_opens_by_its_own_path() {
    let mut files = disk(&[
        (
            "p.kicad_pro",
            r#"{"schematic":{"top_level_sheets":[{"filename":"top.sch"}]}}"#,
        ),
        ("p.kicad_pcb", PCB),
        ("top.sch", &sheet(&[])),
        ("p.kicad_sch", &sheet(&["sub/Child.kicad_sch"])),
        ("sub/child.kicad_sch", &sheet(&[])),
    ]);
    let found = find(&mut files);
    assert_eq!(
        summary(&found),
        [
            (
                FoundKind::Project,
                "p.kicad_pro",
                vec!["p.kicad_pcb", "top.sch"]
            ),
            (
                FoundKind::WithoutProject,
                "p.kicad_sch",
                vec!["p.kicad_sch", "sub/child.kicad_sch"]
            ),
        ]
    );
    let options = DesignOptions::default();
    let project = open_design(&found[0], &mut files, &options).unwrap().design;
    assert!(project.board.is_some());
    assert_eq!(project.schematic.unwrap().sheets[0].file_name, "top.sch");

    let loose = open_design(&found[1], &mut files, &options).unwrap();
    assert_eq!(loose.read, found[1].files);
    assert!(loose.design.board.is_none());
    let sheets = loose.design.schematic.unwrap().sheets;
    assert_eq!(sheets[0].file_name, "p.kicad_sch");
    assert_eq!(sheets[1].file_name, "sub/child.kicad_sch");
}

/// KT-DESIGNS-2.4, KT-EMBED-1.8
#[test]
fn model_options_apply_to_loose_and_library_footprints() {
    use ecad_model::board::ModelSource;
    let fp = r#"(footprint "F" (model "kicad-embed://body.step")
        (embedded_files (file (name "body.step") (type model) (data |KLUv/SAf+QAASVNPLTEwMzAzLTIxOwpFTkQtSVNPLTEwMzAzLTIxOw==|))))"#;
    let mut files = disk(&[
        ("a.pretty/body.kicad_mod", fp),
        ("loose.kicad_mod", fp),
        ("wrapped.kicad_mod", &format!("(kicad_footprint_lib {fp})")),
    ]);
    let found = find(&mut files);
    assert_eq!(found.len(), 3);
    let mut options = DesignOptions::default();
    for item in &found {
        for packed in [true, false] {
            options.read.embedded_models = !packed;
            let opened = open_design(item, &mut files, &options).unwrap();
            let model = &opened.design.footprints[0].components[0].models[0];
            assert_eq!(
                matches!(model.source, ModelSource::Path { .. }),
                packed,
                "{}",
                item.path
            );
            assert_eq!(opened.design.diagnostics, []);
        }
    }
}
