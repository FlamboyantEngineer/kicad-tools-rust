//! Round 8: hierarchy of schematics (instance paths, file names, cycles, unreadable sheets).

mod fixture;

use std::collections::HashMap;

use ecad_model::Design;

fn doc(version: u32, uuid: &str, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"{uuid}\") (paper \"A4\")
         (lib_symbols {lib}) {body})"
    )
}

fn sheet(uid: &str, name: &str, file: &str) -> String {
    format!(
        r#"(sheet (at 1 1) (size 5 5) (uuid "{uid}") (property "Sheetname" "{name}" (at 0 0 0))
           (property "Sheetfile" "{file}" (at 0 0 0)))"#
    )
}

/// Reads the project `p` from files in memory.
fn project(files: &[(&str, String)]) -> Design {
    let files: HashMap<_, _> = files.iter().cloned().collect();
    kicad_tools::read_project_with("p.kicad_pro", |n| files.get(n).cloned()).unwrap()
}

fn codes(design: &Design) -> Vec<&str> {
    let codes = design.diagnostics.iter().map(|d| d.code.as_str());
    codes.filter(|c| c.starts_with("kicad.sch.")).collect()
}

const RESISTOR: &str =
    r#"(symbol "D:R" (symbol "R_1_1" (pin passive line (at 0 0 0) (length 1) (number "1"))))"#;

/// KS8-11, MD8-2: each of two further roots of one name keeps its own data.
#[test]
fn further_roots_of_one_name_have_their_own_path_page_and_designators() {
    let pro = r#"{"schematic": {"top_level_sheets": [
        {"filename": "a.kicad_sch", "uuid": "UA", "name": "A"},
        {"filename": "x/io.kicad_sch", "uuid": "UB", "name": "IO"},
        {"filename": "y/io.kicad_sch", "uuid": "UC", "name": "IO"}]}}"#;
    let page = |uuid: &str, page: &str, reference: &str| {
        let body = format!(
            r#"(symbol (lib_id "D:R") (at 1 1 0) (unit 1) (uuid "S") (property "Reference" "R?" (at 0 0 0))
                 (instances (project "p" (path "/{uuid}" (reference "{reference}") (unit 1)))))
               (sheet_instances (path "/" (page "{page}")))"#
        );
        doc(20_251_024, uuid, RESISTOR, &body)
    };
    let sch = project(&[
        ("p.kicad_pro", pro.into()),
        ("a.kicad_sch", page("UA", "1", "R1")),
        ("x/io.kicad_sch", page("UB", "2", "R2")),
        ("y/io.kicad_sch", page("UC", "3", "R3")),
    ])
    .schematic
    .unwrap();
    let found: Vec<_> = sch
        .instances
        .iter()
        .map(|i| {
            let sheet = &sch.sheets[i.sheet];
            let designator = sheet.symbols[0].instance_designators.get(&i.path);
            (
                i.path.as_str(),
                sheet.page_number_in(&i.path),
                designator.map(String::as_str),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("/", Some("1"), Some("R1")),
            ("/IO", Some("2"), Some("R2")),
            ("/IO #2", Some("3"), Some("R3")),
        ]
    );
}

/// The first text of the sheet of each instance, with its path.
fn texts_by_path(design: &Design) -> Vec<(&str, &str)> {
    let sch = design.schematic.as_ref().unwrap();
    let text = |i: usize| sch.sheets[i].texts.first().map_or("", |t| t.text.as_str());
    sch.instances
        .iter()
        .map(|i| (i.path.as_str(), text(i.sheet)))
        .collect()
}

/// MD8-5: on a case-sensitive disk, `Power` and `power` are two sheets.
#[test]
fn sheet_files_that_differ_only_in_case_are_two_sheets() {
    let text = |t: &str| doc(20_250_114, t, "", &format!("(text \"{t}\" (at 1 1 0))"));
    let root = sheet("UA", "A", "Power.kicad_sch")
        + &sheet("UB", "B", "power.kicad_sch")
        + &sheet("UC", "C", "POWER.kicad_sch");
    let design = project(&[
        ("p.kicad_sch", doc(20_250_114, "ROOT", "", &root)),
        ("Power.kicad_sch", text("first")),
        ("power.kicad_sch", text("second")),
    ]);
    assert_eq!(
        texts_by_path(&design),
        [("/", ""), ("/UA", "first"), ("/UB", "second")]
    );
    // The third spelling fits both files and neither exactly.
    assert_eq!(codes(&design), ["kicad.sch.missing-sheet"]);
}

/// MD8-5: where the disk ignores case, every spelling gives the same text and is one sheet.
#[test]
fn another_spelling_of_one_file_is_still_one_sheet() {
    let root = sheet("UA", "A", "Power.kicad_sch") + &sheet("UB", "B", "power.kicad_sch");
    let root = doc(20_250_114, "ROOT", "", &root);
    let child = doc(20_250_114, "C", "", "(text \"one\" (at 1 1 0))");
    for folded in [true, false] {
        let design = kicad_tools::read_schematic_with("p.kicad_sch", &root, |name| {
            let same = if folded {
                name.eq_ignore_ascii_case("Power.kicad_sch")
            } else {
                name == "Power.kicad_sch"
            };
            same.then(|| child.clone())
        })
        .unwrap();
        assert_eq!(design.schematic.as_ref().unwrap().sheets.len(), 2);
        assert_eq!(
            texts_by_path(&design),
            [("/", ""), ("/UA", "one"), ("/UB", "one")]
        );
        assert_eq!(codes(&design), [""; 0]);
    }
}

/// KS8-12: a sheet inside itself is left out, and said so once per sheet symbol.
#[test]
fn a_sheet_inside_itself_is_reported() {
    let root = sheet("A1", "a", "c.kicad_sch") + &sheet("A2", "again", "c.kicad_sch");
    let design = project(&[
        ("p.kicad_sch", doc(20_250_114, "ROOT", "", &root)),
        (
            "c.kicad_sch",
            doc(20_250_114, "C", "", &sheet("B", "back", "p.kicad_sch")),
        ),
    ]);
    assert_eq!(texts_by_path(&design).len(), 3);
    assert_eq!(codes(&design), ["kicad.sch.sheet-cycle"]);
    let message = &design.diagnostics[0].message;
    assert!(message.contains("back in c.kicad_sch"), "{message}");
}

/// KS8-17: a file that is there but is not UTF-8 is read with a warning, and is not missing.
#[test]
fn a_child_sheet_that_is_not_utf8_is_read() {
    let dir = fixture::Fixture::new();
    let children = sheet("A", "a", "c.kicad_sch") + &sheet("B", "b", "none.kicad_sch");
    let root = doc(20_250_114, "ROOT", "", &children);
    std::fs::write(dir.join("r.kicad_sch"), root).unwrap();
    let mut child = doc(20_250_114, "C", "", "(text \"10 X\" (at 1 1 0))").into_bytes();
    *child.iter_mut().find(|b| **b == b'X').unwrap() = 0xB5;
    std::fs::write(dir.join("c.kicad_sch"), &child).unwrap();
    let design = kicad_tools::read_schematic(&dir.join("r.kicad_sch"));
    let design = design.unwrap();
    assert_eq!(codes(&design), ["kicad.sch.missing-sheet"]);
    let replaced = design.diagnostics.iter();
    let replaced: Vec<_> = replaced
        .filter(|d| d.code == "kicad.project.invalid-text")
        .map(|d| d.file.as_deref())
        .collect();
    assert_eq!(replaced, [Some("c.kicad_sch")]);
    assert_eq!(
        design.schematic.unwrap().sheets[1].texts[0].text,
        "10 \u{fffd}"
    );
}

/// KS8-10: the reader of one sheet applies the instance list of a KiCad 6 root.
#[test]
fn a_single_sheet_uses_its_version_6_instance_list() {
    let text = doc(
        20_211_123,
        "U",
        RESISTOR,
        r#"(symbol (lib_id "D:R") (at 1 1 0) (unit 1) (uuid "S")
             (property "Reference" "R?" (at 0 0 0)) (property "Value" "R" (at 0 0 0)))
           (symbol_instances (path "/S" (reference "R7") (unit 1) (value "10k") (footprint "F"))
             (path "/OTHER/S" (reference "R8") (unit 1) (value "1k") (footprint "")))"#,
    );
    let read = kicad_tools::read_schematic_sheet("a.kicad_sch", &text, &mut Vec::new());
    let sheet = read.unwrap().sheet;
    let symbol = &sheet.symbols[0];
    assert_eq!(
        (symbol.designator.as_str(), symbol.value.as_str()),
        ("R7", "10k")
    );
    assert_eq!(symbol.footprint.as_deref(), Some("F"));
    assert_eq!(symbol.instance_designators.len(), 1);
}

/// KT-PROJECT-3.1: `${KIPRJMOD}` is the project's folder, in whatever folder the sheet is.
#[test]
fn a_sheet_named_from_the_projects_folder_is_found() {
    let names = ["${KIPRJMOD}/lib/b.kicad_sch", "${KIPRJMOD}/../c.kicad_sch"];
    let below = names.map(|n| sheet(&n[n.len() - 11..], n, n)).concat();
    let files = HashMap::from([
        (
            "w/p.kicad_sch",
            doc(20_250_114, "R", "", &sheet("A", "a", "sub/a.kicad_sch")),
        ),
        ("w/sub/a.kicad_sch", doc(20_250_114, "A", "", &below)),
        ("w/lib/b.kicad_sch", doc(20_250_114, "B", "", "")),
        ("c.kicad_sch", doc(20_250_114, "C", "", "")),
    ]);
    let load = |name: &str| files.get(name).cloned();
    let design = kicad_tools::read_project_with("w/p.kicad_pro", load).unwrap();
    let missing = codes(&design);
    assert!(missing.is_empty(), "{missing:?} {:?}", design.diagnostics);
    assert_eq!(design.schematic.unwrap().instances.len(), 4);
}
