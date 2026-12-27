//! Pictures and measuring against stand-ins for KiCad and for `kicad-cli` (KT-TOOLS-8).
#![cfg(all(feature = "live-tools", unix))]
#[path = "round8_live_tools_lib/util.rs"]
mod util;

use std::path::{Path, PathBuf};

use kicad_tools::live::proto::Message;
use util::*;

const SVG: &str = "<svg width=\"297mm\" height=\"210mm\" viewBox=\"0 0 297 210\"></svg>";

/// The parts of a text between two others.
fn between<'t>(text: &'t str, from: &'t str, to: &'t str) -> impl Iterator<Item = &'t str> {
    let parts = text.split(from).skip(1);
    parts.map(move |t| t.split(to).next().unwrap_or_default())
}

/// The models of the only footprint in a board's text, by name and z offset.
fn models_of(text: &str) -> Vec<(String, f64)> {
    let names = between(text, "(model \"", "\"").map(str::to_owned);
    let offsets = between(text, "(offset (xyz 0 0 ", ")").map(|z| z.parse().unwrap());
    names.zip(offsets).collect()
}

/// Not a test of its own but the stand-in for `kicad-cli api-server`: this program again. It opens
/// the file it is given, and leaves out models that are called `missing`, as KiCad does.
#[test]
fn stand_in_for_kicad_cli() {
    let Ok(socket) = std::env::var("ROUND8_SOCKET") else {
        return;
    };
    let file = PathBuf::from(std::env::var("ROUND8_FILE").unwrap());
    let dir = PathBuf::from(std::env::var("ROUND8_DIR").unwrap());
    let folder = file.parent().unwrap();
    let _ = std::fs::remove_dir_all(dir.join("seen"));
    let mut copy = std::process::Command::new("cp");
    copy.arg("-r").arg(folder).arg(dir.join("seen"));
    assert!(copy.status().unwrap().success());
    let text = std::fs::read_to_string(&file).unwrap();
    let mut w = World {
        folder: folder.into(),
        name: file.file_stem().unwrap().to_str().unwrap().into(),
        ..World::default()
    };
    let models = models_of(&text);
    if file.extension().unwrap() == "kicad_pcb" {
        w.footprints = vec![footprint(&models)];
        w.board = Some(text);
    } else {
        w.sheets = vec![("x.kicad_sch".into(), "1".into(), text)];
    }
    listen(Path::new(&socket), move |c| {
        if !c.kind().starts_with("Run") {
            return answer(&w, c);
        }
        let out = PathBuf::from(c.text("job_settings.output_path"));
        let file = if c.kind() == "RunSchematicJobExportSvg" {
            out.join("sheet.svg")
        } else {
            out
        };
        if c.kind() == "RunBoardJobExport3D" {
            // It also fails on models inside the board, as 11.0.0-rc1 can.
            let is_there = |name: &str| {
                !name.contains("missing")
                    && !name.starts_with("kicad-embed:")
                    && (!Path::new(name).is_absolute() || Path::new(name).is_file())
            };
            let there = models.iter().filter(|(name, _)| is_there(name));
            std::fs::write(&file, glb(there)).unwrap();
        } else {
            std::fs::write(&file, SVG).unwrap();
        }
        Ok(m("common.types.RunJobResponse")
            .with("status", "JS_SUCCESS")
            .with_all("output_path", [file.to_str().unwrap()]))
    });
}

fn with_cli(name: &str) -> Case {
    use std::os::unix::fs::PermissionsExt;
    let c = Case::new(name);
    let cli = c.root.join("kicad-cli");
    let program = std::env::current_exe().unwrap();
    let script = format!(
        "#!/bin/sh\nROUND8_SOCKET=\"$3\" ROUND8_FILE=\"$4\" ROUND8_DIR='{}' exec '{}' --exact stand_in_for_kicad_cli\n",
        c.root.display(),
        program.display()
    );
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, PermissionsExt::from_mode(0o755)).unwrap();
    c.world.lock().unwrap().cli = cli;
    c
}

/// The footprint R0 at 10, 10 with models of these names and z offsets.
fn footprint(models: &[(String, f64)]) -> Message {
    let models = models.iter().map(|(file, z)| {
        m("board.types.Footprint3DModel")
            .with("filename", file.as_str())
            .with("visible", true)
            .with("offset.x_nm", 0.0)
            .with("offset.y_nm", 0.0)
            .with("offset.z_nm", *z)
            .pack()
    });
    m("board.types.FootprintInstance")
        .with("id.value", "fp-0")
        .with("layer", "BL_F_Cu")
        .with("position.x_nm", 10_000_000)
        .with("position.y_nm", 10_000_000)
        .with("reference_field.text.text.text", "R0")
        .with_all("definition.items", models.collect::<Vec<_>>())
}

/// What KiCad exports: a part R0 for each model, on a board 1.6 mm thick. The shape is a triangle as
/// high as its model's name has letters; one called `flat` has none.
fn glb<'m>(models: impl Iterator<Item = &'m (String, f64)>) -> Vec<u8> {
    let mut data = Vec::new();
    for n in [0.0_f32, 0.0, 0.0, 0.001, 0.0, 0.0, 0.0, 0.001, 0.0] {
        data.extend(n.to_le_bytes());
    }
    let node = |(name, z): &(String, f64)| {
        let name = Path::new(name).file_stem().unwrap().to_str().unwrap();
        let mut node = json!({"name": "R0", "translation": [0.01, (1.6 + z) / 1e3, 0.01],
            "scale": [1, name.len(), 1]});
        if name != "flat" {
            node["mesh"] = json!(0);
        }
        node
    };
    let nodes: Vec<_> = models.map(node).collect();
    let text = json!({"scene": 0, "scenes": [{"nodes": (0..nodes.len()).collect::<Vec<_>>()}],
        "nodes": nodes, "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
        "bufferViews": [{"buffer": 0, "byteLength": 36}]});
    let mut text = text.to_string().into_bytes();
    text.resize(text.len().next_multiple_of(4), b' ');
    let mut out = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
    out.extend(u32::try_from(text.len()).unwrap().to_le_bytes());
    out.extend(b"JSON");
    out.extend(text);
    out.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend(b"BIN\0");
    out.extend(data);
    out
}

/// A board with the footprint R0, in which `more` is.
fn board(more: &str) -> String {
    board_with(&["fp:X"]).replace("(pad \"1\"", &format!("{more} (pad \"1\""))
}

fn measured(name: &str, models: &[(&str, f64)], regions: &Json) -> (Case, Json) {
    let c = with_cli(name);
    let text: Vec<_> = models
        .iter()
        .map(|(file, z)| format!("(model \"{file}\" (offset (xyz 0 0 {z})) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0))) "))
        .collect();
    let text = board(&text.concat());
    {
        let mut w = c.world.lock().unwrap();
        w.footprints = vec![footprint(&models_of(&text))];
        w.board = Some(text);
    }
    let args = json!({"footprint": "R0", "regions": regions});
    let out = c.call("measure_3d_models", args).unwrap();
    (c, out)
}

/// KT-TOOLS-8.5
#[test]
fn a_missing_model_does_not_take_the_measures_of_another() {
    let of = |name: &str, models: &[(&str, f64)]| {
        let (_c, out) = measured(name, models, &json!([]));
        let rows = out["models"].as_array().unwrap().iter();
        let rows = rows.map(|r| json!([r["file"], r["lowest"], r["highest"]]));
        (rows.collect::<Vec<_>>(), out["not_measured"].clone())
    };
    let lens = json!(["lens.step", 2.0, 6.0]);
    assert_eq!(
        of("first", &[("missing.step", 0.0), ("lens.step", 2.0)]),
        (vec![lens.clone()], json!(["missing.step"]))
    );
    assert_eq!(
        of("second", &[("lens.step", 2.0), ("missing.step", 0.0)]),
        (vec![lens.clone()], json!(["missing.step"]))
    );
    assert_eq!(
        of("same", &[("missing.step", 2.0), ("lens.step", 2.0)]),
        (vec![lens.clone()], json!(["missing.step"]))
    );
    let body = json!(["body_x.step", 0.0, 6.0]);
    assert_eq!(
        of("none", &[("lens.step", 2.0), ("body_x.step", 0.0)]),
        (vec![lens, body], Json::Null)
    );
}

/// KT-TOOLS-8.5
#[test]
fn a_model_without_a_shape_is_listed() {
    let (_c, out) = measured("shape", &[("flat.step", 0.0)], &json!([]));
    assert_eq!(out["not_measured"], json!(["flat.step"]));
}

/// KT-TOOLS-8.4
#[test]
fn the_corners_of_a_region_come_in_any_order() {
    let regions = json!([[0.0, -1.0, 1.0, 1.0], [1.0, 1.0, 0.0, -1.0]]);
    let (_c, out) = measured("region", &[("a.step", 0.0)], &regions);
    let found = &out["models"][0]["regions"];
    assert_eq!(found[1]["region"], regions[1]);
    assert_eq!(found[1]["highest"], json!(1.0), "{found}");
    assert_eq!(found[0]["highest"], found[1]["highest"]);
}

/// KT-TOOLS-8.3
#[test]
fn a_model_is_found_from_the_projects_folder() {
    let c = with_cli("relative");
    c.put("3d/a.step", "x");
    let models = "(model \"3d/a.step\" (offset (xyz 0 0 0))) (model \"3d/missing.step\" (offset (xyz 0 0 0)))";
    {
        let mut w = c.world.lock().unwrap();
        w.board = Some(board(models));
        w.footprints = vec![footprint(&[])];
    }
    let out = c
        .call("measure_3d_models", json!({"footprint": "R0"}))
        .unwrap();
    let file = out["models"][0]["file"].as_str().unwrap();
    assert_eq!(Path::new(file), c.at("3d/a.step"));
    assert_eq!(out["not_measured"], json!(["3d/missing.step"]));
}

/// KT-TOOLS-8.9
#[test]
fn a_model_inside_the_board_is_measured_from_a_file() {
    let c = with_cli("embedded");
    let data = "|KLUv/SAf+QAASVNPLTEwMzAzLTIxOwpFTkQtSVNPLTEwMzAzLTIxOw==|";
    let model = |name: &str| format!("(model \"kicad-embed://{name}.step\" (offset (xyz 0 0 0)))");
    let text = board(&format!("{} {}", model("lost"), model("part")));
    let store =
        format!("(embedded_files (file (name \"part.step\") (type model) (data {data})))\n)\n");
    {
        let mut w = c.world.lock().unwrap();
        w.board = Some(text.trim_end().trim_end_matches(')').to_owned() + &store);
        w.footprints = vec![footprint(&[])];
    }
    let args = json!({"footprint": "R0"});
    let out = c.call("measure_3d_models", args).unwrap();
    assert_eq!(out["models"][0]["file"], "kicad-embed://part.step", "{out}");
    assert_eq!(out["models"].as_array().unwrap().len(), 1);
    assert_eq!(out["not_measured"], json!(["kicad-embed://lost.step"]));
}

fn forget(picture: &Json) {
    let image = Path::new(picture["image"].as_str().unwrap());
    std::fs::remove_dir_all(image.parent().unwrap()).unwrap();
}

/// KT-TOOLS-5.3
#[test]
fn a_picture_shows_sheets_that_are_not_saved() {
    for (at, how) in [
        "sub/s.kicad_sch",
        "${KIPRJMOD}/sub/s.kicad_sch",
        "<folder>/sub/s.kicad_sch",
    ]
    .into_iter()
    .enumerate()
    {
        let c = with_cli(&format!("stale-{at}"));
        let how = how.replace("<folder>", c.dir().to_str().unwrap());
        let sheet = format!(
            "(lib_symbols) (sheet (at 1 1) (size 5 5) (uuid \"s1\") (property \"Sheetfile\" \"{how}\" (at 0 0 0)))"
        );
        let root = sheet_with(&[]).replace("(lib_symbols)", &sheet);
        c.put("a.kicad_sch", &root);
        c.put("sub/s.kicad_sch", "SAVED");
        {
            let mut w = c.world.lock().unwrap();
            w.board = None;
            w.window = false;
            w.modified = true;
            w.sheets = vec![
                ("a.kicad_sch".into(), "1".into(), root),
                (how.clone(), "2".into(), "UNSAVED".into()),
            ];
        }
        forget(&c.call("capture_image", json!({"sheet": "S1"})).unwrap());
        let copy = std::fs::read_to_string(c.root.join("seen/a.kicad_sch")).unwrap();
        let name = between(&copy, "\"Sheetfile\" \"", "\"").next().unwrap();
        let shown = std::fs::read_to_string(c.root.join("seen").join(name));
        assert_eq!(shown.unwrap(), "UNSAVED", "{how} is {name}");
    }
}

/// KT-TOOLS-8.6
#[test]
fn a_page_number_of_two_sheets_is_no_sheet() {
    let c = with_cli("pages");
    let set = |pages: &[&str]| {
        let mut w = c.world.lock().unwrap();
        w.board = None;
        w.window = false;
        let sheets = pages.iter().enumerate();
        w.sheets = sheets
            .map(|(i, p)| {
                (
                    ["a", "b", "c", "d"][i].to_owned() + ".kicad_sch",
                    (*p).into(),
                    sheet_with(&[]),
                )
            })
            .collect();
    };
    let picture = |name: &str| c.call("capture_image", json!({"sheet": name}));
    set(&["1", "2", "2", ""]);
    let error = picture("S2").unwrap_err();
    assert!(error.contains("/S1/ /S2/"), "{error}");
    assert!(picture("S3").unwrap_err().contains("no page number"));
    forget(&picture("/").unwrap());
    // A sheet by itself needs no number.
    set(&[""]);
    forget(&picture("/").unwrap());
}

/// KT-TOOLS-8.7
#[test]
fn an_argument_that_does_not_count_is_an_error() {
    let c = with_cli("dropped");
    {
        let mut w = c.world.lock().unwrap();
        w.window = false;
        w.board = Some(board(""));
        w.footprints = vec![footprint(&[])];
        w.sheets = vec![("a.kicad_sch".into(), "1".into(), sheet_with(&[]))];
    }
    for (args, why) in [
        (json!({"document": "pcb", "items": ["R0", "U99"]}), "U99"),
        (json!({"document": "schematic", "items": ["U99"]}), "U99"),
        (json!({"document": "schematic", "view": "3d"}), "no 3d view"),
        (json!({"document": "nonsense", "view": "3d"}), "document"),
        (
            json!({"document": "pcb", "view": "3d", "layers": ["B.Cu"]}),
            "layers",
        ),
        (
            json!({"document": "pcb", "view": "3d", "margin": 1}),
            "margin",
        ),
        (json!({"document": "pcb", "side": "bottom"}), "side"),
        (json!({"document": "pcb", "zoom": 2}), "zoom"),
        (json!({"document": "pcb", "sheet": "/"}), "sheet"),
        (json!({"document": "pcb", "margin": -1}), "margin"),
        (json!({"footprint": "R0", "items": ["U99"]}), "items"),
        (
            json!({"document": "schematic", "layers": ["F.Cu"]}),
            "layers",
        ),
        (json!({"document": "pcb", "view": "3d", "zoom": 0}), "zoom"),
        (
            json!({"document": "pcb", "view": "3d", "zoom": 1e9}),
            "zoom",
        ),
        (
            json!({"document": "pcb", "region": [-3000, -3000, 3000, 3000]}),
            "2147",
        ),
        (json!({"document": "pcb", "region": [1, 1, 1, 5]}), "empty"),
    ] {
        let error = c.call("capture_image", args.clone()).unwrap_err();
        assert!(error.contains(why), "{args}: {error}");
    }
    let region = json!({"document": "pcb", "region": [30, 20, 10, 5]});
    let picture = c.call("capture_image", region).unwrap();
    assert_eq!(picture["region"], json!([10.0, 5.0, 30.0, 20.0]));
    forget(&picture);
    forget(
        &c.call("capture_image", json!({"document": "pcb", "items": ["R0"]}))
            .unwrap(),
    );
}

/// KT-TOOLS-8.3
#[test]
fn a_footprint_alone_is_whole() {
    let c = with_cli("whole");
    let big = board("(fp_rect (start -10 -10) (end 10 10) (layer \"F.SilkS\"))");
    {
        let mut w = c.world.lock().unwrap();
        w.board = Some(big.replace("(at 10 10)", "(at 100 100 45)"));
        w.footprints = vec![footprint(&[])];
    }
    let args = json!({"footprint": "R0", "margin": 0});
    let picture = c.call("capture_image", args).unwrap();
    forget(&picture);
    let half = picture["region"][2].as_f64().unwrap() - 10.0;
    assert!((half - 200_f64.sqrt()).abs() < 1e-6, "{half}");
}

/// KT-TOOLS-8.1
#[test]
fn an_earlier_picture_is_left_alone() {
    let c = with_cli("earlier");
    c.world.lock().unwrap().window = true;
    let folder = |i: usize| {
        let name = format!("kicad-tools-{}-{i}", std::process::id());
        std::env::temp_dir().join(name)
    };
    // The tests of this file share the counter.
    let mine: Vec<_> = (0..60)
        .map(folder)
        .filter(|d| std::fs::create_dir(d).is_ok())
        .collect();
    for folder in &mine {
        std::fs::write(folder.join("board.svg"), "earlier").unwrap();
    }
    // Unlike a drawing of a board, this needs no answer the stand-in does not have.
    c.put(
        "fp-lib-table",
        table("fp", &[("fp", "KiCad", "${KIPRJMOD}/fp.pretty")]),
    );
    c.put("fp.pretty/X.kicad_mod", print("X"));
    c.world.lock().unwrap().footprints = vec![footprint(&[])];
    let picture = c.call("capture_image", json!({"footprint": "fp:X"}));
    let kept = mine
        .iter()
        .filter(|d| std::fs::read(d.join("board.svg")).is_ok_and(|t| t == b"earlier"));
    let kept = kept.count();
    for folder in &mine {
        let _ = std::fs::remove_dir_all(folder);
    }
    assert_eq!(kept, mine.len());
    if let Ok(picture) = picture {
        assert!(
            mine.iter()
                .all(|d| { !Path::new(picture["image"].as_str().unwrap()).starts_with(d) })
        );
        let _ = std::fs::remove_dir_all(
            Path::new(picture["image"].as_str().unwrap())
                .parent()
                .unwrap(),
        );
    }
}

/// KT-TOOLS-8.3
#[test]
fn a_footprint_picture_says_what_is_wrong() {
    let c = Case::new("fails");
    c.put(
        "fp-lib-table",
        table("fp", &[("fp", "KiCad", "${KIPRJMOD}/fp.pretty")]),
    );
    c.put("fp.pretty/X.kicad_mod", print("X"));
    c.put("fp.pretty/bad.kicad_mod", "(footprint");
    c.put("secret.kicad_mod", print("secret"));
    let error = |f: &str| {
        c.call("capture_image", json!({"footprint": f}))
            .unwrap_err()
    };
    assert!(error("fp:../secret").contains("no name"));
    assert!(error("fp:bad").contains("bad.kicad_mod"));
    // KiCad is there, and only the program is not.
    if kicad_tools::live::find_cli().is_none() {
        let error = error("fp:X");
        assert!(
            error.contains("kicad-cli") && !error.contains("turn on"),
            "{error}"
        );
    }
}

/// KT-LIVE-8.3, KT-TOOLS-5.3
#[test]
fn an_export_without_a_window_has_the_changes() {
    use kicad_tools::live::export::Kind;
    for window in [false, true] {
        let c = with_cli(&format!("current-{window}"));
        let live = board("(property \"State\" \"UNSAVED\")");
        c.put("a.kicad_pcb", board("(property \"State\" \"SAVED\")"));
        {
            let mut w = c.world.lock().unwrap();
            w.board = Some(live);
            w.window = window;
        }
        let board = c.kicad.board().unwrap();
        let output = c.root.join("out.svg");
        let made = board.export_current(Kind::BoardSvg.job(), &output);
        if window {
            // The open KiCad is asked itself, and this stand-in for it has no exports.
            assert!(made.unwrap_err().is_unsupported());
            continue;
        }
        assert_eq!(made.unwrap().files, std::slice::from_ref(&output));
        assert!(output.is_file());
        let copy = std::fs::read_to_string(c.root.join("seen/a.kicad_pcb")).unwrap();
        assert!(copy.contains("UNSAVED"));
    }
}

/// KT-TOOLS-5.1
#[test]
fn an_export_goes_into_the_folders_the_host_allows() {
    let c = with_cli("folders");
    {
        let mut w = c.world.lock().unwrap();
        w.board = Some(board(""));
        w.window = false;
    }
    let (out, other) = (c.root.join("out"), c.root.join("other"));
    let args = |file: PathBuf| json!({"kind": "pcb_svg", "output": file});
    let error = c.call("export_file", args(out.join("a.svg"))).unwrap_err();
    assert!(error.contains("not a path inside the project's folder"));

    let kicad = c.kicad.clone().output_folders(vec![out.clone()]);
    let export = |file: PathBuf| kicad.call("export_file", &args(file));
    export(out.join("deep/a.svg")).unwrap();
    assert!(out.join("deep/a.svg").is_file());
    // The project's folder stays, by a path from it.
    export("a.svg".into()).unwrap();
    assert!(c.at("a.svg").is_file());
    for no in [other.join("a.svg"), out.join("../other/a.svg")] {
        assert!(export(no).is_err());
    }
    std::fs::create_dir_all(&other).unwrap();
    std::os::unix::fs::symlink(&other, out.join("link")).unwrap();
    assert!(export(out.join("link/a.svg")).is_err());
    assert!(!other.join("a.svg").exists());
}
