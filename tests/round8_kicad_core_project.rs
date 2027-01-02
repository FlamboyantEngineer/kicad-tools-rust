//! Projects whose files are renamed, damaged or endless.

mod fixture;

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
struct Folder(fixture::Fixture);

impl Folder {
    fn new() -> Self {
        Self(fixture::Fixture::new())
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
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
    let dir = Folder::new();
    // A folder in the place of a file is there and cannot be read.
    let (board, sheet) = (dir.0.join("p.kicad_pcb"), dir.0.join("p.kicad_sch"));
    let failure = |path: &PathBuf| match read_project(path) {
        Err(Error::Io(path, e)) => (path, e.kind()),
        other => panic!("{other:?}"),
    };
    std::fs::create_dir(&board).unwrap();
    dir.write("p.kicad_sch", SCH.as_bytes());
    for asked in [&board, &sheet] {
        let (path, kind) = failure(asked);
        assert_eq!(path, board.display().to_string());
        assert_ne!(kind, std::io::ErrorKind::NotFound);
    }
    std::fs::remove_dir(&board).unwrap();
    std::fs::remove_file(&sheet).unwrap();
    dir.write("p.kicad_pcb", PCB.as_bytes());
    std::fs::create_dir(&sheet).unwrap();
    assert_eq!(failure(&board).0, sheet.display().to_string());
    std::fs::remove_dir(&sheet).unwrap();
    // UTF-16 is no KiCad file, whatever is replaced in it.
    let utf16: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(SCH.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    dir.write("p.kicad_sch", &utf16);
    let design = read_project(&board).unwrap();
    assert!(design.schematic.is_none() && design.board.is_some());
    assert!(codes(&design).contains(&"kicad.sch.unreadable-sheet"));

    // A project without any file still names the path that was asked for.
    let none = dir.0.join("none.kicad_pro");
    let Err(error) = read_project(&none) else {
        panic!("there is nothing to read");
    };
    assert!(
        matches!(&error, Error::NoDocuments(path) if *path == none.display().to_string()),
        "{error:?}"
    );
    assert!(error.to_string().contains("none.kicad_sch"), "{error}");
}

/// KT-PROJECT-1.12: a damaged document does not keep the good one of its project closed.
#[test]
fn a_damaged_half_of_a_project_leaves_the_other_one_open() {
    let (cut_pcb, cut_sch) = (&PCB[..PCB.len() - 30], &SCH[..SCH.len() - 20]);
    let design = project(
        &[("p.kicad_sch", SCH), ("p.kicad_pcb", cut_pcb)],
        "p.kicad_pro",
    )
    .unwrap();
    assert!(design.schematic.is_some() && design.board.is_none());
    let note = &design.diagnostics[0];
    assert_eq!(note.code, "kicad.pcb.unreadable-board");
    assert_eq!(note.severity, ecad_model::Severity::Error);
    assert_eq!(
        (note.file.as_deref(), note.line),
        (Some("p.kicad_pcb"), Some(1))
    );

    let design = project(
        &[("p.kicad_sch", cut_sch), ("p.kicad_pcb", PCB)],
        "p.kicad_pro",
    )
    .unwrap();
    assert!(design.schematic.is_none() && design.board.is_some());
    assert_eq!(codes(&design), ["kicad.sch.unreadable-sheet"]);

    // A damaged first root leaves the second one.
    let pro = r#"{"schematic":{"top_level_sheets":[{"filename":"a.kicad_sch"},{"filename":"b.kicad_sch"}]}}"#;
    let files = [
        ("p.kicad_pro", pro),
        ("a.kicad_sch", cut_sch),
        ("b.kicad_sch", SCH),
    ];
    let design = project(&files, "p.kicad_pro").unwrap();
    assert_eq!(design.schematic.unwrap().sheets[0].file_name, "b.kicad_sch");

    // Nothing is left when both are damaged.
    let both = [("p.kicad_sch", cut_sch), ("p.kicad_pcb", cut_pcb)];
    assert!(matches!(
        project(&both, "p.kicad_pro"),
        Err(Error::Syntax(_))
    ));
}

/// KT-SEXPR-1.8: both versions of a place are in the file, and the reader takes one without asking.
#[test]
fn an_unresolved_git_conflict_is_an_error_of_the_file() {
    let marked = |text: &str| {
        let item = "(layer \"F.SilkS\"))";
        text.replace("(gr_text", "\n<<<<<<< HEAD\n(gr_text")
            .replace(
                item,
                &format!("{item}\n=======\n(gr_text \"b\" (at 1 1) {item}\n>>>>>>> other\n"),
            )
    };
    let board = marked(PCB);
    let design = project(
        &[("p.kicad_sch", SCH), ("p.kicad_pcb", &board)],
        "p.kicad_pro",
    )
    .unwrap();
    assert_eq!(design.board.as_ref().unwrap().texts.len(), 2);
    let note = &design.diagnostics[0];
    assert_eq!(note.code, "kicad.file.merge-conflict");
    assert_eq!(note.severity, ecad_model::Severity::Error);
    assert_eq!(note.line, Some(2));

    // One that breaks the brackets says so as well.
    let broken = board.replace("(gr_text \"b\"", "gr_text \"b\"");
    let design = project(
        &[("p.kicad_sch", SCH), ("p.kicad_pcb", &broken)],
        "p.kicad_pro",
    )
    .unwrap();
    let said = |text: &str| design.diagnostics.iter().any(|d| d.message.contains(text));
    assert!(said("Git conflict"), "{:?}", design.diagnostics);

    // Marks that a text quotes, and a line of them alone, are none.
    let quoted = PCB.replace("${V}", "\n<<<<<<< a\n=======\n>>>>>>> b\n");
    for text in [quoted, PCB.replace("(gr_text", "\n=======\n(gr_text")] {
        let design = project(&[("p.kicad_pcb", &text)], "p.kicad_pro").unwrap();
        assert!(!codes(&design).contains(&"kicad.file.merge-conflict"));
    }
}

/// KC8-5 and KS8-17, KT-PROJECT-1.4, 3.2 and 4.3: the rest is read, with the right diagnostic.
#[test]
fn unreadable_settings_and_child_sheets_are_reported() {
    let dir = Folder::new();
    let child = |n: u32| {
        format!(
            r#"(sheet (at 0 0) (size 9 9) (uuid "{n}") (property "Sheetname" "c{n}") (property "Sheetfile" "c{n}.kicad_sch"))"#
        )
    };
    let root = SCH.replace("(text", &format!("{} {} (text", child(1), child(2)));
    let path = dir.write("p.kicad_sch", root.as_bytes());
    std::fs::create_dir(dir.0.join("c1.kicad_sch")).unwrap();
    dir.write("p.kicad_pcb", PCB.as_bytes());
    for settings in ["p.kicad_pro", "p.kicad_dru"] {
        std::fs::create_dir(dir.0.join(settings)).unwrap();
    }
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
