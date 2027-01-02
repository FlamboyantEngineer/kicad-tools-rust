//! Which files a project uses, and projects read from bytes.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::Arc;

use kicad_tools::{
    ProjectFiles, project_files, read_project_from, read_project_sheets_from, read_project_with,
    sch::sheet_files,
};

const PCB: &str = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) (gr_text "board" (at 0 0) (layer "F.SilkS")))"#;

/// A sheet that places others, by the names it gives them.
fn sheet(id: char, children: &[&str]) -> String {
    let part = |n: usize| id.to_string().repeat(n);
    let id = format!(
        "{}-{}-{}-{}-{}",
        part(8),
        part(4),
        part(4),
        part(4),
        part(12)
    );
    let children = children.iter().enumerate().map(|(i, file)| {
        format!(
            r#"(sheet (at {i} 0) (size 1 1) (uuid "00000000-0000-0000-0000-00000000000{i}")
               (property "Sheetname" "S{i}" (at 0 0 0)) (property "Sheetfile" "{file}" (at 0 0 0)))"#
        )
    });
    let children: String = children.collect();
    format!(r#"(kicad_sch (version 20250114) (uuid "{id}") {children})"#)
}

struct Disk(BTreeMap<String, Arc<[u8]>>);

impl Disk {
    fn new(files: &[(&str, &str)]) -> Self {
        let files = files
            .iter()
            .map(|(name, text)| ((*name).to_owned(), text.as_bytes().into()));
        Self(files.collect())
    }

    /// The files found without reading the project, which must be those that reading it uses.
    fn files(&self, name: &str) -> ProjectFiles {
        let found = project_files(
            name,
            self.0
                .get(&format!("{}.kicad_pro", name.rsplit_once('.').unwrap().0))
                .map(|bytes| &**bytes),
            |path| self.0.contains_key(path),
            |path| {
                let text = std::str::from_utf8(self.0.get(path)?).unwrap();
                Some(sheet_files(text))
            },
        );
        let read = read_project_from(name, &mut self.0.clone()).unwrap();
        assert_eq!(read.design.source.board_file, found.board);
        let sheets = read.design.schematic.iter().flat_map(|s| &s.sheets);
        let sheets: BTreeSet<&str> = sheets.map(|s| s.file_name.as_str()).collect();
        assert_eq!(sheets, found.sheets.iter().map(String::as_str).collect());
        let used = found.sheets.iter().chain(&found.board);
        for file in used {
            assert!(read.read.contains(file), "{file} in {:?}", read.read);
        }
        for file in &found.missing {
            assert!(read.missing.contains(file), "{file} in {:?}", read.missing);
        }
        found
    }
}

/// KT-PROJECT-1.7
#[test]
fn a_project_tells_its_board_and_its_sheets() {
    let disk = Disk::new(&[
        ("demo.kicad_pro", "{}"),
        ("demo.kicad_pcb", PCB),
        ("other.kicad_pcb", PCB),
        ("other.kicad_sch", &sheet('9', &[])),
        (
            "demo.kicad_sch",
            &sheet('1', &["sheets/a.kicad_sch", "gone.kicad_sch"]),
        ),
        // Its own folder first, then the project's by its variable, and one that is there already.
        (
            "sheets/a.kicad_sch",
            &sheet(
                '2',
                &["b.kicad_sch", "${KIPRJMOD}/c.kicad_sch", "B.kicad_sch"],
            ),
        ),
        ("sheets/b.kicad_sch", &sheet('3', &[])),
        ("c.kicad_sch", &sheet('4', &["sheets/b.kicad_sch"])),
    ]);
    for name in ["demo.kicad_pro", "demo.kicad_pcb", "demo.kicad_sch"] {
        let files = disk.files(name);
        assert_eq!(files.board.as_deref(), Some("demo.kicad_pcb"));
        let sheets = [
            "demo.kicad_sch",
            "sheets/a.kicad_sch",
            "sheets/b.kicad_sch",
            "c.kicad_sch",
        ];
        assert_eq!(files.sheets, sheets);
        assert_eq!(files.missing, ["gone.kicad_sch"]);
    }
}

/// KT-PROJECT-1.7
#[test]
fn a_project_in_a_folder_and_one_with_half_its_files() {
    let child = sheet('2', &[]);
    let root = sheet('1', &["../shared/x.kicad_sch"]);
    let disk = Disk::new(&[
        ("boards/demo/demo.kicad_sch", root.as_str()),
        ("boards/shared/x.kicad_sch", child.as_str()),
        ("lone.kicad_pcb", PCB),
    ]);
    let files = disk.files("boards/demo/demo.kicad_pro");
    assert_eq!(files.board, None);
    assert_eq!(
        files.sheets,
        ["boards/demo/demo.kicad_sch", "boards/shared/x.kicad_sch"]
    );
    assert_eq!(files.missing, [""; 0]);

    let files = disk.files("lone.kicad_pcb");
    assert_eq!(files.board.as_deref(), Some("lone.kicad_pcb"));
    assert_eq!(files.sheets, [""; 0]);
    assert_eq!(files.missing, ["lone.kicad_sch"]);
}

/// KT-PROJECT-1.7, KT-PROJECT-2.1
#[test]
fn listed_top_level_sheets_are_the_sheets() {
    let project = r#"{"schematic": {"top_level_sheets": [
        {"filename": "one.kicad_sch", "name": "One"}, {"filename": "two.kicad_sch", "name": "Two"}]}}"#;
    let (one, two, own) = (
        sheet('1', &[]),
        sheet('2', &["three.kicad_sch"]),
        sheet('4', &[]),
    );
    let three = sheet('3', &[]);
    let mut files = vec![
        ("demo.kicad_pro", project),
        ("one.kicad_sch", one.as_str()),
        ("two.kicad_sch", two.as_str()),
        ("three.kicad_sch", three.as_str()),
        ("demo.kicad_sch", own.as_str()),
    ];
    let found = Disk::new(&files).files("demo.kicad_pro");
    assert_eq!(
        found.sheets,
        ["one.kicad_sch", "two.kicad_sch", "three.kicad_sch"]
    );
    // A renamed project: neither is there.
    files.drain(1..3);
    let found = Disk::new(&files).files("demo.kicad_pro");
    assert_eq!(found.sheets, ["demo.kicad_sch"]);
    assert_eq!(found.missing, ["one.kicad_sch", "two.kicad_sch"]);
}

/// KT-PROJECT-1.6
#[test]
fn bytes_read_as_text_does() {
    let root = sheet('1', &["a.kicad_sch"]);
    let child = sheet('2', &[]);
    let disk = Disk::new(&[
        ("demo.kicad_pcb", PCB),
        ("demo.kicad_sch", root.as_str()),
        ("a.kicad_sch", child.as_str()),
    ]);
    let read = read_project_from("demo.kicad_pro", &mut disk.0.clone()).unwrap();
    let text = read_project_with("demo.kicad_pro", |path| {
        let bytes = disk.0.get(path)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    });
    assert_eq!(read.design, text.unwrap());
}

/// KT-PROJECT-1.6
#[test]
fn bytes_that_are_no_text_are_replaced_and_told() {
    let mut pcb = PCB.as_bytes().to_vec();
    let at = PCB.find("board\"").unwrap();
    pcb[at] = 0xb5;
    let mut files = BTreeMap::from([("demo.kicad_pcb".to_owned(), pcb)]);
    let read = read_project_from("demo.kicad_pcb", &mut files);
    let design = read.unwrap().design;
    let told = design
        .diagnostics
        .iter()
        .find(|d| d.code == "kicad.project.invalid-text");
    assert!(told.unwrap().message.contains("demo.kicad_pcb"));
    assert_eq!(design.board.unwrap().texts[0].text.text, "\u{fffd}oard");
}

/// KT-PROJECT-1.6, KT-PROJECT-3.2
#[test]
fn a_sheet_that_cannot_be_loaded_is_not_missing() {
    let root = sheet('1', &["a.kicad_sch", "b.kicad_sch"]);
    let mut disk = |path: &str| match path {
        "demo.kicad_sch" => Ok(Some(root.clone().into_bytes())),
        "a.kicad_sch" => Err(io::ErrorKind::PermissionDenied.into()),
        _ => Ok(None),
    };
    let read = read_project_from("demo.kicad_sch", &mut disk);
    let read = read.unwrap();
    assert_eq!(read.read, ["demo.kicad_sch"]);
    assert_eq!(
        read.missing,
        [
            "a.kicad_sch",
            "b.kicad_sch",
            "demo.kicad_dru",
            "demo.kicad_pcb",
            "demo.kicad_pro"
        ]
    );
    let codes = read.design.diagnostics.iter().map(|d| d.code.as_str());
    let mut codes: Vec<&str> = codes.filter(|c| c.starts_with("kicad.sch")).collect();
    codes.sort_unstable();
    assert_eq!(
        codes,
        ["kicad.sch.missing-sheet", "kicad.sch.unreadable-sheet"]
    );
}

/// KT-PROJECT-1.8
#[test]
fn the_sheets_alone_do_not_ask_for_the_board() {
    let asked = RefCell::new(Vec::new());
    let root = sheet('1', &[]);
    let mut disk = |path: &str| {
        asked.borrow_mut().push(path.to_owned());
        Ok((path == "demo.kicad_sch").then(|| root.clone().into_bytes()))
    };
    let read = read_project_sheets_from("demo.kicad_pcb", &mut disk);
    let read = read.unwrap();
    assert_eq!(asked.take(), ["demo.kicad_pro", "demo.kicad_sch"]);
    assert!(read.design.board.is_none());
    assert_eq!(read.design.source.board_file, None);
    // The board was not looked for, so nothing is said of it.
    assert!(
        read.design.diagnostics.is_empty(),
        "{:?}",
        read.design.diagnostics
    );

    let none = read_project_sheets_from("demo.kicad_pcb", &mut |_: &str| Ok(None));
    assert!(none.is_err());
}

#[test]
fn a_project_gives_the_file_versions_of_its_sheets_and_of_its_board() {
    let mut files = HashMap::from([
        (
            "a.kicad_sch".to_owned(),
            r#"(kicad_sch (version 20250114) (uuid "r") (paper "A4"))"#
                .as_bytes()
                .into(),
        ),
        (
            "a.kicad_pcb".to_owned(),
            r#"(kicad_pcb (version 20221018) (generator "pcbnew"))"#
                .as_bytes()
                .into(),
        ),
    ]) as HashMap<String, Arc<[u8]>>;
    let source = read_project_from("a.kicad_pro", &mut files)
        .unwrap()
        .design
        .source;
    assert_eq!(source.version.as_deref(), Some("20250114"));
    assert_eq!(source.board_version.as_deref(), Some("20221018"));
}
