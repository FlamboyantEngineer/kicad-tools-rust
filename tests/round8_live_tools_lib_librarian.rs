//! The library tools against a stand-in for KiCad (KT-TOOLS-7).
#![cfg(all(feature = "live", unix))]
#[path = "round8_live_tools_lib/util.rs"]
mod util;

use std::borrow::Borrow;
use std::path::Path;

use util::*;

/// A project with a footprint library `fp` of `X` and `Y`.
fn prints(name: &str) -> Case {
    let c = Case::new(name);
    c.put(
        "fp-lib-table",
        table("fp", &[("fp", "KiCad", "${KIPRJMOD}/fp.pretty")]),
    );
    c.put("fp.pretty/X.kicad_mod", print("X"));
    c.put("fp.pretty/Y.kicad_mod", print("Y"));
    c
}

fn put(path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let path = path.as_ref();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn items(action: &str, kind: &str, id: &str, to: &str) -> Json {
    let mut item = json!({ "id": id });
    if !to.is_empty() {
        item["to"] = json!(to);
    }
    json!({"action": action, "kind": kind, "items": [item]})
}

fn manage(action: &str, library: &str) -> Json {
    json!({"action": action, "kind": "footprint", "library": library})
}

fn with(mut args: Json, more: &Json) -> Json {
    for (key, value) in more.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

fn refused(c: &Case, tool: &str, args: impl Borrow<Json>, why: &str) {
    let args = args.borrow();
    let error = c.call(tool, args).expect_err(&args.to_string());
    assert!(error.contains(why), "{args}: {error}");
}

/// A sheet with a sheet below it, named `file`.
fn parent_of(file: &str) -> String {
    let empty = sheet_with(&[]);
    let start = empty.trim_end().trim_end_matches(')');
    format!(
        "{start}\t(sheet (at 1 1) (size 5 5) (uuid \"s1\") (property \"Sheetname\" \"S1\" (at 0 0 0)) (property \"Sheetfile\" \"{file}\" (at 0 0 0)))\n)\n"
    )
}

/// KT-TOOLS-7.4
#[test]
fn what_only_the_open_board_uses_stays() {
    let c = prints("unsaved");
    {
        let mut w = c.world.lock().unwrap();
        w.board = Some(board_with(&["fp:X"]));
        w.modified = true;
    }
    let tool = "manage_library_items";
    refused(
        &c,
        tool,
        items("delete", "footprint", "fp:X", ""),
        "still used",
    );
    refused(&c, "manage_library", manage("delete", "fp"), "still used");
    refused(&c, "manage_library", manage("remove", "fp"), "still used");
    refused(
        &c,
        tool,
        items("move", "footprint", "fp:X", "fp:Z"),
        "save it first",
    );
    let rename = with(manage("rename", "fp"), &json!({"new_name": "mine"}));
    refused(&c, "manage_library", rename, "save it first");
    assert!(c.at("fp.pretty/X.kicad_mod").exists());
    // What it does not use is free.
    c.call(tool, items("delete", "footprint", "fp:Y", ""))
        .unwrap();
}

/// KT-TOOLS-7.4: a sheet too, when it is new and has no file.
#[test]
fn what_only_an_open_sheet_uses_stays() {
    let c = Case::new("unsaved-sheet");
    c.put(
        "sym-lib-table",
        table("sym", &[("my", "KiCad", "${KIPRJMOD}/my.kicad_sym")]),
    );
    c.put("my.kicad_sym", symbols("20241209", &[("A", ""), ("B", "")]));
    c.put("a.kicad_sch", sheet_with(&[]));
    {
        let mut w = c.world.lock().unwrap();
        w.modified = true;
        w.sheets = vec![
            (
                "a.kicad_sch".into(),
                "1".into(),
                parent_of("${KIPRJMOD}/new/s.kicad_sch"),
            ),
            (
                "${KIPRJMOD}/new/s.kicad_sch".into(),
                "2".into(),
                sheet_with(&[("my:A", "")]),
            ),
        ];
    }
    let found = c
        .call(
            "find_library_uses",
            json!({"kind": "symbol", "library": "my:A"}),
        )
        .unwrap();
    assert_eq!(found["uses"][0]["file"], "new/s.kicad_sch", "{found}");
    let tool = "manage_library_items";
    refused(
        &c,
        tool,
        items("delete", "symbol", "my:A", ""),
        "still used",
    );
    refused(
        &c,
        tool,
        items("move", "symbol", "my:A", "my:C"),
        "save it first",
    );
}

/// The global table names KiCad's own, which lists its libraries.
fn with_stock(c: &Case) {
    let stock = c.root.join("stock");
    put(
        stock.join("footprints/Resistor_SMD.pretty/R_0603.kicad_mod"),
        print("R_0603"),
    );
    put(
        stock.join("template/fp-lib-table"),
        table(
            "fp",
            &[(
                "Resistor_SMD",
                "KiCad",
                "${KICAD11_FOOTPRINT_DIR}/Resistor_SMD.pretty",
            )],
        ),
    );
    put(
        c.root.join("settings/fp-lib-table"),
        table(
            "fp",
            &[("KiCad", "Table", "${KICAD11_TEMPLATE_DIR}/fp-lib-table")],
        ),
    );
}

/// KT-TOOLS-7.10
#[test]
fn libraries_of_a_nested_table_are_known() {
    let c = prints("nested");
    with_stock(&c);
    let global = c.root.join("settings/fp-lib-table");
    let before = std::fs::read(&global).unwrap();
    c.put("a.kicad_pcb", board_with(&["Resistor_SMD:R_0603"]));
    let uses = json!({"kind": "footprint", "library": "Resistor_SMD:R_0603"});
    assert_eq!(c.call("find_library_uses", uses).unwrap()["total"], 1);
    let below = json!({"kind": "footprint", "library": "KiCad"});
    assert_eq!(c.call("find_library_uses", below).unwrap()["total"], 1);
    c.call(
        "manage_library_items",
        items("copy", "footprint", "Resistor_SMD:R_0603", "fp:R"),
    )
    .unwrap();
    assert!(c.read("fp.pretty/R.kicad_mod").contains("\"R\""));
    c.call(
        "compare_footprints",
        json!({"library": "fp", "with": "Resistor_SMD"}),
    )
    .unwrap();

    let global_scope = json!({"scope": "global", "outside": true});
    let remove = with(manage("remove", "KiCad"), &global_scope);
    refused(&c, "manage_library", remove.clone(), "still used");
    for action in ["delete", "rename", "move", "set_path"] {
        let more = json!({"scope": "global", "outside": true, "new_name": "K", "path": "k.pretty"});
        let args = with(manage(action, "KiCad"), &more);
        refused(&c, "manage_library", args, "table of libraries");
    }
    // KiCad's own table is not changed either.
    let own = with(manage("remove", "Resistor_SMD"), &global_scope);
    let own = with(own, &json!({"ignore_uses": true}));
    refused(&c, "manage_library", own, "came with KiCad");
    assert_eq!(std::fs::read(&global).unwrap(), before);
    // Unused, the row can go, and nothing else.
    c.put("a.kicad_pcb", board_with(&[]));
    c.call("manage_library", remove).unwrap();
    assert!(!std::fs::read_to_string(&global).unwrap().contains("Table"));
    assert!(c.root.join("stock/template/fp-lib-table").exists());
}

/// KT-TOOLS-7.10
#[test]
fn tables_that_name_each_other_come_to_an_end() {
    let c = prints("cycle");
    let row = |name: &'static str| (name, "Table", "${KIPRJMOD}/one/fp-lib-table");
    let more = table(
        "fp",
        &[
            row("one"),
            ("fp", "KiCad", "${KIPRJMOD}/fp.pretty"),
            ("lost", "Table", "${NOWHERE}/t"),
        ],
    );
    c.put("fp-lib-table", more);
    c.put(
        "one/fp-lib-table",
        table(
            "fp",
            &[
                ("back", "Table", "${KIPRJMOD}/fp-lib-table"),
                row("self"),
                ("deep", "KiCad", "${KIPRJMOD}/deep.pretty"),
            ],
        ),
    );
    c.put("deep.pretty/D.kicad_mod", print("D"));
    c.put("a.kicad_pcb", board_with(&["deep:D"]));
    c.call(
        "manage_library_items",
        items("copy", "footprint", "deep:D", "fp:D"),
    )
    .unwrap();
    refused(&c, "manage_library", manage("remove", "one"), "still used");
    refused(
        &c,
        "manage_library",
        manage("remove", "lost"),
        "cannot tell",
    );
    let why = "the table lost could not be read";
    refused(
        &c,
        "compare_footprints",
        json!({"library": "gone", "with": "fp"}),
        why,
    );
    // A library in it is renamed where it is listed.
    let rename = with(manage("rename", "deep"), &json!({"new_name": "low"}));
    c.call("manage_library", rename).unwrap();
    assert!(c.read("one/fp-lib-table").contains("\"low\""));
    assert!(c.read("a.kicad_pcb").contains("\"low:D\""));

    // More than the limit, each in the next.
    for n in 0..12 {
        let next = format!("${{KIPRJMOD}}/t{}", n + 1);
        c.put(&format!("t{n}"), table("fp", &[("t", "Table", &next)]));
    }
    c.put(
        "fp-lib-table",
        table("fp", &[("top", "Table", "${KIPRJMOD}/t0")]),
    );
    refused(&c, "manage_library", manage("remove", "top"), "8 deep");
}

/// KT-TOOLS-7.1, KT-TOOLS-7.4
#[test]
fn sheets_are_found_wherever_they_are() {
    for (name, file) in [
        ("outside", "../common/s.kicad_sch"),
        ("subproject", "psu/s.kicad_sch"),
        ("underscore", "_shared/s.kicad_sch"),
        ("variable", "${KIPRJMOD}/_shared/s.kicad_sch"),
        ("far", "../../far/s.kicad_sch"),
    ] {
        let c = Case::new(&format!("sheets-{name}"));
        c.put(
            "sym-lib-table",
            table("sym", &[("my", "KiCad", "${KIPRJMOD}/my.kicad_sym")]),
        );
        c.put("my.kicad_sym", symbols("20241209", &[("A", ""), ("B", "")]));
        let on_disk = file.trim_start_matches("${KIPRJMOD}/");
        let (root, sub) = (parent_of(file), sheet_with(&[("my:A", "")]));
        c.put("a.kicad_sch", &root);
        c.put(on_disk, &sub);
        if name == "subproject" {
            c.put("psu/psu.kicad_pro", "{}");
        }
        let uses = json!({"kind": "symbol", "library": "my:A"});
        let found = c.call("find_library_uses", uses).unwrap();
        assert_eq!(found["total"], 1, "{name}: {found}");
        let tool = "manage_library_items";
        refused(
            &c,
            tool,
            items("delete", "symbol", "my:A", ""),
            "still used",
        );
        let moved = items("move", "symbol", "my:A", "my:C");
        if name == "far" {
            refused(&c, tool, moved.clone(), "outside allows it");
        }
        // The open schematic has the sheet, wherever it is.
        c.world.lock().unwrap().sheets = vec![
            ("a.kicad_sch".into(), "1".into(), root),
            (file.into(), "2".into(), sub),
        ];
        c.call(tool, with(moved, &json!({"outside": true})))
            .unwrap();
        assert!(c.read(on_disk).contains("\"my:C\""), "{name}");
    }
}

/// KT-TOOLS-7.4: a sheet that cannot be found may use anything.
#[test]
fn a_sheet_that_is_missing_blocks_a_delete() {
    for (name, file) in [
        ("gone", "../common/none.kicad_sch"),
        ("unknown", "${TEAM_SHEETS}/s.kicad_sch"),
        ("device", "/dev/zero"),
        ("damaged", "../common/bad.kicad_sch"),
    ] {
        let c = prints(&format!("missing-{name}"));
        c.put("a.kicad_sch", parent_of(file));
        c.put("../common/bad.kicad_sch", "(kicad_sch (symbol");
        let delete = items("delete", "footprint", "fp:X", "");
        refused(&c, "manage_library_items", delete.clone(), "cannot tell");
        refused(&c, "manage_library", manage("remove", "fp"), "cannot tell");
        let uses = json!({"kind": "footprint", "library": "fp"});
        let found = c.call("find_library_uses", uses).unwrap();
        assert!(found["not_searched"][0].is_string(), "{found}");
        if name != "damaged" {
            let rename = items("move", "footprint", "fp:Y", "fp:Z");
            let done = c.call("manage_library_items", rename).unwrap();
            assert!(done["notes"].to_string().contains("sheet"), "{done}");
        }
        let forced = with(delete, &json!({"ignore_uses": true}));
        c.call("manage_library_items", forced).unwrap();
        assert!(!c.at("fp.pretty/X.kicad_mod").exists());
    }
}

/// KT-TOOLS-7.1, KT-TOOLS-7.3
#[test]
fn global_symbols_keep_their_footprints() {
    let c = prints("global-symbols");
    let mine = c.root.join("settings/mine.kicad_sym");
    let field = "(property \"Footprint\" \"fp:X\" (at 0 0 0))";
    put(&mine, symbols("20241209", &[("Q", field)]));
    put(
        c.root.join("settings/sym-lib-table"),
        table("sym", &[("mine", "KiCad", text(&mine))]),
    );
    let uses = json!({"kind": "footprint", "library": "fp:X"});
    assert_eq!(c.call("find_library_uses", uses).unwrap()["total"], 1);
    let tool = "manage_library_items";
    refused(
        &c,
        tool,
        items("delete", "footprint", "fp:X", ""),
        "still used",
    );
    // Other projects may have another library of this name: only the global table speaks for it.
    let dry = json!({"outside": true, "dry_run": true});
    let moved = items("move", "footprint", "fp:X", "fp:Z");
    let done = c.call(tool, with(moved.clone(), &dry)).unwrap();
    assert!(
        done["notes"].to_string().contains("mine.kicad_sym"),
        "{done}"
    );
    std::fs::rename(c.at("fp-lib-table"), c.root.join("settings/fp-lib-table")).unwrap();
    put(
        c.root.join("settings/fp-lib-table"),
        table("fp", &[("fp", "KiCad", text(&c.at("fp.pretty")))]),
    );
    refused(&c, tool, moved.clone(), "outside allows it");
    c.call(tool, with(moved, &json!({"outside": true})))
        .unwrap();
    assert!(std::fs::read_to_string(&mine).unwrap().contains("fp:Z"));
}

/// KT-TABLE-2.6, KT-TOOLS-7.2
#[test]
fn a_derived_symbol_keeps_its_parent() {
    let c = Case::new("derived");
    let both = [
        ("one", "KiCad", "${KIPRJMOD}/one.kicad_sym"),
        ("two", "KiCad", "${KIPRJMOD}/two.kicad_sym"),
    ];
    c.put("sym-lib-table", table("sym", &both));
    let about = |what: &str| format!("(property \"Description\" \"{what}\" (at 0 0 0))");
    let (opamp, relay) = (about("opamp"), about("a relay"));
    let one = [
        ("BASE", opamp.as_str()),
        ("LM358", "(extends \"BASE\")"),
        ("LM258", "(extends \"BASE\")"),
    ];
    c.put("one.kicad_sym", symbols("20241209", &one));
    c.put("two.kicad_sym", symbols("20241209", &[("BASE", &relay)]));
    let tool = "manage_library_items";
    let alone = items("copy", "symbol", "one:LM358", "two:LM358");
    refused(&c, tool, alone.clone(), "another symbol BASE");
    // The child is given first; the parent gets another name.
    let two =
        json!([{"id": "one:LM358", "to": "two:LM358"}, {"id": "one:BASE", "to": "two:OPAMP"}]);
    c.call(
        tool,
        json!({"action": "copy", "kind": "symbol", "items": two}),
    )
    .unwrap();
    let text = c.read("two.kicad_sym");
    let child = &text[text.find("(symbol \"LM358\"").unwrap()..];
    assert!(child.contains("(extends \"OPAMP\")"), "{text}");
    assert!(text.contains("(symbol \"BASE\"") && !text.contains("(extends \"BASE\")"));
    // The same parent is no trouble, whatever its ids.
    c.put(
        "two.kicad_sym",
        symbols("20241209", &[("BASE", &format!("(uuid \"1\") {opamp}"))]),
    );
    c.call(tool, alone).unwrap();
}

/// KT-TOOLS-7.2: KiCad 10 keeps its symbols in a folder, a file for each.
#[test]
fn a_symbol_comes_from_a_folder_of_symbols() {
    let c = Case::new("symdir");
    let stock = c.root.join("stock/symbols/Device.kicad_symdir");
    put(stock.join("R.kicad_sym"), symbols("20241209", &[("R", "")]));
    put(
        stock.join("R_US.kicad_sym"),
        symbols("20241209", &[("R_US", "(extends \"R\")")]),
    );
    c.put(
        "sym-lib-table",
        table(
            "sym",
            &[
                (
                    "Device",
                    "KiCad",
                    "${KICAD11_SYMBOL_DIR}/Device.kicad_symdir",
                ),
                ("my", "KiCad", "${KIPRJMOD}/my.kicad_sym"),
            ],
        ),
    );
    c.put("my.kicad_sym", symbols("20241209", &[]));
    let tool = "manage_library_items";
    let two = json!([{"id": "Device:R_US", "to": "my:US"}, {"id": "Device:R", "to": "my:RES"}]);
    c.call(
        tool,
        json!({"action": "copy", "kind": "symbol", "items": two}),
    )
    .unwrap();
    let text = c.read("my.kicad_sym");
    assert!(text.contains("(extends \"RES\")"), "{text}");
    let missing = items("copy", "symbol", "Device:none", "my:N");
    refused(&c, tool, missing, "none.kicad_sym is missing");
    let back = items("copy", "symbol", "my:RES", "Device:RES");
    refused(&c, tool, back, "only .kicad_sym files");
}

/// KT-TOOLS-7.4
#[test]
fn a_library_whose_place_is_unknown_can_be_used() {
    let c = Case::new("variables");
    let rows = [
        ("own", "KiCad", "${TEAM_LIBS}/own.pretty"),
        ("free", "KiCad", "${TEAM_LIBS}/free.pretty"),
    ];
    c.put("fp-lib-table", table("fp", &rows));
    c.put("a.kicad_pcb", board_with(&["own:X"]));
    refused(&c, "manage_library", manage("remove", "own"), "still used");
    let uses = json!({"kind": "footprint", "library": "own"});
    let found = c.call("find_library_uses", uses).unwrap();
    assert_eq!(found["total"], 1);
    assert_eq!(found["not_searched"].as_array().unwrap().len(), 2);
    c.call("manage_library", manage("remove", "free")).unwrap();
    // A name does not depend on the place either.
    let rename = with(manage("rename", "own"), &json!({"new_name": "team"}));
    assert_eq!(
        c.call("manage_library", rename).unwrap()["files_with_uses"],
        1
    );
    assert!(c.read("a.kicad_pcb").contains("\"team:X\""));
}

/// KT-TOOLS-7.11
#[test]
fn installed_libraries_and_the_systems_variables_are_known() {
    let c = Case::new("installed");
    let settings = c.root.join("settings");
    put(
        settings.join("user/3rdparty/footprints/pcm.pretty/P.kicad_mod"),
        print("P"),
    );
    // Cargo sets this one for every test.
    let common =
        json!({"environment": {"vars": {"CARGO_PKG_NAME": "/configured", "OWN": text(&c.dir())}}});
    put(settings.join("kicad_common.json"), common.to_string());
    let rows = [
        ("pcm", "KiCad", "${KICAD11_3RD_PARTY}/footprints/pcm.pretty"),
        ("system", "KiCad", "/x/${CARGO_PKG_NAME}/v.pretty"),
        ("fp", "KiCad", "${OWN}/fp.pretty"),
    ];
    c.put("fp-lib-table", table("fp", &rows));
    c.put("fp.pretty/X.kicad_mod", print("X"));
    c.call(
        "manage_library_items",
        items("copy", "footprint", "pcm:P", "fp:P"),
    )
    .unwrap();
    let system = json!({"library": "system", "with": "fp"});
    refused(&c, "compare_footprints", system, "/x/kicad-tools/v.pretty");
}

/// KT-LIMIT-1.3
#[test]
fn a_name_that_is_not_utf8_is_no_panic() {
    use std::os::unix::ffi::OsStrExt;
    let c = prints("utf8");
    let odd = c
        .dir()
        .join(std::ffi::OsStr::from_bytes(b"ger\xe4t.kicad_pcb"));
    std::fs::write(&odd, board_with(&["fp:X"])).unwrap();
    let uses = json!({"kind": "footprint", "library": "fp"});
    assert_eq!(c.call("find_library_uses", uses).unwrap()["total"], 1);
    let tool = "manage_library_items";
    refused(
        &c,
        tool,
        items("delete", "footprint", "fp:X", ""),
        "still used",
    );
    refused(
        &c,
        tool,
        items("move", "footprint", "fp:X", "fp:Z"),
        "not UTF-8",
    );
    assert!(c.at("fp.pretty/X.kicad_mod").exists());
}

/// KT-TOOLS-7.4
#[test]
fn a_library_far_away_has_to_be_allowed() {
    let c = Case::new("outside");
    let make = |path: &Path| with(manage("create", "far"), &json!({"path": text(path)}));
    let far = c.root.join("far/new.pretty");
    refused(&c, "manage_library", make(&far), "outside allows it");
    let stock = c.root.join("stock/footprints/new.pretty");
    let forced = with(make(&stock), &json!({"outside": true}));
    refused(&c, "manage_library", forced, "came with KiCad");
    // A link in the project does not make it nearer.
    std::fs::create_dir_all(c.root.join("far")).unwrap();
    std::os::unix::fs::symlink(c.root.join("far"), c.at("near")).unwrap();
    let linked = c.at("near/new.pretty");
    refused(&c, "manage_library", make(&linked), "outside allows it");
    assert!(!far.exists() && !stock.exists());
    assert!(!c.at("fp-lib-table").exists() && !c.at("library-backups").exists());
    c.call(
        "manage_library",
        with(make(&far), &json!({"outside": true})),
    )
    .unwrap();
    assert!(far.is_dir());
}

/// KT-TOOLS-7.12
#[test]
fn a_design_without_a_project_is_refused() {
    let c = Case::new("no-project");
    c.world.lock().unwrap().folder = "".into();
    let far = c.root.join("far/new.kicad_sym");
    let make = json!({"action": "create", "kind": "symbol", "library": "far", "path": text(&far), "outside": true});
    refused(&c, "manage_library", make, "in no project");
    refused(&c, "restore_library_backup", json!({}), "in no project");
}

/// KT-TOOLS-7.7: the names in a backup are not trusted.
#[test]
fn a_backup_does_not_reach_outside_with_dots() {
    let c = Case::new("dots");
    let far = c.root.join("far.txt");
    std::fs::write(&far, "precious").unwrap();
    let path = format!("{}/../../far.txt", c.dir().display());
    let files = json!([{"path": path, "before": "0", "after": "0"}]);
    let about = json!({"title": "t", "time": 1, "files": files});
    c.put("library-backups/1-0/backup.json", about.to_string());
    c.put("library-backups/1-0/0", "taken");
    let back = json!({"backup": "1-0", "force": true});
    assert!(c.call("restore_library_backup", back).is_err());
    assert_eq!(std::fs::read_to_string(&far).unwrap(), "precious");
}

/// KT-TOOLS-7.2
#[test]
fn an_empty_library_is_deleted_with_its_folder() {
    let c = Case::new("empty");
    let make = with(manage("create", "e"), &json!({"path": "e.pretty"}));
    c.call("manage_library", make.clone()).unwrap();
    let dry = with(manage("delete", "e"), &json!({"dry_run": true}));
    let plan = c.call("manage_library", dry).unwrap();
    assert!(plan["files"].to_string().contains("e.pretty"), "{plan}");
    assert!(c.at("e.pretty").exists());
    c.call("manage_library", manage("delete", "e")).unwrap();
    assert!(!c.at("e.pretty").exists());
    c.call("manage_library", make).unwrap();
}

/// KT-TOOLS-7.9
#[test]
fn a_comparison_goes_on_past_damaged_files_and_folders() {
    let c = prints("compare");
    c.put(
        "other.pretty/X.kicad_mod",
        print("X").replace("(size 1 1)", "(size 2 1)"),
    );
    c.put("other.pretty/Y.kicad_mod", "(footprint \"Y\" (");
    c.put("fp.pretty/.git/HEAD", "ref");
    let args = json!({"library": "fp", "with": "other.pretty"});
    let done = c.call("compare_footprints", args).unwrap();
    assert_eq!(done["counts"], json!({"changed": 1, "unreadable": 1}));
    let error = done["footprints"][1]["error"].as_str().unwrap();
    assert!(error.contains("other.pretty/Y.kicad_mod"), "{error}");
    // What moves with a library has to be known.
    let away = with(manage("move", "fp"), &json!({"path": "far.pretty"}));
    refused(&c, "manage_library", away, "is a folder in the library");
}

/// KT-TOOLS-7.4: footprints had another keyword before KiCad 6.
#[test]
fn a_board_of_kicad_5_counts() {
    let c = prints("five");
    let old = "(kicad_pcb (version 20171130) (host pcbnew 5.1) (layers (0 F.Cu signal)) (net 0 \"\")\n (module fp:X (layer F.Cu) (tedit 0) (tstamp 1) (at 10 10) (fp_text reference R1 (at 0 0) (layer F.SilkS)))\n)\n";
    c.put("old/b.kicad_pcb", old);
    let uses = json!({"kind": "footprint", "library": "fp"});
    let found = c.call("find_library_uses", uses).unwrap();
    assert_eq!(found["uses"][0]["used_by"], json!(["R1"]));
    let tool = "manage_library_items";
    refused(
        &c,
        tool,
        items("delete", "footprint", "fp:X", ""),
        "still used",
    );
    let done = c
        .call(tool, items("move", "footprint", "fp:X", "fp:Z"))
        .unwrap();
    assert!(c.read("old/b.kicad_pcb").contains("fp:Z"), "{done}");
}

/// KT-TOOLS-7.13
#[test]
fn the_global_table_is_changed_when_asked_for() {
    let c = prints("global");
    let global = c.root.join("settings/fp-lib-table");
    let own = c.root.join("settings/own.pretty");
    put(own.join("A.kicad_mod"), print("A"));
    put(&global, table("fp", &[("Device", "KiCad", text(&own))]));
    c.put("a.kicad_pcb", board_with(&["Device:A"]));
    let rename = with(manage("rename", "Device"), &json!({"new_name": "D"}));
    refused(
        &c,
        "manage_library",
        rename.clone(),
        "scope global allows it",
    );
    let done = c
        .call("manage_library", with(rename, &json!({"scope": "global"})))
        .unwrap();
    assert!(
        done["notes"].to_string().contains("Other projects"),
        "{done}"
    );
    assert!(c.read("a.kicad_pcb").contains("\"D:A\""));
    // A new library of the same name hides it.
    c.put("dev.pretty/A.kicad_mod", print("A"));
    let add = with(manage("add", "D"), &json!({"path": "dev.pretty"}));
    let done = c.call("manage_library", add).unwrap();
    let note = done["notes"][0].as_str().unwrap();
    assert!(
        note.contains("global table") && note.contains("1 places"),
        "{note}"
    );
}

/// KT-TOOLS-7.14
#[test]
fn links_stay_links_and_read_only_files_stay_as_they_are() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let c = Case::new("links");
    let team = c.root.join("team");
    let real = team.join("t.kicad_sym");
    put(&real, symbols("20241209", &[("A", ""), ("B", "")]));
    put(team.join("t.pretty/X.kicad_mod"), print("X"));
    symlink(&real, c.at("t.kicad_sym")).unwrap();
    symlink(team.join("t.pretty"), c.at("t.pretty")).unwrap();
    let rows = [
        ("t", "KiCad", "${KIPRJMOD}/t.kicad_sym"),
        ("ro", "KiCad", "${KIPRJMOD}/ro.kicad_sym"),
    ];
    c.put("sym-lib-table", table("sym", &rows));
    c.put(
        "fp-lib-table",
        table("fp", &[("t", "KiCad", "${KIPRJMOD}/t.pretty")]),
    );
    c.put("ro.kicad_sym", symbols("20241209", &[("A", "")]));
    std::fs::set_permissions(c.at("ro.kicad_sym"), PermissionsExt::from_mode(0o444)).unwrap();
    let tool = "manage_library_items";
    let outside = json!({"outside": true});
    for (kind, id, to) in [("symbol", "t:A", "t:C"), ("footprint", "t:X", "t:Z")] {
        let moved = items("move", kind, id, to);
        refused(&c, tool, moved.clone(), "outside allows it");
        c.call(tool, with(moved, &outside)).unwrap();
    }
    assert!(c.at("t.kicad_sym").is_symlink() && c.at("t.pretty").is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("\"C\""));
    assert!(team.join("t.pretty/Z.kicad_mod").exists());
    let ro = items("move", "symbol", "ro:A", "ro:C");
    refused(&c, tool, ro, "read-only");
    // To delete a library that is a link takes the link away, not the team's file.
    let delete = json!({"action": "delete", "kind": "symbol", "library": "t"});
    let done = c.call("manage_library", delete).unwrap();
    assert!(done["notes"].to_string().contains("is a link"), "{done}");
    assert!(real.exists() && !c.at("t.kicad_sym").is_symlink());
}

/// KT-TOOLS-7: the project's folder may be named by a link.
#[test]
fn a_project_named_by_a_link_works() {
    let c = prints("linked-project");
    let link = c.root.join("alias");
    std::os::unix::fs::symlink(c.dir(), &link).unwrap();
    c.world.lock().unwrap().folder.clone_from(&link);
    c.put("a.kicad_pcb", board_with(&["fp:X"]));
    let moved = items("move", "footprint", "fp:X", "fp:Z");
    let done = c.call("manage_library_items", moved).unwrap();
    assert_eq!(done["files_with_uses"], 1);
    c.put("new.pretty/A.kicad_mod", print("A"));
    let path = link.join("new.pretty");
    let add = with(manage("add", "new"), &json!({"path": text(&path)}));
    let done = c.call("manage_library", add).unwrap();
    assert_eq!(done["address"], "${KIPRJMOD}/new.pretty");
}

/// KT-TOOLS-1.2
#[test]
fn an_item_takes_no_unknown_argument() {
    let c = prints("unknown");
    let item = json!([{"id": "fp:X", "to": "fp:Z", "too": 5}]);
    let args = json!({"action": "move", "kind": "footprint", "items": item});
    refused(&c, "manage_library_items", args, "too");
}

/// The designs are read once, not for every item.
#[test]
fn many_items_are_deleted_in_one_search() {
    let c = Case::new("many");
    let names: Vec<_> = (0..200).map(|i| format!("S{i:04}")).collect();
    let list: Vec<_> = names.iter().map(|s| (s.as_str(), "")).collect();
    c.put(
        "sym-lib-table",
        table("sym", &[("m", "KiCad", "${KIPRJMOD}/m.kicad_sym")]),
    );
    c.put("m.kicad_sym", symbols("20241209", &list));
    c.put("a.kicad_pcb", board_with(&vec!["fp:X"; 4000]));
    let delete = |count: usize| {
        let items: Vec<_> = names[..count]
            .iter()
            .map(|n| json!({"id": format!("m:{n}")}))
            .collect();
        let start = std::time::Instant::now();
        let args = json!({"action": "delete", "kind": "symbol", "items": items, "dry_run": true});
        c.call("manage_library_items", args).unwrap();
        start.elapsed()
    };
    let (one, all) = (delete(1), delete(200));
    assert!(all < one * 40, "one item {one:?}, 200 items {all:?}");
}

/// KT-TOOLS-7.7: a library without footprints is a folder and no file, which comes and goes too.
#[test]
fn a_restore_takes_back_folders() {
    let c = Case::new("folders");
    let restore = |backup: &Json| {
        let back = json!({"backup": backup});
        c.call("restore_library_backup", back).unwrap()["backup"].clone()
    };
    let make = with(manage("create", "e"), &json!({"path": "libs/e.pretty"}));
    let made = c.call("manage_library", make.clone()).unwrap();
    let undone = restore(&made["backup"]);
    assert!(!c.at("libs").exists());
    restore(&undone);
    assert!(c.at("libs/e.pretty").is_dir());
    // What is in it by now stays, and so do its folders.
    c.put("libs/e.pretty/X.kicad_mod", print("X"));
    restore(&made["backup"]);
    assert!(c.at("libs/e.pretty/X.kicad_mod").exists());
}

/// KT-TOOLS-7.7: `outside` allows the place, and still looks whether the file changed since.
#[test]
fn a_restore_outside_needs_no_force() {
    let c = Case::new("restore-outside");
    let far = c.root.join("far/new.kicad_sym");
    let make = with(
        json!({"action": "create", "kind": "symbol", "library": "far", "path": text(&far)}),
        &json!({"outside": true}),
    );
    let made = c.call("manage_library", make).unwrap();
    let back = json!({"backup": made["backup"]});
    refused(&c, "restore_library_backup", back.clone(), "outside brings");
    let back = with(back, &json!({"outside": true}));
    let library = std::fs::read_to_string(&far).unwrap();
    std::fs::write(&far, format!("{library}\n")).unwrap();
    refused(&c, "restore_library_backup", back.clone(), "changed after");
    std::fs::write(&far, library).unwrap();
    c.call("restore_library_backup", back).unwrap();
    assert!(!far.exists() && !far.parent().unwrap().exists());
}
