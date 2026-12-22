//! `live` against a real KiCad 11 without a window (KT-LIVE-9, KT-TOOLS-6). They run when asked for:
//! `KICAD_CLI=<kicad-cli> python3 scripts/clean-build.py test --features live --test live -- --ignored`.
#![cfg(feature = "live")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Value as Json, json};

use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{
    ApiError, Board, ImportOptions, Schematic, Server, find_cli, geometry, item_id, nm, vector,
};

/// A copy of the sample project, gone with this value.
struct Sample(PathBuf);

impl Sample {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kicad-live-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["kicad_pro", "kicad_pcb", "kicad_sch"] {
            let file = format!("sensor-module.{ext}");
            let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/samples");
            std::fs::copy(from.join(&file), dir.join(&file)).unwrap();
        }
        Self(dir)
    }

    fn open(&self, ext: &str) -> Server {
        let cli = std::env::var_os("KICAD_CLI").map(PathBuf::from);
        let cli = cli.or_else(find_cli).expect("KICAD_CLI names a kicad-cli");
        let file = self.0.join(format!("sensor-module.{ext}"));
        Server::start(&cli, Some(&file)).unwrap()
    }
}

impl Drop for Sample {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs a tool that has to work.
fn tool(kicad: &Toolbox, name: &str, args: &Json) -> Json {
    let done = kicad.call(name, args);
    done.unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The pads of a footprint in the board's file: their numbers and places in the footprint.
fn pads(board: &Board, reference: &str) -> BTreeSet<(String, i64, i64)> {
    let text = board.to_text().unwrap();
    let property = format!("(property \"Reference\" \"{reference}\"");
    let footprint = text
        .split("\n\t(footprint ")
        .find(|f| f.contains(&property))
        .unwrap();
    footprint
        .split("\n\t\t(pad \"")
        .skip(1)
        .map(|pad| {
            let number = pad.split('"').next().unwrap().to_owned();
            let at = pad.split("(at ").nth(1).unwrap();
            let mut at = at.split([' ', ')']).map(|n| n.parse::<f64>().unwrap());
            (number, nm(at.next().unwrap()), nm(at.next().unwrap()))
        })
        .collect()
}

#[test]
#[ignore = "needs KiCad 11"]
fn board() {
    let sample = Sample::new("board");
    let server = sample.open("kicad_pcb");
    let board = server.client().board().unwrap();
    assert_eq!(board.is_modified().unwrap(), Some(false));

    // KT-LIVE-3: the open board is the file's.
    let path = sample.0.join("sensor-module.kicad_pcb");
    let file = kicad_tools::read_board("a", &std::fs::read_to_string(path).unwrap()).unwrap();
    let (file, open) = (file.board.unwrap(), board.design().unwrap().board.unwrap());
    assert_eq!(open.components.len(), file.components.len());
    let footprints = board.footprints().unwrap();
    assert_eq!(footprints.len(), file.components.len());
    assert!(
        board
            .nets(&[])
            .unwrap()
            .iter()
            .any(|n| n.text("name") == "GND")
    );

    // KT-LIVE-4: one undo step, dropped as a whole.
    let track = Message::new("board.types.Track")
        .with("start", vector(10.0, 10.0))
        .with("end", vector(12.0, 10.0))
        .with("width.value_nm", nm(0.25))
        .with("layer", "BL_F_Cu")
        .with("net.name", "GND");
    let made = board
        .commit("Add", |b| b.create(std::slice::from_ref(&track)))
        .unwrap();
    let id = item_id(&made[0]);
    let failed = board.commit("Fail", |b| {
        b.delete(&[id])?;
        Err::<(), _>(ApiError::Invalid("on purpose".into()))
    });
    assert!(failed.is_err());
    assert_eq!(board.items_by_id(&[id]).unwrap().len(), 1);
    let wider = json!({"width": {"valueNm": "500000"}});
    board.commit("Widen", |b| b.patch(&[(id, wider)])).unwrap();
    let track = board.items_by_id(&[id]).unwrap().remove(0);
    assert_eq!(track.int("width.value_nm"), nm(0.5));
    board.commit("Delete", |b| b.delete(&[id])).unwrap();

    // KT-LIVE-5: everything in a footprint goes with it.
    for (reference, footprint) in &footprints {
        let before = pads(&board, reference);
        let id = item_id(footprint);
        board
            .commit("Move", |_| {
                board.move_footprints(&[(id, [50.0, 60.0], Some(30.0))])
            })
            .unwrap();
        let moved = board.items_by_id(&[id]).unwrap().remove(0);
        assert_eq!(geometry::position(&moved), Some([nm(50.0), nm(60.0)]));
        let after = pads(&board, reference);
        assert_eq!(after.len(), before.len());
        for (a, b) in after.iter().zip(&before) {
            assert_eq!(a.0, b.0, "{reference}");
            let off = (a.1 - b.1).abs().max((a.2 - b.2).abs());
            assert!(off < 1_500, "{reference}: {a:?} {b:?}");
        }
    }

    // KT-LIVE-6
    board.refill_zones(&[]).unwrap();
    assert_ne!(board.check().unwrap().findings, []);

    // KT-LIVE-7
    let project = board.project();
    let mut class = project.net_classes().unwrap().remove(0);
    class.set("name", "Power").clear("priority");
    project.set_net_classes(&[class], false).unwrap();
    assert_eq!(project.net_classes().unwrap().len(), 2);
    project
        .assign_classes(&[("GND", vec!["Power"])], &[], false)
        .unwrap();

    // KT-LIVE-8
    let svg = Message::new("board.jobs.RunBoardJobExportSvg")
        .with_all("plot_settings.layers", ["BL_F_Cu"]);
    let out = sample.0.join("copper.svg");
    assert_eq!(board.export(svg, &out).unwrap().files.len(), 1);
    assert!(out.is_file());
    board.save().unwrap();
    assert_eq!(board.is_modified().unwrap(), Some(false));
}

#[test]
#[ignore = "needs KiCad 11"]
fn schematic() {
    let sample = Sample::new("schematic");
    let server = sample.open("kicad_sch");
    let schematic = server.client().schematic().unwrap();
    let sheets = schematic.sheets().unwrap();
    assert_eq!(sheets.len(), 1);
    assert_eq!(sheets[0].file, "sensor-module.kicad_sch");
    let design = schematic.design().unwrap();
    assert!(design.schematic.is_some());
    let nets = schematic.nets(&["KOT_SCH_PIN"]).unwrap();
    assert!(nets.iter().any(|n| n.name == "GND" && !n.items.is_empty()));
    let wire = Message::new("schematic.types.SchematicLine")
        .with("start", vector(50.8, 50.8))
        .with("end", vector(63.5, 50.8))
        .with("type", "SLT_WIRE");
    let page = schematic.on(&sheets[0]);
    let made = page.commit("Wire", |s| s.create(&[wire])).unwrap();
    assert_eq!(made.len(), 1);
    schematic.check().unwrap();

    // KT-LIVE-5.4
    let file = sample.0.join("sensor-module.kicad_pcb");
    let board = server.client().open_document(&file, "DOCTYPE_PCB").unwrap();
    let options = ImportOptions {
        dry_run: true,
        ..ImportOptions::default()
    };
    let report = Board::new(board)
        .update_from_schematic(&Schematic::new(&schematic), &options)
        .unwrap();
    assert_eq!(report.errors, 0, "{}", report.text);
}

/// KT-TOOLS-2, KT-TOOLS-3 and KT-TOOLS-5
#[test]
#[ignore = "needs KiCad 11"]
fn board_tools() {
    let sample = Sample::new("board-tools");
    let server = sample.open("kicad_pcb");
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let session = run("get_session", json!({}));
    let revision = session["open"][0]["revision"].clone();
    let place =
        || run("get_footprint_pads", json!({"footprints": ["R1"]}))["footprints"][0].clone();
    let before = place();

    // A dry run changes nothing, and KiCad can still save.
    let shift = |dry_run: bool| {
        json!({"dry_run": dry_run, "expected_revision": revision,
        "changes": [{"reference": "R1", "dx": 1.5, "side": "back"}]})
    };
    assert_eq!(run("edit_footprints", shift(true))["applied"], json!(false));
    assert_eq!(place(), before);
    let moved = run("edit_footprints", shift(false));
    assert_eq!(moved["footprints"][0]["layer"], json!("B.Cu"));
    assert_ne!(place(), before);
    assert!(kicad.call("edit_footprints", &shift(false)).is_err());

    let region = json!([199, 199, 211, 206]);
    run(
        "add_tracks",
        json!({"net": "GND", "vias": [{"at": [210, 205]}],
        "tracks": [{"layer": "F.Cu", "points": [[200, 200], [210, 200], [210, 205]]}]}),
    );
    let edit = json!({"nets": ["GND"], "region": region, "kinds": ["track"], "width": 0.5});
    assert_eq!(run("edit_tracks", edit)["changed"]["tracks"], json!(2));
    let there = run("list_items", json!({"kinds": ["track"], "region": region}));
    assert_eq!(there["items"][0]["width"], json!(0.5));
    let gone = run("edit_tracks", json!({"region": region, "delete": true}));
    assert_eq!(
        gone["deleted"],
        json!({"tracks": 2, "arcs": 0, "vias": 1, "locked_left": 0})
    );

    run(
        "add_zones",
        json!({"zones": [{"net": "GND", "layers": ["B.Cu"], "name": "Test",
        "outline": [[200, 200], [210, 200], [210, 210]]}]}),
    );
    run(
        "create_groups",
        json!({"groups": [{"name": "Pull-ups", "footprints": ["R1", "R2"]}]}),
    );
    // Dropping a change of a grouped footprint would crash KiCad here.
    run(
        "edit_footprints",
        json!({"dry_run": true, "changes": [{"footprints": ["R*"], "dx": 1}]}),
    );
    run(
        "update_net_classes",
        json!({"classes": [{"name": "Wide", "track_width": 0.6}],
        "nets": {"VIN": ["Wide"]}}),
    );
    run(
        "update_settings",
        json!({"section": "origins", "values": {"grid": [5, 6]}}),
    );
    let settings = run(
        "get_settings",
        json!({"sections": ["origins", "net_classes"]}),
    );
    assert_eq!(settings["origins"]["grid"], json!([5.0, 6.0]));
    assert!(settings["net_classes"].to_string().contains("Wide"));
    assert!(run("run_design_checks", json!({}))["total"].is_u64());
    // KT-TOOLS-3.4 to 3.7
    let open = run("check_connectivity", json!({}))["total"]
        .as_u64()
        .unwrap();
    run(
        "add_tracks",
        json!({"net": "GND", "tracks": [{"layer": "F.Cu",
        "points": [[220, 200], [230, 200], [230, 210]]}]}),
    );
    let corners = run("list_track_corners", json!({"nets": ["GND"]}));
    let new = corners["corners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["at"] == json!([230.0, 200.0]));
    let ids = &new.unwrap()["tracks"];
    let round = run("fillet_tracks", json!({"radius": 2, "ids": ids}));
    assert_eq!(round["arcs"], json!(1));
    let arc = run(
        "list_items",
        json!({"kinds": ["arc"], "region": [219, 199, 231, 211]}),
    );
    let mut ends = [&arc["items"][0]["at"], &arc["items"][0]["end"]].map(Json::to_string);
    ends.sort();
    assert_eq!(ends, ["[228.0,200.0]", "[230.0,202.0]"]);
    assert_eq!(run("check_connectivity", json!({}))["total"], json!(open));
    let snapped = run("snap_to_grid", json!({"grid": 1, "footprints": ["R1"]}));
    let at = &snapped["moved"][0]["at"];
    // The origin was set to 5, 6.
    assert!(
        at.as_array()
            .unwrap()
            .iter()
            .all(|v| v.as_f64().unwrap().fract() == 0.0),
        "{at}"
    );
    run("save_document", json!({}));
    let out = run("export_file", json!({"kind": "gerbers", "output": "fab"}));
    assert!(out["files"].as_array().unwrap().len() > 4, "{out}");
    assert!(
        kicad
            .call(
                "export_file",
                &json!({"kind": "step", "output": "../a.step"})
            )
            .is_err()
    );
}

/// KT-TOOLS-4
#[test]
#[ignore = "needs KiCad 11"]
fn schematic_tools() {
    let sample = Sample::new("schematic-tools");
    // Its own library, so that the test does not depend on KiCad's.
    let library = "(kicad_symbol_lib (version 20231120) (generator \"test\")
        (symbol \"RES\" (in_bom yes) (on_board yes)
          (property \"Reference\" \"R\" (at 2 0 0) (effects (font (size 1.27 1.27))))
          (property \"Value\" \"RES\" (at 0 0 0) (effects (font (size 1.27 1.27))))
          (symbol \"RES_1_1\"
            (pin passive line (at 0 3.81 270) (length 1.27) (name \"\") (number \"1\"))
            (pin passive line (at 0 -3.81 90) (length 1.27) (name \"\") (number \"2\")))))";
    std::fs::write(sample.0.join("own.kicad_sym"), library).unwrap();
    let table = "(sym_lib_table (version 7)
        (lib (name \"own\")(type \"KiCad\")(uri \"${KIPRJMOD}/own.kicad_sym\")(options \"\")(descr \"\")))";
    std::fs::write(sample.0.join("sym-lib-table"), table).unwrap();
    let server = sample.open("kicad_sch");
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let pins = |reference: &str| {
        let found = run("get_symbol_pins", json!({"references": [reference]}));
        let pins = found["symbols"][0]["pins"].as_array().unwrap().clone();
        pins.into_iter()
            .map(|p| (p["number"].as_str().unwrap().to_owned(), p))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(pins("R1")["1"]["net"], json!("+3V3"));
    // Every turn and mirror: the label has to meet the pin, or the net is another one.
    let mut symbols = Vec::new();
    for (i, angle) in [0, 90, 180, 270].into_iter().enumerate() {
        for (j, mirror) in [None, Some("x"), Some("y")].into_iter().enumerate() {
            let n = 100 + i * 10 + j;
            let mut one = json!({"library_id": "own:RES", "reference": format!("R{n}"), "angle": angle,
                "x": 25.4 * (i as f64 + 1.0), "y": 152.4 + 25.4 * j as f64,
                "connect": {"1": format!("A{n}"), "2": "GND"}});
            if let Some(mirror) = mirror {
                one["mirror"] = json!(mirror);
            }
            symbols.push(one);
        }
    }
    let placed = run("place_symbols", json!({"symbols": symbols, "stub": 2.54}));
    for one in placed["placed"].as_array().unwrap() {
        let name = one["reference"].as_str().unwrap();
        let now = pins(name);
        assert_eq!(
            now["1"]["net"],
            json!(format!("/A{}", &name[1..])),
            "{name}"
        );
        assert_eq!(now["2"]["net"], json!("GND"), "{name}");
        assert_eq!(now["1"]["at"], one["pins"][0]["at"], "{name}");
    }
    let taken = json!({"connections": [{"reference": "R100", "pin": "1", "net": "OTHER"}]});
    assert!(kicad.call("connect_pins", &taken).is_err());

    let known = run("get_design_changes", json!({}))["revision"].clone();
    run(
        "edit_symbols",
        json!({"changes": [{"reference": "R100", "value": "10k", "dnp": true,
        "new_reference": "R500", "fields": {"MPN": "ABC"}}]}),
    );
    assert_eq!(pins("R500")["2"]["net"], json!("GND"));
    let changes = run("get_design_changes", json!({"since": known}));
    assert_eq!(changes["total"], json!(1), "{changes}");
    assert_eq!(changes["changes"][0]["name"], json!("R500"));

    let sheet = |name: &str, file: &str| {
        json!({"sheets": [{"name": name, "file": file, "x": 200, "y": 50,
        "pins": [{"name": "IN", "shape": "input"}]}]})
    };
    run("add_sheets", sheet("Amp", "amp.kicad_sch"));
    assert!(
        kicad
            .call("add_sheets", &sheet("B", "amp.kicad_sch"))
            .is_err()
    );
    run(
        "place_symbols",
        json!({"label_kind": "hierarchical", "symbols": [{"library_id": "own:RES",
        "sheet": "Amp", "reference": "R7", "x": 50.8, "y": 50.8, "connect": {"1": "IN", "2": "GND"}}]}),
    );
    let copy = run(
        "copy_sheet",
        json!({"source": "Amp", "name": "Amp 2", "file": "amp2.kicad_sch",
        "x": 200, "y": 80, "reference_offset": 1000}),
    );
    assert_eq!(copy["references"], json!({"R7": "R1007"}));
    assert_eq!(pins("R1007")["1"]["net"], json!("/Amp 2/IN"));
    run("save_document", json!({}));
    assert!(sample.0.join("amp2.kicad_sch").is_file());
    let text = std::fs::read_to_string(sample.0.join("sensor-module.kicad_sch")).unwrap();
    assert!(text.contains("\"MPN\" \"ABC\""));

    let reuse = json!({"source": "Amp", "name": "Amp 3", "x": 200, "y": 110});
    assert_eq!(
        run("reuse_sheet", reuse)["references"],
        json!({"R7": "R107"})
    );
    assert_eq!(pins("R107")["1"]["net"], json!("/Amp 3/IN"));
    assert_eq!(pins("R7")["1"]["net"], json!("/Amp/IN"));
    let moved = run(
        "move_to_sheet",
        json!({"references": ["U1", "C3"], "name": "Sensor",
        "file": "sensor.kicad_sch", "x": 200, "y": 140}),
    );
    assert_eq!(moved["changed_connections"], json!([]));
    assert!(moved["plan"]["sheet_pins"].to_string().contains("SCL"));
    assert_eq!(
        run("get_symbol_pins", json!({"references": ["U1"]}))["symbols"][0]["sheet"],
        json!("/Sensor/")
    );
}

/// KT-LIVE-10
#[test]
#[ignore = "needs KiCad 11"]
fn burst() {
    use ecad_edit::{Change, Options, Target, run};
    use ecad_model::geometry::{Point, Shape};
    use kicad_tools::live::BurstBoard;

    let sample = Sample::new("burst");
    let server = sample.open("kicad_pcb");
    let mut board = BurstBoard::new(server.client().board().unwrap());
    let live = board.board().clone();

    // One part on the bottom, where angles start elsewhere.
    let part = |reference: &str| {
        let all = live.items(&["KOT_PCB_FOOTPRINT"]).unwrap();
        let text = "reference_field.text.text.text";
        all.into_iter().find(|f| f.text(text) == reference).unwrap()
    };
    live.flip(&[item_id(&part("H1"))], false).unwrap();

    let start = board.read().unwrap();
    // KT-LIVE-10.3
    assert!(start.board.nets.iter().all(|n| n.class.is_some()));
    assert!(start.rules.default.clearance > 0 && start.rules.default.via_drill > 0);

    // A track is laid again in two pieces and a via, and three parts are turned.
    let old =
        start.board.tracks.iter().position(
            |t| matches!(t.shape, Shape::Line { start, end } if start.distance(end) > 3e6),
        );
    let old = old.unwrap();
    let track = &start.board.tracks[old];
    let Shape::Line { start: a, end: b } = track.shape else {
        unreachable!()
    };
    let middle = Point::new(i64::midpoint(a.x, b.x), i64::midpoint(a.y, b.y));
    let net = track.net.map(|n| start.board.nets[n].name.clone());
    let piece = |start, end| Change::AddTrack {
        layer: track.layer,
        width: track.width,
        shape: Shape::Line { start, end },
        net: net.clone(),
    };
    let turned = |reference: &str, by: f64| {
        let parts = &start.board.components;
        let i = parts.iter().position(|c| c.designator == reference);
        let i = i.unwrap();
        Change::MoveComponent {
            id: start.ids.components[i].clone().unwrap(),
            position: parts[i].position,
            rotation: parts[i].rotation + by,
        }
    };
    let changes = vec![
        Change::RemoveTrack {
            id: start.ids.tracks[old].clone().unwrap(),
        },
        piece(a, middle),
        piece(middle, b),
        turned("H1", 30.0),
        turned("H2", 45.0),
        turned("TP1", 90.0),
    ];

    // Meanwhile the user moves another part, and the zones are filled again.
    let c2 = part("C2");
    let mut moved = c2.clone();
    let [x, y] = geometry::point(c2.message("position").unwrap());
    geometry::place(&mut moved, [x + nm(0.05), y], None);
    live.commit("Nudge", |b| b.update(&[moved])).unwrap();
    live.refill_zones(&[]).unwrap();

    let options = Options {
        undo_on_errors: false,
        ..Options::default()
    };
    // The nudged part is on the net of the track, so that net is planned again.
    let report = run(
        &mut board,
        &start,
        changes.clone(),
        &options,
        |now, conflicts| {
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].net, net);
            assert_eq!(now.board.tracks.len(), start.board.tracks.len());
            changes[..3].to_vec()
        },
    );
    let report = report.unwrap();
    assert_eq!((report.rounds, &report.conflicts[..]), (1, &[][..]));
    assert_eq!(report.applied.len(), changes.len());

    // KT-LIVE-10.2: KiCad now has what the plan says, and the user's change.
    let now = board.read().unwrap();
    assert_eq!(now.board.tracks.len(), start.board.tracks.len() + 1);
    let nudged = part("C2");
    assert_eq!(
        geometry::point(nudged.message("position").unwrap())[0],
        x + nm(0.05)
    );
    for change in &changes {
        if let Change::MoveComponent { id, rotation, .. } = change {
            let i = now
                .ids
                .components
                .iter()
                .position(|c| c.as_ref() == Some(id));
            let got = now.board.components[i.unwrap()].rotation;
            assert!(
                ((got - rotation).rem_euclid(360.0) + 1e-6) % 360.0 < 1e-5,
                "{got} {rotation}"
            );
        }
    }

    // KT-LIVE-10.4: a plan for another board is refused and leaves no trace.
    let text = live.to_text().unwrap();
    let refused = board.apply("Late", &start, &changes);
    assert!(refused.is_err());
    assert_eq!(live.to_text().unwrap(), text);
}
