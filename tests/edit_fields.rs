//! Changing fields of the parts of a schematic that is not open in KiCad.

mod fixture;

use std::fs;

use ecad_model::Diagnostic;
use fixture::Fixture;
use kicad_tools::edit::{
    EditError, FieldChange, FieldConflict, FieldsChanged, Keep, change_fields,
    change_fields_in_file, change_fields_of, design_ids, exclude_from_simulation,
    exclude_from_simulation_of, sheet_id,
};
use kicad_tools::read_schematic_sheet;

const SENSOR: &str = "docs/samples/sensor-module.kicad_sch";

fn set(part: &str, field: &str, text: &str) -> FieldChange {
    FieldChange {
        part: part.to_owned(),
        field: field.to_owned(),
        text: text.to_owned(),
        ..FieldChange::default()
    }
}

fn change(text: &str, changes: &[FieldChange]) -> FieldsChanged {
    change_fields(text, changes).unwrap()
}

fn text_of(changed: &FieldsChanged) -> String {
    String::from_utf8(changed.bytes.clone()).unwrap()
}

/// The property of the symbols with this designator, as the reader gives it.
fn values(text: &str, designator: &str, field: &str) -> Vec<Option<String>> {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let read = read_schematic_sheet("s.kicad_sch", text, &mut diagnostics).unwrap();
    let symbols = read.sheet.symbols.iter();
    let symbols = symbols.filter(|s| {
        s.designator == designator || s.instance_designators.values().any(|d| d == designator)
    });
    symbols.map(|s| s.properties.get(field).cloned()).collect()
}

/// The text without the lines that hold any of `parts`.
fn without(text: &str, parts: &[&str]) -> String {
    let lines = text.split_inclusive('\n');
    lines
        .filter(|l| !parts.iter().any(|p| l.contains(p)))
        .collect()
}

/// A sheet with an amplifier of two units, used in two places, as each KiCad from 6 on writes it.
fn sheet(version: u32) -> String {
    let own = version >= 20_221_018;
    let id = |n: u32| {
        if version < 20_220_914 {
            format!("(id {n}) ")
        } else {
            String::new()
        }
    };
    let instances = |a: &str, b: &str, unit: u32| {
        if own {
            format!(
                "\n\t\t(instances (project \"p\" (path \"/r/a\" (reference \"{a}\") (unit {unit})) (path \"/r/b\" (reference \"{b}\") (unit {unit}))))"
            )
        } else {
            String::new()
        }
    };
    let symbol = |uuid: &str, unit: u32, value: &str| {
        format!(
            "\t(symbol (lib_id \"Lib:AMP\") (at {unit}0 20 0) (unit {unit}) (uuid \"{uuid}\")\n\
             \t\t(property \"Reference\" \"U1\" {}(at 1 2 0))\n\
             \t\t(property \"Value\" \"{value}\" {}(at 1 3 0)){}\n\t)\n",
            id(0),
            id(1),
            instances("U1", "U5", unit)
        )
    };
    let root = if own {
        String::new()
    } else {
        "\t(symbol_instances\n\
         \t\t(path \"/s1\" (reference \"U1\") (unit 1) (value \"OLD\") (footprint \"\"))\n\
         \t\t(path \"/s2\" (reference \"U1\") (unit 2) (value \"OLD\") (footprint \"\"))\n\
         \t\t(path \"/x/far\" (reference \"R9\") (unit 1) (value \"1k\") (footprint \"\"))\n\t)\n"
            .to_owned()
    };
    format!(
        "(kicad_sch (version {version}) (generator eeschema)\n\t(uuid \"r\")\n\t(lib_symbols)\n{}{}{root}\t(unknown 1.50)\n)\n",
        symbol("s1", 1, "OLD"),
        symbol("s2", 2, "OLD"),
    )
}

const VERSIONS: [u32; 5] = [20_211_123, 20_230_121, 20_231_120, 20_250_114, 20_260_306];

/// KT-EDIT-5.1, KT-EDIT-5.2, KT-EDIT-5.5
#[test]
fn all_units_of_a_part_get_the_text_in_every_version() {
    for version in VERSIONS {
        for text in [sheet(version), sheet(version).replace('\n', "\r\n")] {
            let changes = [set("U1", "Value", "NEW \"1\""), set("U1", "MPN", "P-1")];
            let result = change(&text, &changes);
            assert_eq!(result.changed, [0, 1]);
            assert_eq!(result.added, [1]);
            let twice = |v: &str| vec![Some(v.to_owned()); 2];
            assert_eq!(
                values(&text_of(&result), "U1", "Value"),
                twice("NEW \"1\""),
                "{version}"
            );
            assert_eq!(
                values(&text_of(&result), "U1", "MPN"),
                twice("P-1"),
                "{version}"
            );
            let touched = ["OLD", "NEW", "MPN"];
            assert_eq!(
                without(&text_of(&result), &touched),
                without(&text, &touched)
            );
            assert_eq!(
                text_of(&result).matches('\n').count() == text_of(&result).matches("\r\n").count(),
                text.contains('\r')
            );
            // Fields have numbers before KiCad 7.
            let numbered = text_of(&result).matches("\"P-1\" (id 2)").count();
            assert_eq!(numbered, if version < 20_220_914 { 2 } else { 0 });
            let codes: Vec<_> = result.diagnostics.iter().map(|d| d.code.as_str()).collect();
            if version >= 20_221_018 {
                assert_eq!(codes, ["kicad.edit.shared-part"; 2]);
                assert_eq!(result.diagnostics[0].items, ["U1", "U5"]);
            } else {
                assert_eq!(codes, [""; 0]);
            }
        }
    }
}

/// KT-EDIT-5.5
#[test]
fn an_exhausted_field_number_only_prevents_adding_fields() {
    let numbered = |last: usize| sheet(20_211_123).replace("(id 1)", &format!("(id {last})"));
    let fields = [set("U1", "MPN", "X"), set("U1", "SKU", "Y")];
    let old = numbered(usize::MAX);
    let renamed = change(&old, &[set("U1", "Value", "NEW")]);
    assert_eq!(renamed.changed, [0]);
    assert!(matches!(
        change_fields(&old, &fields),
        Err(EditError::NotAsPlanned)
    ));
    assert!(matches!(
        change_fields(&numbered(usize::MAX - 1), &fields),
        Err(EditError::NotAsPlanned)
    ));
    let new = text_of(&change(&numbered(12), &fields));
    for number in [13, 14] {
        assert_eq!(new.matches(&format!("(id {number})")).count(), 2);
    }
}

/// KT-EDIT-5.6
#[test]
fn values_in_the_root_sheet_of_kicad_6_change_too() {
    let root = sheet(20_211_123);
    let result = change(&root, &[set("R9", "Value", "2k"), set("R9", "MPN", "P")]);
    assert_eq!(result.changed, [0]);
    assert_eq!(result.conflicts, [(1, FieldConflict::NoPart)]);
    assert_eq!(text_of(&result), root.replace("\"1k\"", "\"2k\""));

    let start = root.find("\t(symbol_instances").unwrap();
    let child = format!("{})\n", &root[..start]);
    let result = change(&child, &[set("U1", "Value", "NEW")]);

    assert_eq!(
        result.diagnostics[0].code,
        "kicad.edit.values-in-root-sheet"
    );
    assert_eq!(result.diagnostics[0].count, Some(2));
}

/// KT-EDIT-5.2, KT-EDIT-5.3, KT-EDIT-5.4
#[test]
fn a_change_that_does_not_fit_stays_out_and_the_others_are_made() {
    let text = fs::read_to_string(SENSOR).unwrap();
    let was = |was: &str, change: FieldChange| FieldChange {
        was: Some(was.to_owned()),
        ..change
    };
    let changes = [
        was("1u", set("C1", "value", "2u2")),
        was("2u2", set("C1", "Value", "4u7")),
        was("9u", set("C2", "Value", "4u7")),
        set("C2", "Value", "1u"),
        set("C99", "Value", "1u"),
        set("C2", "Reference", "C7"),
        was("", set("C2", "MPN", "P-2")),
    ];
    let result = change(&text, &changes);
    assert_eq!(result.changed, [0, 1, 6]);
    assert_eq!(result.already, [3]);
    let now = Some("1u".to_owned());
    assert_eq!(
        result.conflicts,
        [
            (2, FieldConflict::Changed { now }),
            (4, FieldConflict::NoPart),
            (5, FieldConflict::Fixed)
        ]
    );
    assert_eq!(
        values(&text_of(&result), "C1", "Value"),
        [Some("4u7".to_owned())]
    );
    assert_eq!(
        values(&text_of(&result), "C2", "MPN"),
        [Some("P-2".to_owned())]
    );

    let clash = sheet(20_250_114).replacen("(unit 2)", "(unit 1)", 1);
    let result = change(&clash, &[set("U1", "Value", "X"), set("s2", "Value", "Y")]);
    let ids = ["s1", "s2"].map(str::to_owned).to_vec();
    assert_eq!(result.conflicts, [(0, FieldConflict::SeveralParts(ids))]);
    assert_eq!(result.changed, [1]);
    assert_eq!(text_of(&result).matches("\"Y\"").count(), 1);

    for bad in ["two\nlines", "a{slash}b"] {
        match change_fields(&text, &[set("C1", "Value", bad)]) {
            Err(EditError::Refused(why)) => assert_eq!(why[0].0, 0),
            other => panic!("{other:?}"),
        }
    }
}

/// KT-EDIT-5.2
#[test]
fn only_distinct_positive_unit_numbers_allow_a_shared_designator() {
    let source = sheet(20_250_114);
    for unit in ["(unit 01)", "", "(unit 0)", "(unit 1.5)", "(unit bad)"] {
        let text = source.replacen("(unit 2)", unit, 1);
        let result = change(&text, &[set("U1", "Value", "X")]);
        let ids = ["s1", "s2"].map(str::to_owned).to_vec();
        assert_eq!(result.conflicts, [(0, FieldConflict::SeveralParts(ids))]);
        assert_eq!(text_of(&result), text);
    }
    let text = source.replacen("(unit 2)", "(unit 02)", 1);
    let result = change(&text, &[set("U1", "Value", "X")]);
    assert_eq!(result.changed, [0]);
    assert_eq!(text_of(&result).matches("\"X\"").count(), 2);
}

/// KT-EDIT-4.1, KT-EDIT-4.2, KT-EDIT-4.3
#[test]
fn fields_in_a_file_leave_a_backup_unless_the_host_wants_none() {
    let dir = Fixture::new();
    let path = dir.join("s.kicad_sch");
    fs::copy(SENSOR, &path).unwrap();
    let before = fs::read_to_string(&path).unwrap();
    let edit = |value: &str, keep| {
        change_fields_in_file(&path, &[set("C1", "Value", value)], keep).unwrap()
    };
    assert_eq!(edit("1u", Keep::Beside).backup, None);
    assert_eq!(edit("2u", Keep::Nothing).backup, None);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), 1);
    fs::write(&path, &before).unwrap();
    let backup = edit("3u", Keep::Beside).backup.unwrap();
    assert_eq!(edit("4u", Keep::Beside).backup, Some(backup.clone()));
    assert_eq!(fs::read_to_string(backup).unwrap(), before);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), 2);

    fs::write(kicad_tools::files::lock_file(&path), "").unwrap();
    let open = change_fields_in_file(&path, &[set("C1", "Value", "5u")], Keep::Beside);
    assert!(matches!(open, Err(EditError::Open { .. })));
}

/// KT-EDIT-4.2
#[test]
fn a_sheet_of_an_open_project_is_not_written() {
    let dir = Fixture::new();
    let folder = dir.join("parts/power");
    fs::create_dir_all(&folder).unwrap();
    let sheet = folder.join("s.kicad_sch");
    fs::copy(SENSOR, &sheet).unwrap();
    let edit =
        |value: &str| change_fields_in_file(&sheet, &[set("C1", "Value", value)], Keep::Nothing);
    let lock = dir.join("~main.kicad_sch.lck");
    fs::write(&lock, "").unwrap();
    // Without a project file above, a lock there is of another design.
    edit("1u").unwrap();

    fs::write(dir.join("main.kicad_pro"), "{}").unwrap();
    let before = fs::read_to_string(&sheet).unwrap();
    match edit("2u") {
        Err(EditError::Open { lock: found }) => {
            assert_eq!(found, fs::canonicalize(&lock).unwrap());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(fs::read_to_string(&sheet).unwrap(), before);

    // A project between them is the one of the sheet.
    let own = dir.join("parts/power.kicad_pro");
    fs::write(&own, "{}").unwrap();
    edit("3u").unwrap();
    fs::remove_file(own).unwrap();
    // A sheet that is a root itself.
    let root = folder.join("s.kicad_pro");
    fs::write(&root, "{}").unwrap();
    edit("4u").unwrap();
    fs::remove_file(root).unwrap();

    // The board of the project is open, its schematic is not.
    fs::remove_file(&lock).unwrap();
    fs::write(dir.join("~main.kicad_pcb.lck"), "").unwrap();
    edit("5u").unwrap();
}

/// KT-EDIT-7.5: a part leaves the simulation with all its units, and only its own flag is written.
#[test]
fn a_part_is_taken_out_of_the_simulation() {
    let text = fs::read_to_string(SENSOR).unwrap();
    let is_out = |text: &str, part: &str| {
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let read = read_schematic_sheet("s.kicad_sch", text, &mut diagnostics).unwrap();
        let part = read.sheet.symbols.iter().find(|s| s.designator == part);
        part.unwrap().exclude_from_simulation
    };
    let out = [("R1".to_owned(), true), ("R99".to_owned(), true)];
    let changed = exclude_from_simulation(&text, &out).unwrap();
    assert_eq!(changed.conflicts, [(1, FieldConflict::NoPart)]);
    let new = text_of(&changed);
    assert!(is_out(&new, "R1") && !is_out(&new, "C1") && !is_out(&text, "R1"));
    let back = exclude_from_simulation(&new, &[("R1".to_owned(), false)]).unwrap();
    assert!(!is_out(&text_of(&back), "R1"));
    let again = exclude_from_simulation(&text_of(&back), &[("R1".to_owned(), false)]).unwrap();
    assert_eq!((again.already, again.bytes), (vec![0], back.bytes));
    let old = exclude_from_simulation(&sheet(20_230_121), &[("U1".to_owned(), true)]);
    assert!(matches!(old, Err(EditError::TooOld { .. })));
    let units = exclude_from_simulation(&sheet(20_231_120), &[("U1".to_owned(), true)]).unwrap();
    assert_eq!(text_of(&units).matches("(exclude_from_sim yes)").count(), 2);
}

/// KT-EDIT-5.2
#[test]
fn design_ids_follow_the_roots_of_the_project() {
    let project = br#"{"schematic":{"top_level_sheets":[
        {"filename":"a.kicad_sch","uuid":"chosen"},
        {"filename":"b.kicad_sch","uuid":"0000-0000"},
        {"filename":"missing.kicad_sch","uuid":"unused"}
    ]}}"#;
    let load = |path: &str| match path {
        "dir/a.kicad_sch" => Some("(kicad_sch (uuid a))"),
        "dir/b.kicad_sch" => Some("(kicad_sch (uuid b))"),
        _ => None,
    };
    assert_eq!(
        design_ids("dir/a.kicad_pro", Some(project), load),
        ["chosen", "b"]
    );
    assert_eq!(design_ids("dir/a.kicad_sch", None, load), ["a"]);
}

/// KT-EDIT-5.2
#[test]
fn a_sheet_that_projects_share_has_the_parts_of_the_design_in_view() {
    // `old` copied the sheet, and its R1 is what this project calls R2.
    let symbol = |id: &str, shown: &str, own: &str, old: &str| {
        let place = |project: &str, root: &str, name: &str| {
            format!("(project \"{project}\" (path \"/{root}/s\" (reference \"{name}\") (unit 1)))")
        };
        format!(
            "\t(symbol (lib_id \"L:R\") (at 0 0 0) (unit 1) (uuid \"{id}\")\n\
             \t\t(property \"Reference\" \"{shown}\" (at 0 0 0))\n\
             \t\t(property \"Value\" \"1k\" (at 0 0 0))\n\
             \t\t(instances {} {})\n\t)\n",
            place("own", "root-1", own),
            place("old", "root-2", old)
        )
    };
    let text = format!(
        "(kicad_sch (version 20250114)\n\t(uuid \"sheet\")\n{}{})\n",
        symbol("a", "R2", "R1", "R2"),
        symbol("b", "R1", "R2", "R1")
    );
    assert_eq!(sheet_id(&text).as_deref(), Some("sheet"));
    assert_eq!(sheet_id("(kicad_pcb (uuid board))"), None);
    let changes = [set("R1", "Value", "2k")];
    for (root, changed, kept) in [
        ("root-1", "a", "b"),
        ("root-2", "b", "a"),
        // A design that the sheet does not know leaves what the sheet shows.
        ("root-3", "b", "a"),
    ] {
        let result = change_fields_of(&text, &changes, &[root.to_owned()]).unwrap();
        assert_eq!(result.changed, [0], "{root}: {:?}", result.conflicts);
        let sheet =
            read_schematic_sheet("s.kicad_sch", &text_of(&result), &mut Vec::new()).unwrap();
        let value = |id: &str| {
            let symbols = &sheet.sheet.symbols;
            let symbol = symbols.iter().find(|s| s.uid.as_deref() == Some(id));
            symbol.map(|s| s.value.clone())
        };
        assert_eq!(value(changed).as_deref(), Some("2k"), "{root}");
        assert_eq!(value(kept).as_deref(), Some("1k"), "{root}");

        let out = [("R1".to_owned(), true)];
        let excluded = exclude_from_simulation_of(&text, &out, &[root.to_owned()]).unwrap();
        let read =
            read_schematic_sheet("s.kicad_sch", &text_of(&excluded), &mut Vec::new()).unwrap();
        for symbol in &read.sheet.symbols {
            assert_eq!(
                symbol.exclude_from_simulation,
                symbol.uid.as_deref() == Some(changed),
                "{root}"
            );
        }
    }
}

/// KT-EDIT-5.7
#[test]
fn a_sheet_of_an_old_kicad_tells_which_one_to_save_it_with() {
    let why = exclude_from_simulation(&sheet(20_230_121), &[("U1".into(), true)]).unwrap_err();
    let why = why.to_string();
    assert!(why.contains("save it in KiCad 8 or newer"), "{why}");
}
