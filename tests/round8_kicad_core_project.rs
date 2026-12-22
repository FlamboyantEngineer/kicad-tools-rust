//! Projects whose files are renamed, damaged or endless.

use std::collections::HashMap;
use std::path::PathBuf;

use ecad_model::Design;
use kicad_tools::{Error, read_project, read_project_with};

const PCB: &str = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) (gr_text "${V}" (at 0 0) (layer "F.SilkS")))"#;
const SCH: &str = r#"(kicad_sch (version 20250114) (uuid "11111111-1111-1111-1111-111111111111") (text "hello" (at 1 1 0)))"#;

fn codes(design: &Design) -> Vec<&str> {
    design.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

fn project(files: &[(&str, &str)], name: &str) -> Result<Design, Error> {
    let files: HashMap<&str, &str> = files.iter().copied().collect();
    read_project_with(name, |path| files.get(path).map(|t| (*t).to_owned()))
}

/// A folder of its own for one test, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("round8-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `text` with one Latin-1 byte in place of its first `e`, so that it is not UTF-8.
fn latin1(text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    let at = bytes.iter().position(|b| *b == b'e').unwrap();
    bytes[at] = 0xb5;
    bytes
}

fn top_level(file: &str) -> String {
    format!(r#"{{"schematic":{{"top_level_sheets":[{{"filename":"{file}","name":"Main"}}]}}}}"#)
}

/// KC8-4, KT-PROJECT-2.1.
#[test]
fn a_renamed_project_reads_the_sheet_of_its_own_name() {
    let pro = top_level("old.kicad_sch");
    let files = [
        ("new.kicad_pro", pro.as_str()),
        ("new.kicad_sch", SCH),
        ("new.kicad_pcb", PCB),
    ];
    let design = project(&files, "new.kicad_pro").unwrap();
    assert_eq!(
        design.schematic.as_ref().unwrap().sheets[0].file_name,
        "new.kicad_sch"
    );
    assert_eq!(codes(&design), ["kicad.project.missing-sheet"]);
    assert!(design.diagnostics[0].message.contains("old.kicad_sch"));

    // The root sheet alone, named by the caller.
    let design = project(&files[..2], "new.kicad_sch").unwrap();
    assert!(design.schematic.is_some());

    // Without it, both facts are told.
    let design = project(&[files[0], files[2]], "new.kicad_pro").unwrap();
    assert!(design.schematic.is_none());
    assert_eq!(
        codes(&design),
        ["kicad.project.missing-sheet", "kicad.project.no-schematic"]
    );

    // The list wins when its file exists.
    let mut files = files.to_vec();
    files.push(("old.kicad_sch", SCH));
    let design = project(&files, "new.kicad_pro").unwrap();
    assert_eq!(
        design.schematic.unwrap().sheets[0].file_name,
        "old.kicad_sch"
    );
}

/// KC8-5, KT-PROJECT-1.3: a file that is there but cannot be read is not "missing".
#[test]
fn an_unreadable_half_fails_the_project_with_its_path() {
    let dir = Folder::new("half");
    let board = dir.write("p.kicad_pcb", &latin1(PCB));
    let sheet = dir.write("p.kicad_sch", SCH.as_bytes());
    let failure = |path: &PathBuf| match read_project(path) {
        Err(Error::Io(path, e)) => (path, e.kind()),
        other => panic!("{other:?}"),
    };
    let expected = (board.display().to_string(), std::io::ErrorKind::InvalidData);
    assert_eq!(failure(&board), expected);
    assert_eq!(failure(&sheet), expected);

    dir.write("p.kicad_pcb", PCB.as_bytes());
    let utf16: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(SCH.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    dir.write("p.kicad_sch", &utf16);
    let expected = (sheet.display().to_string(), std::io::ErrorKind::InvalidData);
    assert_eq!(failure(&board), expected);

    // A project without any file still names the path that was asked for.
    let none = dir.0.join("none.kicad_pro");
    let expected = (none.display().to_string(), std::io::ErrorKind::NotFound);
    assert_eq!(failure(&none), expected);
}

/// KC8-5 and KS8-17, KT-PROJECT-1.4, 3.2 and 4.3: the rest is read, with the right diagnostic.
#[test]
fn unreadable_settings_and_child_sheets_are_reported() {
    let dir = Folder::new("rest");
    let child = |n: u32| {
        format!(
            r#"(sheet (at 0 0) (size 9 9) (uuid "{n}") (property "Sheetname" "c{n}") (property "Sheetfile" "c{n}.kicad_sch"))"#
        )
    };
    let root = SCH.replace("(text", &format!("{} {} (text", child(1), child(2)));
    let path = dir.write("p.kicad_sch", root.as_bytes());
    dir.write("c1.kicad_sch", &latin1(SCH));
    dir.write("p.kicad_pcb", PCB.as_bytes());
    dir.write("p.kicad_pro", &latin1("{\"text_variables\":{}}"));
    dir.write("p.kicad_dru", &latin1("(version 1)"));
    let design = read_project(&path).unwrap();
    assert!(design.board.is_some() && design.schematic.is_some());
    let mut codes = codes(&design);
    codes.sort_unstable();
    assert_eq!(
        codes,
        [
            "kicad.project.invalid-project-file",
            "kicad.project.invalid-rules-file",
            "kicad.sch.missing-sheet",
            "kicad.sch.unreadable-sheet",
        ]
    );
    let message = |code: &str| {
        let found = design.diagnostics.iter().find(|d| d.code == code);
        found.unwrap().message.clone()
    };
    assert!(message("kicad.sch.missing-sheet").contains("c2.kicad_sch"));
    assert!(message("kicad.sch.unreadable-sheet").contains("c1.kicad_sch"));
}

/// FZ8-5, KT-PROJECT-3.8: a loader that looks at the file name alone finds a sheet that
/// contains itself under ever longer paths.
#[test]
fn a_loader_that_answers_by_file_name_ends() {
    for file in ["sub/f.kicad_sch", "../f.kicad_sch"] {
        let sheet = SCH.replace(
            "(text",
            &format!(
                r#"(sheet (at 0 0) (size 9 9) (uuid "2") (property "Sheetname" "f") (property "Sheetfile" "{file}")) (text"#
            ),
        );
        let mut loads = 0;
        let design = read_project_with("f.kicad_sch", |path| {
            loads += 1;
            assert!(loads < 100, "{file}: a hundred copies of one sheet");
            path.ends_with("f.kicad_sch").then(|| sheet.clone())
        })
        .unwrap();
        let limits: Vec<_> = design
            .diagnostics
            .iter()
            .filter(|d| d.code == "kicad.sch.instance-limit")
            .collect();
        assert_eq!(limits.len(), 1, "{:?}", design.diagnostics);
        assert!(!codes(&design).contains(&"kicad.sch.missing-sheet"));
        assert!(design.schematic.unwrap().sheets.len() > 1);
    }
}
