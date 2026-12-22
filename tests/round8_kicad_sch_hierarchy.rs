//! Round 8: hierarchy of schematics (instance paths, file names, cycles, unreadable sheets).

use std::collections::HashMap;

use ecad_model::Design;

fn doc(version: u32, uuid: &str, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"{uuid}\") (paper \"A4\")
         (lib_symbols {lib}) {body})"
    )
}

/// Reads the project `p` from files in memory.
fn project(files: &[(&str, String)]) -> Design {
    let files: HashMap<_, _> = files.iter().cloned().collect();
    kicad_tools::read_project_with("p.kicad_pro", |n| files.get(n).cloned()).unwrap()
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
