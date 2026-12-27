//! `extract_library_items` against a stand-in for KiCad (KT-TOOLS-7.15).
#![cfg(all(feature = "live-tools", unix))]
#[path = "round8_live_tools_lib/util.rs"]
mod util;

use kicad_tools::library::read_symbol;

use util::*;

const TOOL: &str = "extract_library_items";

/// A project with an empty footprint library `fp` and a symbol library `sym`, whose open board and sheets
/// have parts of libraries that are not there. The files do not have them: the changes are not saved.
fn lost(name: &str) -> Case {
    let c = Case::new(name);
    let uri = "${KIPRJMOD}/fp.pretty";
    c.put("fp-lib-table", table("fp", &[("fp", "KiCad", uri)]));
    let uri = "${KIPRJMOD}/sym.kicad_sym";
    c.put("sym-lib-table", table("sym", &[("sym", "KiCad", uri)]));
    c.put("fp.pretty/Old.kicad_mod", print("Old"));
    c.put("sym.kicad_sym", symbols("20241209", &[("A", "")]));
    let kept = |id: &str, name: &str| {
        format!(
            "(lib_symbols (symbol \"{id}\" (property \"Value\" \"{name}\" (at 0 0 0)) (symbol \"{name}_1_1\" (pin input line (at 0 0 0) (length 1) (name \"P{name}\") (number \"1\")))))"
        )
    };
    let root = sheet_with(&[("lost:A", "")]).replace("(lib_symbols)", &kept("lost:A", "A"));
    let below = sheet_with(&[("lost:B", "")])
        .replace("(lib_symbols)", &kept("lost:B", "B"))
        .replace("\"U0\"", "\"U7\"");
    {
        let mut world = c.world.lock().unwrap();
        world.board = Some(board_with(&["lost:X", "lost:X", "lost:Old"]));
        world.sheets = vec![
            ("a.kicad_sch".into(), "1".into(), root),
            ("sub.kicad_sch".into(), "2".into(), below),
        ];
        world.modified = true;
    }
    c
}

fn args(kind: &str, items: &Json) -> Json {
    json!({"kind": kind, "items": items})
}

fn refused(c: &Case, args: &Json, why: &str) {
    let error = c.call(TOOL, args).expect_err(&args.to_string());
    assert!(error.contains(why), "{args}: {error}");
}

/// KT-TOOLS-7.15
#[test]
fn a_footprint_of_the_open_board_goes_into_a_library() {
    let c = lost("extract-footprint");
    let mut call = args(
        "footprint",
        &json!([{"reference": "R0", "to": "fp"}, {"id": "lost:X", "to": "fp:Mine"}]),
    );
    call["dry_run"] = json!(true);
    assert_eq!(c.call(TOOL, &call).unwrap()["applied"], json!(false));
    assert!(!c.at("fp.pretty/X.kicad_mod").exists());

    call["dry_run"] = json!(false);
    let done = c.call(TOOL, &call).unwrap();
    assert_eq!(done["applied"], json!(true));
    let ids = json!([{"id": "fp:X", "reference": "R0"}, {"id": "fp:Mine", "reference": "R0"}]);
    assert_eq!(done["items"], ids);
    for name in ["X", "Mine"] {
        let text = c.read(&format!("fp.pretty/{name}.kicad_mod"));
        assert!(
            text.starts_with(&format!("(footprint \"{name}\"")),
            "{text}"
        );
        assert!(
            text.contains("REF**") && !text.contains("(at 10 10)"),
            "{text}"
        );
    }

    c.call("restore_library_backup", json!({"backup": done["backup"]}))
        .unwrap();
    assert!(!c.at("fp.pretty/X.kicad_mod").exists());
}

/// KT-TOOLS-7.15: from a sheet below the root too.
#[test]
fn symbols_of_the_open_sheets_go_into_a_library() {
    let c = lost("extract-symbol");
    let call = args(
        "symbol",
        &json!([{"reference": "U0", "to": "sym:New"}, {"reference": "U7", "to": "sym"}]),
    );
    c.call(TOOL, &call).unwrap();
    let text = c.read("sym.kicad_sym");
    for (name, pin) in [("New", "PA"), ("B", "PB")] {
        assert_eq!(read_symbol(&text, name).unwrap().item.pins[0].name, pin);
    }
    assert_eq!(read_symbol(&text, "A").unwrap().item.pins, []);
}

/// KT-TOOLS-7.15
#[test]
fn a_taken_name_needs_replace() {
    let c = lost("extract-replace");
    for (kind, item, file) in [
        (
            "symbol",
            json!({"id": "lost:A", "to": "sym"}),
            "sym.kicad_sym",
        ),
        (
            "footprint",
            json!({"id": "lost:Old", "to": "fp"}),
            "fp.pretty/Old.kicad_mod",
        ),
    ] {
        let before = c.read(file);
        let mut call = args(kind, &json!([item]));
        refused(&c, &call, "already");
        assert_eq!(c.read(file), before);
        call["replace"] = json!(true);
        c.call(TOOL, &call).unwrap();
        assert_ne!(c.read(file), before);
    }
}

/// KT-TOOLS-7.15
#[test]
fn what_is_unclear_is_refused() {
    let c = lost("extract-refused");
    let one = |item: Json| args("footprint", &json!([item]));
    refused(&c, &one(json!({"to": "fp"})), "either reference or id");
    let both = json!({"reference": "R0", "id": "lost:X", "to": "fp"});
    refused(&c, &one(both), "either reference or id");
    refused(&c, &one(json!({"reference": "R9", "to": "fp"})), "R9");
    refused(&c, &one(json!({"reference": "R0", "to": "none"})), "none");
    let twice = json!([{"reference": "R0", "to": "fp"}, {"reference": "R1", "to": "fp:X"}]);
    refused(&c, &args("footprint", &twice), "two items");
    refused(&c, &args("footprint", &json!([])), "empty");
    c.world.lock().unwrap().board = None;
    let call = one(json!({"reference": "R0", "to": "fp"}));
    refused(&c, &call, "no board is open");
}
