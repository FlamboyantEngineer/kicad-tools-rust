//! Library maintenance on files, without a KiCad (KT-LIBPROJ).
#![cfg(not(target_family = "wasm"))]

#[path = "scratch/mod.rs"]
mod scratch;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use kicad_tools::library::LibraryKind;
use kicad_tools::library_project::{
    Backups, ChangeKind, Disk, EditOptions, ItemMove, KicadFolders, KicadPlaces,
    LibraryProjectError as Error, LibraryWorkspace, RestoreOptions, compare_footprints,
};
use scratch::Project;

const SYMBOL: LibraryKind = LibraryKind::Symbol;
const FOOTPRINT: LibraryKind = LibraryKind::Footprint;

fn table(kind: &str, rows: &[(&str, &str, &str)]) -> String {
    let rows = rows.iter().map(|(name, kind, uri)| {
        format!(
            "  (lib (name \"{name}\")(type \"{kind}\")(uri \"{uri}\")(options \"\")(descr \"\"))\n"
        )
    });
    format!("({kind}_lib_table\n{})\n", rows.collect::<String>())
}

fn board(id: &str) -> String {
    format!(
        "(kicad_pcb (version 20241229)\n (footprint \"{id}\" (layer \"F.Cu\") (at 1 2) (property \"Reference\" \"R1\" (at 0 0)))\n)\n"
    )
}

fn print(name: &str) -> String {
    format!(
        "(footprint \"{name}\" (version 20241229) (layer \"F.Cu\") (pad \"1\" smd rect (at 1 0) (size 1 1) (layers \"F.Cu\")))\n"
    )
}

/// The files of a project `/w/p` with a library `fp`, one of its parts on a board.
fn files() -> BTreeMap<PathBuf, Vec<u8>> {
    let table = table("fp", &[("fp", "KiCad", "${KIPRJMOD}/fp.pretty")]);
    let texts = [
        ("/w/p/p.kicad_pro", "{}".to_owned()),
        ("/w/p/fp-lib-table", table),
        ("/w/p/fp.pretty/X.kicad_mod", print("X")),
        ("/w/p/p.kicad_pcb", board("fp:X")),
    ];
    let texts = texts.map(|(path, text)| (PathBuf::from(path), text.into_bytes()));
    texts.into()
}

fn put(root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) {
    for (path, bytes) in files {
        let path = root.join(path.strip_prefix("/").unwrap());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

fn text(new: Option<&[u8]>) -> &str {
    std::str::from_utf8(new.unwrap()).unwrap()
}

/// KT-LIBPROJ-1.1, KT-LIBPROJ-2.1, KT-LIBPROJ-3.2
#[test]
fn a_renamed_library_takes_its_uses_along_and_comes_back() {
    let root = Project::new("rename");
    let before = files();
    put(&root, &before);
    let folder = root.join("w/p");
    let project = LibraryWorkspace::new(&Disk, &folder, KicadPlaces::default());
    let uses = project.uses(FOOTPRINT, "fp", None).unwrap();
    assert_eq!(uses.uses.len(), 1);
    assert_eq!(
        (&*uses.uses[0].id, &uses.uses[0].used_by[..]),
        ("fp:X", &["R1".to_owned()][..])
    );

    let edit = project
        .rename_library(FOOTPRINT, "fp", "team", EditOptions::default())
        .unwrap();
    assert_eq!(edit.files_with_uses, Some(1));
    assert_eq!(
        edit.changes
            .summary()
            .iter()
            .map(|(_, c)| *c)
            .collect::<Vec<_>>(),
        [ChangeKind::Changed; 2]
    );
    // Nothing is written before the change is applied.
    let read = |name: &str| fs::read(folder.join(name)).unwrap();
    assert_eq!(read("p.kicad_pcb"), before[Path::new("/w/p/p.kicad_pcb")]);
    // The host chooses where the old files are kept.
    let backups = Backups::new(&folder, root.join("kept"));
    let name = edit
        .changes
        .apply("a \"name\"", Some(&backups))
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8(read("p.kicad_pcb"))
            .unwrap()
            .contains("\"team:X\"")
    );
    assert!(
        String::from_utf8(read("fp-lib-table"))
            .unwrap()
            .contains("\"team\"")
    );
    assert!(!folder.join("library-backups").exists());
    let listed = &backups.list()[0];
    assert_eq!((&*listed.title, listed.files), ("a \"name\"", 2));

    let old = backups.restore(&name, RestoreOptions::default()).unwrap();
    assert_eq!(old.apply("back", None).unwrap(), None);
    for (path, bytes) in &before {
        let path = root.join(path.strip_prefix("/").unwrap());
        assert_eq!(fs::read(path).unwrap(), *bytes);
    }
    assert_eq!(backups.list().len(), 1);
}

/// KT-LIBPROJ-1.2: as on the web, where the program keeps the files.
#[test]
fn given_texts_are_enough() {
    let mut files = files();
    files.insert("/w/q/q.kicad_pro".into(), b"{}".to_vec());
    files.insert(
        "/w/q/fp-lib-table".into(),
        table("fp", &[("shared", "KiCad", "/w/p/fp.pretty")]).into_bytes(),
    );
    files.insert("/w/q/q.kicad_pcb".into(), board("shared:X").into_bytes());
    let project = LibraryWorkspace::new(&files, "/w/p", KicadPlaces::default());
    assert!(project.clone().with_projects(["/w/none"]).is_err());
    let project = project.with_projects(["../q"]).unwrap();
    let rename = ItemMove {
        library: "fp".into(),
        name: "X".into(),
        to_library: "fp".into(),
        to_name: "Z".into(),
    };
    let edit = project
        .move_items(FOOTPRINT, &[rename], true, EditOptions::default())
        .unwrap();
    let new: BTreeMap<_, _> = edit.changes.files().collect();
    assert_eq!(new[Path::new("/w/p/fp.pretty/X.kicad_mod")], None);
    assert!(text(new[Path::new("/w/p/fp.pretty/Z.kicad_mod")]).contains("\"Z\""));
    assert!(text(new[Path::new("/w/p/p.kicad_pcb")]).contains("\"fp:Z\""));
    // The other project has another name for the library.
    assert!(text(new[Path::new("/w/q/q.kicad_pcb")]).contains("\"shared:Z\""));

    let made = project
        .create_library(SYMBOL, "own", "own.kicad_sym", EditOptions::default())
        .unwrap();
    assert_eq!(made.address.as_deref(), Some("${KIPRJMOD}/own.kicad_sym"));
    assert_eq!(made.changes.paths().count(), 2);
    let global = EditOptions {
        global: true,
        ..EditOptions::default()
    };
    let made = project.create_library(SYMBOL, "own", "own.kicad_sym", global);
    assert!(matches!(made, Err(Error::NoGlobalTable)));
}

/// KT-LIBPROJ-1.2
#[test]
fn relative_projects_cannot_be_edited() {
    let files = files();
    let project = LibraryWorkspace::new(&files, "w/p", KicadPlaces::default());
    let edit = project.ready(project.changes(), EditOptions::default());
    assert!(matches!(edit, Err(Error::NoProject)));
}

/// KT-LIBPROJ-2.2
#[test]
fn a_refusal_says_what_it_is_about() {
    let mut files = files();
    let project = LibraryWorkspace::new(&files, "/w/p", KicadPlaces::default());
    let keep = EditOptions::default();
    let delete = |p: &LibraryWorkspace<'_>, o| p.delete_items(FOOTPRINT, &[("fp", "X")], o).err();
    let Some(Error::StillUsed(uses)) = delete(&project, keep) else {
        panic!("a used footprint goes")
    };
    assert_eq!(uses[0].file, Path::new("/w/p/p.kicad_pcb"));
    let force = EditOptions {
        ignore_uses: true,
        ..keep
    };
    assert!(delete(&project, force).is_none());
    assert!(matches!(
        project.library(FOOTPRINT, "none"),
        Err(Error::NotListed { name, .. }) if name == "none"
    ));
    let far = project.create_library(FOOTPRINT, "far", "/far/a.pretty", keep);
    assert!(matches!(far, Err(Error::Outside { .. })));

    // A board that another program has open, and one that this program has.
    files.insert("/w/p/~p.kicad_pcb.lck".into(), Vec::new());
    let project = LibraryWorkspace::new(&files, "/w/p", KicadPlaces::default());
    let rename = |p: &LibraryWorkspace<'_>| p.rename_library(FOOTPRINT, "fp", "n", keep).err();
    assert!(matches!(rename(&project), Some(Error::Locked { .. })));
    let mine = project.clone().with_open_design("p.kicad_pcb", None);
    assert!(rename(&mine).is_none());
    let unsaved = project.with_open_design("p.kicad_pcb", Some(board("fp:X")));
    assert!(matches!(rename(&unsaved), Some(Error::Unsaved { id, .. }) if id == "fp:X"));
}

/// KT-LIBPROJ-4.1
#[test]
fn libraries_are_found_where_they_really_are() {
    let folders = KicadFolders {
        version: 9,
        settings: "/home/kicad/9.0".into(),
        footprints: "/usr/share/kicad/footprints".into(),
        templates: "/usr/share/kicad/template".into(),
        ..KicadFolders::default()
    };
    let common = r#"{"environment": {"vars": {"TEAM": "/set", "OWN": "/own"}}}"#;
    let environment = [("TEAM".to_owned(), "/team".to_owned())];
    let places = folders.places(Some(common), environment);
    let mut files = files();
    let mut put = |path: &str, rows: &[(&str, &str, &str)]| {
        files.insert(path.into(), table("fp", rows).into_bytes());
    };
    put(
        "/w/p/fp-lib-table",
        &[
            ("fp", "KiCad", "${KIPRJMOD}/fp.pretty"),
            ("more", "Table", "${KIPRJMOD}/more/fp-lib-table"),
            ("lost", "KiCad", "${NOBODY}/a.pretty"),
        ],
    );
    put(
        "/w/p/more/fp-lib-table",
        &[("team", "KiCad", "${TEAM}/t.pretty")],
    );
    put(
        "/home/kicad/9.0/fp-lib-table",
        &[
            ("KiCad", "Table", "${KICAD9_TEMPLATE_DIR}/fp-lib-table"),
            ("fp", "KiCad", "/hidden.pretty"),
            ("own", "KiCad", "${OWN}/o.pretty"),
            ("gone", "Table", "/none"),
        ],
    );
    put(
        "/usr/share/kicad/template/fp-lib-table",
        &[("Stock", "KiCad", "${KICAD8_FOOTPRINT_DIR}/S.pretty")],
    );
    let project = LibraryWorkspace::new(&files, "/w/p", places);
    let rows = project.rows(Some(project.folder()), FOOTPRINT).unwrap();
    let rows: Vec<_> = rows
        .iter()
        .filter(|r| !r.is_table)
        .map(|r| (&*r.row.name, r.path.as_deref(), r.global))
        .collect();
    assert_eq!(
        rows,
        [
            ("fp", Some("/w/p/fp.pretty"), false),
            ("team", Some("/team/t.pretty"), false),
            ("lost", None, false),
            ("Stock", Some("/usr/share/kicad/footprints/S.pretty"), true),
            ("own", Some("/own/o.pretty"), true),
        ]
        .map(|(name, path, global)| (name, path.map(Path::new), global))
    );
    let global = project.rows(None, FOOTPRINT).unwrap();
    let gone = global.iter().find(|r| r.row.name == "gone").unwrap();
    let problem = gone.problem.as_deref().unwrap().replace('\\', "/");
    assert_eq!(problem, "/none is missing");
    // KiCad's own libraries stay as they are.
    let options = EditOptions {
        global: true,
        outside: true,
        ignore_uses: true,
    };
    let remove = project.remove_library(FOOTPRINT, "Stock", options);
    assert!(matches!(remove, Err(Error::CameWithKicad(_))));
}

/// KT-LIBPROJ-2.1
#[test]
fn a_changed_row_keeps_what_else_it_says() {
    let mut files = files();
    let row = |name: &str| {
        format!(
            "(lib (name \"{name}\")(type \"KiCad\")(uri \"${{KIPRJMOD}}/fp.pretty\")(options \"a=b\")(descr \"Ours\")(hidden))"
        )
    };
    let table = format!("(fp_lib_table\n  {}\n)\n", row("fp"));
    files.insert("/w/p/fp-lib-table".into(), table.into_bytes());
    let project = LibraryWorkspace::new(&files, "/w/p", KicadPlaces::default());
    let edit = project.rename_library(FOOTPRINT, "fp", "team", EditOptions::default());
    let changes = edit.unwrap().changes;
    let table = changes
        .files()
        .find(|(path, _)| path.ends_with("fp-lib-table"));
    let table = text(table.unwrap().1);
    assert!(table.contains(&row("team")), "{table}");
}

/// KT-LIBPROJ-4.1
#[test]
fn a_disabled_row_hides_no_other_of_its_name() {
    let row = |place: &str, more: &str| {
        format!("(fp_lib_table (lib (name \"fp\")(type \"KiCad\")(uri \"{place}\"){more}))")
    };
    let mut files = files();
    let folders = KicadFolders {
        version: 9,
        settings: "/cfg".into(),
        ..KicadFolders::default()
    };
    let places = folders.places(None, []);
    for (more, found) in [("", "/w/p/fp.pretty"), ("(disabled)", "/global/g.pretty")] {
        let own = row("${KIPRJMOD}/fp.pretty", more);
        files.insert("/w/p/fp-lib-table".into(), own.into_bytes());
        files.insert(
            "/cfg/fp-lib-table".into(),
            row("/global/g.pretty", "").into_bytes(),
        );
        files.insert(
            "/global/g.pretty/G.kicad_mod".into(),
            print("G").into_bytes(),
        );
        let project = LibraryWorkspace::new(&files, "/w/p", places.clone());
        let rows = project.rows(Some(Path::new("/w/p")), FOOTPRINT).unwrap();
        let places: Vec<_> = rows.iter().map(|r| r.path.as_deref()).collect();
        assert_eq!(places, [Some(Path::new(found))]);
    }
}

/// KT-LIBPROJ-5.1
#[test]
fn a_placed_footprint_is_compared_with_the_librarys() {
    let read = |path: &str| fs::read_to_string(path).unwrap();
    let library = read("docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod");
    let file = library.trim_end().trim_end_matches(')');
    let at = library.find("(layer \"F.Cu\")").unwrap();
    let place = "(uuid \"f1\") (at 40 20 90) (path \"/a\") (property \"MPN\" \"X\" (at 3 3 90) (layer \"F.Fab\")) ";
    let placed = format!("{}{place}{})", &file[..at], &file[at..]);
    let placed = placed
        .replace("\"QFN-16-1EP_3x3mm_P0.5mm\"\n", "\"parts:QFN\"\n")
        .replace("\"REF**\" (at 0 -2.9 0)", "\"U7\" (at 5 5 90)");
    // On a board the angle of a pad includes the footprint's.
    let mut turned = String::new();
    for line in placed.lines() {
        let start = line.trim_start().starts_with("(pad ");
        let end = line.find("(at ").filter(|_| start);
        let end = end.and_then(|a| Some(a + line[a..].find(')')?));
        let line = match end {
            Some(end) => format!("{} 90{}", &line[..end], &line[end..]),
            None => line.to_owned(),
        };
        turned.extend([line.as_str(), "\n"]);
    }
    let board = |text: &str| {
        format!(
            "(kicad_pcb (version 20241229) (layers (0 \"F.Cu\" signal) (2 \"B.Cu\" signal))\n{text})\n"
        )
    };
    let in_library = kicad_tools::read_footprint("a", &library).unwrap();
    let of = |text: &str| {
        let board = kicad_tools::read_board("b", &board(text)).unwrap();
        let board = board.board.unwrap();
        assert_eq!(board.components[0].designator, "U7");
        let placed = board.footprint_of(0).unwrap();
        let changes = ecad_project::compare_footprints(&in_library.footprints[0], &placed, 1_000);
        changes.into_iter().map(|c| c.pad).collect::<Vec<_>>()
    };
    assert_eq!(of(&turned), []);
    let moved = of(&turned.replacen("(size 0.8 0.25)", "(size 2 0.25)", 1));
    assert_eq!(moved, [Some("1".to_owned())]);
    assert!(compare_footprints(&library, &library).unwrap().is_none());
}
