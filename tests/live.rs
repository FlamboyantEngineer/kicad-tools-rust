//! `live` against a real KiCad 11 without a window (KT-LIVE-9, KT-TOOLS-6). They run when asked for:
//! `KICAD_CLI=<kicad-cli> python3 scripts/clean-build.py test --features live --test live -- --ignored`.
#![cfg(feature = "live-tools")]

mod scratch;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use kicad_tools::edit::TextChange;
use kicad_tools::live::export::Kind;
use kicad_tools::live::ops;
use kicad_tools::live::proto::Message;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{
    ApiError, Board, ImportOptions, Schematic, Server, find_cli, geometry, item_id, nm, vector,
};

/// A copy of the sample project, gone with this value.
struct Sample(scratch::Project);

impl Sample {
    fn new(name: &str) -> Self {
        let dir = scratch::Project::new(name);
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

/// Runs a tool that has to work.
fn tool(kicad: &Toolbox, name: &str, args: &Json) -> Json {
    let done = kicad.call(name, args);
    done.unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// KT-OPS-3.8: KiCad keeps the directives that are added, changed and taken off, and puts them into the netlist.
#[test]
#[ignore = "needs KiCad 11"]
fn directives_go_into_the_netlist() {
    let sample = Sample::new("directives");
    let server = sample.open("kicad_sch");
    let schematic = server.client().schematic().unwrap();
    let change = |id: Option<&str>, text: Option<&str>| TextChange {
        id: id.map(str::to_owned),
        text: text.map(str::to_owned),
        ..TextChange::default()
    };
    let make = |changes: &[TextChange]| {
        ops::change_texts(&schematic, None, changes, &ops::Step::default()).unwrap()
    };
    let netlist = || {
        let file = sample.0.join("out.cir");
        schematic.export_current(Kind::Spice.job(), &file).unwrap();
        std::fs::read_to_string(file).unwrap()
    };
    let done = make(&[
        change(None, Some(".tran 1u 10m")),
        change(None, Some(".param a=1")),
    ]);
    let ids: Vec<&str> = done.added.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids.len(), 2);
    let text = netlist();
    assert!(
        text.contains("\n.tran 1u 10m\n") && text.contains("\n.param a=1\n"),
        "{text}"
    );
    let done = make(&[
        change(Some(ids[0]), Some(".tran 1u 20m")),
        change(Some(ids[1]), None),
    ]);
    assert_eq!(done.changed, [0, 1]);
    let text = netlist();
    assert!(
        text.contains("\n.tran 1u 20m\n") && !text.contains(".param"),
        "{text}"
    );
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
    use ecad_edit::{ApplyError, Change, Options, Target, ToolCheck, run};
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
        tool_check: ToolCheck::Report,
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
    assert_eq!(refused, Err(ApplyError::Changed));
    assert_eq!(live.to_text().unwrap(), text);

    // So is one for a track that was deleted since the board was read.
    let id = report.added[0].clone();
    live.delete(&[id.as_str()]).unwrap();
    let late = board.apply("Late", &now, &[Change::RemoveTrack { id }]);
    assert_eq!(late, Err(ApplyError::Changed));
}

const QFN: &str = "QFN-16-1EP_3x3mm_P0.5mm";

fn table(root: &str, name: &str) -> String {
    format!(
        "({root}\n  (version 7)\n  (lib (name \"parts\")(type \"KiCad\")(uri \"${{KIPRJMOD}}/{name}\")(options \"\")(descr \"\"))\n)\n"
    )
}

fn qfn_library(sample: &Sample) -> String {
    let file = format!("parts.pretty/{QFN}.kicad_mod");
    let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/samples");
    std::fs::create_dir(sample.0.join("parts.pretty")).unwrap();
    std::fs::copy(from.join(&file), sample.0.join(&file)).unwrap();
    std::fs::write(
        sample.0.join("fp-lib-table"),
        table("fp_lib_table", "parts.pretty"),
    )
    .unwrap();
    file
}

/// KT-TOOLS-3.7: U1 already exists when the library gains an embedded STEP model.
#[test]
#[ignore = "needs KiCad 11"]
fn refresh_embedded_model() {
    use ecad_model::board::{Component, Model3d, ModelSource};

    let sample = Sample::new("refresh");
    let file = sample.0.join(qfn_library(&sample));
    let text = std::fs::read_to_string(&file).unwrap();
    let mut library = kicad_tools::read_footprint(QFN, &text).unwrap();
    let part = &mut library.footprints[0];
    part.components[0].models.push(Model3d {
        source: ModelSource::Embedded {
            name: "box.step".into(),
            data: include_bytes!("fixtures/box.step").as_slice().into(),
        },
        ..Model3d::from_path("box.step")
    });
    let changed = kicad_tools::library::update_footprint(&text, part).unwrap();
    std::fs::write(&file, &changed.text).unwrap();

    let u1 = |board: &Board| {
        let design = board.design().unwrap().board.unwrap();
        design
            .components
            .into_iter()
            .find(|c| c.designator == "U1")
            .unwrap()
    };
    let check = |server: &Server, before: &Component, expected: &ModelSource| {
        let placed = u1(&server.client().board().unwrap());
        assert_eq!(placed.id, before.id);
        assert_eq!(placed.value, before.value);
        assert_eq!(placed.models.len(), 1);
        assert!(
            &placed.models[0].source == expected,
            "wrong embedded STEP file"
        );
        let kicad = Toolbox::new(vec![server.client().clone()]);
        let measured = tool(&kicad, "measure_3d_models", &json!({"footprint": "U1"}));
        assert_eq!(
            measured["models"][0]["size"],
            json!([1.0, 1.0, 1.0]),
            "{measured}"
        );
        assert!(measured.get("not_measured").is_none(), "{measured}");
    };
    let expected = &changed.item.components[0].models[0].source;
    let before = {
        let server = sample.open("kicad_pcb");
        let board = server.client().board().unwrap();
        let before = u1(&board);
        assert!(before.id.is_some());
        assert_eq!(before.models.len(), 0);
        let kicad = Toolbox::new(vec![server.client().clone()]);
        tool(&kicad, "refresh_footprints", &json!({"footprints": ["U1"]}));
        check(&server, &before, expected);
        board.save().unwrap();
        before
    };
    check(&sample.open("kicad_pcb"), &before, expected);

    // Replace the model under the same name, after KiCad has saved its first copy.
    let revised = include_str!("fixtures/box.step").replace("Shape Data", "Revised Shape Data");
    part.components[0].models[0].source = ModelSource::Embedded {
        name: "box.step".into(),
        data: revised.into_bytes().into(),
    };
    let changed = kicad_tools::library::update_footprint(&text, part).unwrap();
    std::fs::write(file, changed.text).unwrap();
    let mut updated = changed.item.components[0].models[0].source.clone();
    let ModelSource::Embedded { name, .. } = &mut updated else {
        panic!("expected an embedded model")
    };
    assert_eq!(name, "box.step");
    *name = "box_2.step".into();
    let revised = &updated;
    {
        let server = sample.open("kicad_pcb");
        let kicad = Toolbox::new(vec![server.client().clone()]);
        tool(&kicad, "refresh_footprints", &json!({"footprints": ["U1"]}));
        check(&server, &before, revised);
        server.client().board().unwrap().save().unwrap();
    }
    check(&sample.open("kicad_pcb"), &before, revised);
}

/// KT-TOOLS-7
#[test]
#[ignore = "needs KiCad 11"]
fn library_tools() {
    let sample = Sample::new("libraries");
    let at = |name: &str| sample.0.join(name);
    let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/samples");
    std::fs::copy(from.join("parts.kicad_sym"), at("parts.kicad_sym")).unwrap();
    let file = qfn_library(&sample);
    std::fs::write(
        at("sym-lib-table"),
        table("sym_lib_table", "parts.kicad_sym"),
    )
    .unwrap();
    // A second project uses the same footprints.
    std::fs::create_dir(at("second")).unwrap();
    std::fs::write(at("second/b.kicad_pro"), "{}").unwrap();
    std::fs::copy(at("sensor-module.kicad_pcb"), at("second/b.kicad_pcb")).unwrap();
    std::fs::write(
        at("second/fp-lib-table"),
        table("fp_lib_table", "../parts.pretty"),
    )
    .unwrap();
    let all = || {
        let files = [
            "sensor-module.kicad_sch",
            "sensor-module.kicad_pcb",
            "parts.kicad_sym",
            "fp-lib-table",
            "sym-lib-table",
            "second/b.kicad_pcb",
            &file,
        ];
        files.map(|f| std::fs::read(at(f)).ok())
    };
    let before = all();

    let (board, sheet) = (sample.open("kicad_pcb"), sample.open("kicad_sch"));
    let kicad = Toolbox::new(vec![board.client().clone(), sheet.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let uses = |kind: &str, id: &str| {
        let found = run(
            "find_library_uses",
            json!({"kind": kind, "library": id, "projects": ["second"]}),
        );
        let rows = found["uses"].as_array().unwrap().clone();
        let files = rows.iter().map(|r| r["file"].as_str().unwrap().to_owned());
        files.collect::<Vec<_>>()
    };
    let old = format!("parts:{QFN}");
    let everywhere = [
        "parts.kicad_sym",
        "second/b.kicad_pcb",
        "sensor-module.kicad_pcb",
        "sensor-module.kicad_sch",
    ];
    assert_eq!(uses("footprint", &old), everywhere);

    // A footprint moves with all that use it, and the open designs show it.
    let rename = json!({"action": "move", "kind": "footprint", "projects": ["second"],
        "items": [{"id": old, "to": "parts:QFN 16"}]});
    let mut dry = rename.clone();
    dry["dry_run"] = json!(true);
    assert_eq!(run("manage_library_items", dry)["applied"], json!(false));
    assert_eq!(all(), before);
    let done = run("manage_library_items", rename);
    assert_eq!(done["files_with_uses"], json!(4));
    assert_eq!(uses("footprint", "parts:QFN 16"), everywhere);
    assert_eq!(uses("footprint", &old), [""; 0]);
    let found = run(
        "find_library_items",
        json!({"kind": "footprint", "libraries": ["parts"]}),
    );
    assert_eq!(found["items"], json!(["parts:QFN 16"]));
    let text = kicad.call(
        "send_command",
        &json!({"command": "SaveDocumentToString", "document": "pcb"}),
    );
    assert!(text.unwrap().to_string().contains("parts:QFN 16"));

    // The restored files are the old ones, byte for byte.
    run("restore_library_backup", json!({"backup": done["backup"]}));
    assert_eq!(all(), before);
    assert_eq!(
        run("restore_library_backup", json!({}))["backups"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Symbols: into a new library, whose table row comes along.
    let made = json!({"action": "create", "kind": "symbol", "library": "basics", "path": "basics.kicad_sym"});
    run("manage_library", made);
    let r = json!({"action": "move", "kind": "symbol", "items": [{"id": "parts:R", "to": "basics:RES"}]});
    run("manage_library_items", r);
    assert_eq!(uses("symbol", "basics:RES"), ["sensor-module.kicad_sch"]);
    let checks = run(
        "run_design_checks",
        json!({"document": "schematic", "limit": 1}),
    );
    assert!(
        checks["counts"].get("lib_symbol_mismatch").is_none(),
        "{checks}"
    );

    // Items of the open designs go into libraries, and KiCad reads them there.
    let taken = json!({"kind": "footprint", "items": [{"reference": "U1", "to": "parts:Taken"}]});
    run("extract_library_items", taken);
    let taken = json!({"kind": "symbol", "items": [{"reference": "U1", "to": "parts:Taken"}]});
    run("extract_library_items", taken);
    for (kind, id) in [("footprint", "parts:Taken"), ("symbol", "parts:Taken")] {
        let item = run("get_library_item", json!({"kind": kind, "id": id}));
        assert!(item.to_string().contains("Taken"), "{item}");
    }
    let taken = at("parts.pretty/Taken.kicad_mod");
    std::fs::remove_file(taken).unwrap();

    // What is used stays, and a design with unsaved changes is left alone.
    let delete = json!({"action": "delete", "kind": "symbol", "library": "basics"});
    assert!(kicad.call("manage_library", &delete).is_err());
    let name =
        json!({"action": "rename", "kind": "footprint", "library": "parts", "new_name": "mine"});
    run(
        "edit_footprints",
        json!({"changes": [{"reference": "R1", "dx": 1}]}),
    );
    let error = kicad.call("manage_library", &name).unwrap_err().to_string();
    assert!(error.contains("save it first"), "{error}");
    run("save_document", json!({"document": "pcb"}));
    assert_eq!(run("manage_library", name)["files_with_uses"], json!(4));
    let compared = run(
        "compare_footprints",
        json!({"library": "mine", "with": "parts.pretty"}),
    );
    assert_eq!(compared["counts"], json!({"identical": 1}));
}

/// KT-TOOLS-8, and exports with unsaved changes (KT-TOOLS-5.3)
#[test]
#[ignore = "needs KiCad 11"]
fn pictures_and_models() {
    let sample = Sample::new("pictures");
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::copy(fixtures.join("box.step"), sample.0.join("box.step")).unwrap();
    let (board, sheet) = (sample.open("kicad_pcb"), sample.open("kicad_sch"));
    let kicad = Toolbox::new(vec![board.client().clone(), sheet.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);

    // The model is a cube of 1 mm with a corner in its origin.
    let models = json!([{"file": "${KIPRJMOD}/box.step", "offset": [1, 2, 0.5]},
        {"file": "${KIPRJMOD}/box.step", "offset": [-3, 0, 0], "rotation": [0, 90, 0]},
        {"file": "${KIPRJMOD}/none.step"}]);
    run(
        "edit_footprints",
        json!({"changes": [{"reference": "R1", "add_models": models}]}),
    );
    let measure = || {
        let regions = json!([[1.2, -2.8, 1.5, -2.5], [10, 10, 11, 11]]);
        run(
            "measure_3d_models",
            json!({"footprint": "R1", "regions": regions}),
        )
    };
    let front = measure();
    let first = &front["models"][0];
    assert_eq!(first["size"], json!([1.0, 1.0, 1.0]), "{front}");
    assert_eq!(first["area"], json!([1.0, -3.0, 2.0, -2.0]), "{front}");
    assert_eq!(
        (&first["lowest"], &first["highest"]),
        (&json!(0.5), &json!(1.5))
    );
    assert_eq!(first["regions"][0]["lowest"], json!(0.5));
    assert_eq!(first["regions"][1]["empty"], json!(true));
    assert_eq!(front["models"].as_array().unwrap().len(), 2);
    assert_eq!(front["not_measured"].as_array().unwrap().len(), 1);
    run(
        "edit_footprints",
        json!({"changes": [{"reference": "R1", "side": "back"}]}),
    );
    let back = measure();
    assert_eq!(back["side"], json!("back"));
    assert_eq!(
        (&back["models"][0]["lowest"], &back["models"][0]["highest"]),
        (&json!(0.5), &json!(1.5))
    );

    let picture = |args: Json| {
        let out = run("capture_image", args);
        let path = PathBuf::from(out["image"].as_str().unwrap());
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        (out, bytes)
    };
    for args in [
        json!({"document": "pcb"}),
        json!({"document": "schematic"}),
        json!({"document": "pcb", "items": ["U1"]}),
        json!({"document": "schematic", "items": ["U1"], "margin": 5}),
        json!({"footprint": "U1"}),
        json!({"document": "schematic", "region": [20, 20, 60, 50]}),
    ] {
        let (out, bytes) = picture(args.clone());
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("<svg") && text.contains("<path"), "{args}");
        if let Some(region) = out["region"].as_array() {
            let left = region[0].as_f64().unwrap();
            assert!(text.contains(&format!("viewBox=\"{left} ")), "{args}");
        }
    }
    // Pictures and exports follow changes that are not saved.
    let views = [
        json!({"document": "pcb", "view": "3d"}),
        json!({"document": "pcb"}),
        json!({"document": "schematic"}),
    ];
    let before = views.clone().map(|v| picture(v).1);
    assert!(before[0].starts_with(b"\x89PNG"));
    run(
        "edit_footprints",
        json!({"changes": [{"reference": "U1", "dx": -10}]}),
    );
    run(
        "edit_symbols",
        json!({"changes": [{"reference": "R1", "fields": {"Value": "77k7"}}]}),
    );
    // A sheet below the first one, in a folder of its own.
    run(
        "add_sheets",
        json!({"sheets": [{"name": "More", "file": "sub/more.kicad_sch", "x": 150, "y": 20}]}),
    );
    for (view, before) in views.into_iter().zip(before) {
        assert_ne!(picture(view.clone()).1, before, "{view}");
    }
    let export = |kind: &str, output: &str| {
        let done = run("export_file", json!({"kind": kind, "output": output}));
        let files = done["files"].as_array().unwrap().iter();
        let texts = files.map(|f| std::fs::read_to_string(f.as_str().unwrap()).unwrap());
        texts.collect::<String>()
    };
    let mut place = Vec::new();
    for line in export("position", "place.csv").lines() {
        if line.starts_with("\"U1\"") || line.starts_with("U1") {
            place = line.split(',').map(str::to_owned).collect();
        }
    }
    assert!(place[3].starts_with("113."), "{place:?}");
    assert!(export("netlist", "sensor.net").contains("77k7"));
    assert!(export("bom", "sensor.csv").contains("77k7"));
    let error = kicad.call(
        "capture_image",
        &json!({"view": "3d", "region": [0, 0, 1, 1]}),
    );
    assert!(error.is_err());
}

/// KT-LIVE-2.3, KT-TOOLS-1.10: KiCad is closed and started again, which gives the same name to its socket.
#[test]
#[ignore = "needs KiCad 11"]
fn restart() {
    use kicad_tools::live::{ApiError, Client, Options};

    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let sample = Sample::new("restart");
    let cli = std::env::var_os("KICAD_CLI").map(PathBuf::from);
    let cli = cli.or_else(find_cli).expect("KICAD_CLI names a kicad-cli");
    let socket = sample.0.join("api.sock");
    let start = || {
        let mut command = std::process::Command::new(&cli);
        command.arg("api-server").arg("--socket").arg(&socket);
        command.arg(sample.0.join("sensor-module.kicad_pcb"));
        let null = std::process::Stdio::null;
        let command = command.stdin(null()).stdout(null()).stderr(null());
        let running = Running(command.spawn().unwrap());
        let options = Options {
            token: String::new(),
            ..Options::default()
        };
        let end = std::time::Instant::now() + std::time::Duration::from_mins(1);
        loop {
            match Client::open(&socket, options.clone()) {
                Ok(client) => return (running, client),
                Err(e) => assert!(std::time::Instant::now() < end, "{e}"),
            }
            std::thread::yield_now();
        }
    };
    let (first, client) = start();
    let kicad = Toolbox::new(vec![client]);
    let list = json!({"kinds": ["footprint"]});
    tool(&kicad, "list_items", &list);
    drop(first);
    let closed = kicad.call("list_items", &list).unwrap_err();
    assert!(matches!(closed, ApiError::NotRunning(_)), "{closed}");
    let _ = std::fs::remove_file(&socket);
    let (_second, new) = start();
    let other = kicad.call("list_items", &list).unwrap_err();
    assert!(matches!(other, ApiError::NotRunning(_)), "{other}");
    tool(&Toolbox::new(vec![new]), "list_items", &list);
}

/// KT-TOOLS-9: the tools for zones, against the board as a file.
#[test]
#[ignore = "needs KiCad 11"]
fn zones_keep_what_they_are_given() {
    let sample = Sample::new("zones");
    let server = sample.open("kicad_pcb");
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let square = |x: i32, y: i32, side: i32| {
        json!([[x, y], [x + side, y], [x + side, y + side], [x, y + side]])
    };
    let via = |x: i32, y: i32| json!({"at": [x, y]});
    // KiCad fills only inside the board's edge: a second board beside the first.
    let corner = |x: i64, y: i64| json!({"xNm": x * 1_000_000, "yNm": y * 1_000_000});
    let edge = json!({"@type": "board.types.BoardGraphicShape", "layer": "BL_Edge_Cuts", "shape": {
        "attributes": {"stroke": {"width": {"valueNm": 50_000}}},
        "rectangle": {"topLeft": corner(195, 195), "bottomRight": corner(305, 245)}}});
    run("edit_items", json!({"document": "pcb", "create": [edge]}));
    run(
        "add_tracks",
        json!({"net": "GND", "vias": [via(210, 210), via(235, 235), via(290, 210)]}),
    );
    run("add_tracks", json!({"net": "VIN", "vias": [via(230, 230)]}));
    run(
        "add_zones",
        json!({"zones": [
            {"name": "Low", "net": "GND", "layers": ["*.Cu"], "outline": square(200, 200, 40), "fill": "hatched",
             "min_width": 0.2, "hatch": {"width": 0.5, "gap": 0.8, "angle": 45, "min_hole": 0.3, "edge": "min_width",
                "offsets": [{"layer": "B.Cu", "x": 0.1, "y": 0.2}]},
             "islands": "remove_small", "min_island_area": 2.5, "corner_smoothing": "fillet", "corner_radius": 1.5},
            {"name": "High", "net": "VIN", "layers": ["F.Cu"], "outline": square(225, 225, 10), "pads": "solid"},
            {"name": "Dots", "layers": ["F.Cu"], "outline": square(250, 200, 20), "fill": "thieving",
             "thieving": {"pattern": "squares", "size": 0.6, "gap": 0.9, "stagger": true}},
            {"layers": ["F.SilkS"], "outline": square(250, 230, 5)},
            {"name": "Room", "layers": ["F.Cu"], "outline": square(280, 200, 20), "keep_out": ["vias"],
             "placement": {"source": "group", "name": "Pull-ups"}},
        ]}),
    );
    let text = || kicad.board().unwrap().to_text().unwrap();
    let written = text();
    for word in [
        "(mode hatch)",
        "(hatch_thickness 0.5)",
        "(hatch_gap 0.8)",
        "(hatch_orientation 45)",
        "(island_removal_mode 2)",
        "(island_area_min 2.5)",
        "(smoothing fillet)",
        "(radius 1.5)",
        "(connect_pads yes",
        "(vias not_allowed)",
        "Pull-ups",
        "\"F.SilkS\"",
    ] {
        assert!(written.contains(word), "{word}");
    }
    let one = |name: &str| run("list_zones", json!({"zones": [name]}))["zones"][0].clone();
    let front = |name: &str| one(name)["filled"]["F.Cu"]["area"].as_f64().unwrap_or(0.0);
    let (low, high) = (front("Low"), front("High"));
    assert!(high > 90.0 && low > 100.0, "{low} {high}");
    assert_eq!(one("Dots")["thieving"]["pattern"], "squares");
    assert!(front("Dots") > 10.0);

    // The large one takes the place of the small one, and gives it back.
    run("reorder_zones", json!({"move": "Low", "above": "High"}));
    assert!(front("High") < 1.0);
    run("reorder_zones", json!({"automatic": true}));
    assert!((front("High") - high).abs() < 0.1);

    let cut = json!([[219, 190], [221, 190], [221, 250], [219, 250]]);
    let done = run(
        "edit_zones",
        json!({"changes": [{"zones": ["Low"], "cut_outs": [cut], "fill": "solid"},
            {"zones": ["Room"], "locked": false, "keep_out": ["tracks"]}], "delete": ["Dots"]}),
    );
    let piece = done["created"][0]["id"].clone();
    assert!((one("Low")["area"].as_f64().unwrap() - 760.0).abs() < 0.01);
    let gap = run(
        "add_zones",
        json!({"zones": [{"like": "Low", "name": "Bridge", "outline": square(215, 205, 10)}]}),
    );
    assert!(gap["applied"].as_bool().unwrap());
    run("merge_zones", json!({"zones": ["Low", piece, "Bridge"]}));
    assert!((one("Low")["area"].as_f64().unwrap() - 1540.0).abs() < 0.01);

    run("refill_zones", json!({"unfill": true}));
    assert_eq!(one("Low")["filled"], json!({}));
    let filled = run("refill_zones", json!({"zones": ["High"]}));
    assert_eq!(filled["filled"][0]["name"], "High");
    assert_eq!(one("Low")["filled"], json!({}));
    assert!(!text().contains("Dots"));
    kicad.board().unwrap().save().unwrap();
}

/// The invented design with electrical properties, and its library.
fn electrical_sample(name: &str) -> scratch::Project {
    let dir = scratch::Project::new(name);
    let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/electrical");
    for file in [
        "main.kicad_sch",
        "channel.kicad_sch",
        "demo.kicad_sym",
        "main.kicad_pro",
    ] {
        std::fs::copy(from.join(file), dir.join(file)).unwrap();
    }
    let table = table("sym_lib_table", "demo.kicad_sym").replace("\"parts\"", "\"demo\"");
    std::fs::write(dir.join("sym-lib-table"), table).unwrap();
    dir
}

fn kicad_cli() -> PathBuf {
    let cli = std::env::var_os("KICAD_CLI").map(PathBuf::from);
    cli.or_else(find_cli).expect("KICAD_CLI names a kicad-cli")
}

/// All custom properties of a design: by symbol or label, and by pin.
fn custom_properties(design: &ecad_model::Design) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for sheet in &design.schematic.as_ref().unwrap().sheets {
        for symbol in &sheet.symbols {
            let id = symbol.uid.as_deref().unwrap();
            out.insert(id.to_owned(), format!("{:?}", symbol.custom));
            for pin in &symbol.pins {
                out.insert(format!("{id} {}", pin.number), format!("{:?}", pin.custom));
            }
        }
        let pins = sheet.sheet_symbols.iter().flat_map(|s| &s.pins);
        for label in sheet.labels.iter().chain(pins) {
            if let Some(id) = &label.uid {
                out.insert(id.clone(), format!("{:?}", label.custom));
            }
        }
    }
    out
}

/// Makes units 2 and 3 of U1 the parts U4 and U5, since KiCad 11.0.0-rc1 can crash on a part with several.
fn units_as_parts(file: &Path) {
    let text = std::fs::read_to_string(file).unwrap();
    let mut parts = text.split("\n\t(symbol\n").map(str::to_owned);
    let mut out = parts.next().unwrap();
    for part in parts {
        let name = ["U1", "U4", "U5"][(1..=3)
            .position(|u| part.contains(&format!("\n\t\t(unit {u})")))
            .unwrap()];
        out += "\n\t(symbol\n";
        out += &part.replace("\"U1\"", &format!("\"{name}\""));
    }
    std::fs::write(file, out).unwrap();
}

/// KT-LIVE-4.4: what crashes KiCad 11.0.0-rc1 is refused, and it goes on.
#[test]
#[ignore = "needs KiCad 11"]
fn units_of_a_part_do_not_crash_kicad() {
    let dir = electrical_sample("units");
    let server = Server::start(&kicad_cli(), Some(&dir.join("main.kicad_sch"))).unwrap();
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let before = kicad.schematic().unwrap().design().unwrap();
    for id in ["301", "302"].map(|n| format!("00000000-0000-4000-8000-000000000{n}")) {
        let electrical = json!({"reference": id, "property": "operating_mode", "value": "x"});
        let locked = json!({"id": id, "locked": "LS_LOCKED"});
        for (tool, args) in [
            (
                "edit_symbols",
                json!({"changes": [{"reference": "U1", "value": "NEW"}]}),
            ),
            (
                "edit_symbols",
                json!({"changes": [{"reference": id, "dx": 2.54}]}),
            ),
            (
                "edit_items",
                json!({"document": "schematic", "update": [locked]}),
            ),
            (
                "edit_electrical_properties",
                json!({"changes": [electrical]}),
            ),
        ] {
            let error = kicad.call(tool, &args).unwrap_err().to_string();
            assert!(error.contains("U1 has several units"), "{tool}: {error}");
        }
    }
    let after = kicad.schematic().unwrap().design().unwrap();
    assert_eq!(after.schematic, before.schematic);
    // Parts with one unit can have what the schema offers, such as supplies by name.
    let rails = json!({"reference": "U2", "property": "supply_rails_v", "value": {"VDD": 1.8}});
    let done = tool(
        &kicad,
        "edit_electrical_properties",
        &json!({"changes": [rails]}),
    );
    assert_eq!(done["changed"], json!([0]));
}

/// KT-LIVE-4.4: a part with a copy of its library symbol for itself keeps the library through changes of any kind.
#[test]
#[ignore = "needs KiCad 11"]
fn a_part_with_its_own_copy_keeps_its_library() {
    let dir = electrical_sample("own-copy");
    let file = dir.join("main.kicad_sch");
    units_as_parts(&file);
    let links = || {
        let text = std::fs::read_to_string(&file).unwrap();
        let mut parts = text.split("\n\t(symbol\n");
        let part = parts.find(|p| p.contains("\"Reference\" \"U1\"")).unwrap();
        let lines = part.lines().map(str::trim);
        let links = lines.filter(|l| l.starts_with("(lib_"));
        links.map(str::to_owned).collect::<Vec<_>>()
    };
    let kicad = |file: &Path| Server::start(&kicad_cli(), Some(file)).unwrap();
    let pin = |time: f64| json!({"changes": [{"reference": "U1", "pin": "2", "property": "rise_time_s", "value": time}]});
    {
        // The part gets its copy, and the file is read again.
        let server = kicad(&file);
        let tools = Toolbox::new(vec![server.client().clone()]);
        tool(&tools, "edit_electrical_properties", &pin(1e-9));
        tool(&tools, "save_document", &json!({"document": "schematic"}));
    }
    let own = [r#"(lib_name "BUF2_1")"#, r#"(lib_id "demo:BUF2")"#];
    assert_eq!(links(), own);
    let id = "00000000-0000-4000-8000-000000000301";
    let locked = json!([{"id": id, "locked": "LS_LOCKED"}]);
    let mode = json!([{"reference": "U1", "property": "operating_mode", "value": "fast"}]);
    let mismatches = |tools: &Toolbox| {
        let found = tools.schematic().unwrap().check().unwrap().findings;
        let codes = found.into_iter().map(|f| f.diagnostic.code);
        codes.filter(|c| c.starts_with("lib_symbol")).count()
    };
    for (name, args) in [
        (
            "edit_symbols",
            json!({"changes": [{"reference": "U1", "fields": {"MPN": "X1"}}]}),
        ),
        (
            "edit_items",
            json!({"document": "schematic", "update": locked}),
        ),
        ("edit_electrical_properties", json!({ "changes": mode })),
        ("edit_electrical_properties", pin(3e-9)),
    ] {
        let server = kicad(&file);
        let tools = Toolbox::new(vec![server.client().clone()]);
        let before = mismatches(&tools);
        tool(&tools, name, &args);
        if args != pin(3e-9) {
            assert_eq!(mismatches(&tools), before, "{name}");
        }
        tool(&tools, "save_document", &json!({"document": "schematic"}));
        assert_eq!(links()[1], own[1], "{name} {args}");
        assert!(links()[0].starts_with("(lib_name \"BUF2_"), "{name}");
    }
    let saved = std::fs::read_to_string(&file).unwrap();
    for text in ["\"X1\"", "\"fast\"", "\"3e-9\""] {
        assert!(saved.contains(text), "{text}");
    }

    // On another sheet it is still a part of the library.
    let server = kicad(&file);
    let tools = Toolbox::new(vec![server.client().clone()]);
    let args =
        json!({"references": ["U1"], "name": "New", "file": "new.kicad_sch", "x": 200, "y": 100});
    tool(&tools, "move_to_sheet", &args);
    tool(&tools, "save_document", &json!({"document": "schematic"}));
    let moved = std::fs::read_to_string(dir.join("new.kicad_sch")).unwrap();
    assert!(
        moved.contains(own[1]) && !moved.contains(r#"(lib_id "BUF2"#),
        "{moved}"
    );
    assert!(moved.contains("\"3e-9\""));
}

/// KT-EM-2.1, KT-EM-2.4, KT-EM-3.2: the open schematic keeps what the tools set, also in its file.
#[test]
#[ignore = "needs KiCad 11"]
fn electrical_properties() {
    const CLOCK: &str = "00000000-0000-4000-8000-000000000101";
    const FLAG: &str = "00000000-0000-4000-8000-000000000102";
    let dir = electrical_sample("electrical");
    let file = dir.join("main.kicad_sch");
    units_as_parts(&file);
    let server = Server::start(&kicad_cli(), Some(&file)).unwrap();
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let nets = || run("list_schematic_nets", json!({}));
    let findings = || {
        let found = kicad.schematic().unwrap().check().unwrap().findings;
        let told = found
            .into_iter()
            .map(|f| (f.diagnostic.code, f.diagnostic.items));
        // KiCad 11.0.0-rc1 gives this one to every symbol whose pins its API updates.
        told.filter(|(code, _)| code != "lib_symbol_mismatch")
            .collect::<BTreeSet<_>>()
    };
    let read = |reference: &str, number: &str| {
        let found = run(
            "get_electrical_properties",
            json!({"references": [reference]}),
        );
        let rows = found["objects"].as_array().unwrap().clone();
        let mut pins = rows.iter().flat_map(|r| r["pins"].as_array().unwrap());
        pins.find(|p| p["number"] == number).unwrap().clone()
    };
    let (nets_before, findings_before) = (nets(), findings());
    let found = run("get_electrical_properties", json!({}));
    assert_eq!(found["schema_version"], json!(1));
    let revision = found["revision"].clone();
    let rise = |pin: &Json| pin["effective"]["rise_time_s"]["value"]["value"].clone();
    assert_eq!(rise(&read("U1", "2")), json!(2e-9));

    // One pin of one part, a label, a directive and a symbol, in one step.
    let args = |dry_run: bool| {
        json!({"dry_run": dry_run, "expected_revision": revision, "changes": [
            {"reference": "U1", "pin": "2", "property": "rise_time_s", "value": 8e-10, "was": "2e-9",
             "evidence": {"source_kind": "measurement", "confidence": "medium", "note": "Ω \"scope\""}},
            {"label": CLOCK, "property": "allowable_noise_v", "value": 0.15},
            {"label": FLAG, "property": "target_impedance_ohm", "reset": true},
            {"reference": "R1", "property": "operating_mode", "value": "slow"},
            {"label": CLOCK, "property": "routing_priority", "value": 4, "was": "9"}]})
    };
    let planned = run("edit_electrical_properties", args(true));
    assert_eq!(planned["applied"], json!(false));
    assert_eq!(rise(&read("U1", "2")), json!(2e-9));
    let made = run("edit_electrical_properties", args(false));
    assert_eq!(made["changed"], json!([0, 1, 2, 3]));
    assert_eq!(made["conflicts"][0]["change"], json!(4));
    assert_eq!(made["objects"], planned["objects"]);
    let pin = read("U1", "2");
    assert_eq!(rise(&pin), json!(8e-10));
    assert_eq!(pin["library"]["em.v1.rise_time_s"], json!("2e-9"));
    // The other units and parts keep the library's.
    assert_eq!(rise(&read("U4", "4")), json!(2e-9));
    assert_eq!(rise(&read("U2", "2")), json!(2e-9));
    let stale = kicad.call("edit_electrical_properties", &args(false));
    assert!(
        matches!(stale, Err(ApiError::Changed { .. })),
        "the revision is another: {stale:?}"
    );

    // U2 is the only part with this symbol on its sheet, so KiCad changes the copy.
    let one = |change: Json| run("edit_electrical_properties", json!({"changes": [change]}));
    let swing = |more: Json| {
        let mut change = json!({"reference": "U2", "pin": "2", "property": "voltage_swing_v"});
        change
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        change
    };
    let done = one(swing(json!({"value": 1.8})));
    assert_eq!(
        done["notes"][0]["code"],
        json!("kicad.live.in-library-copy")
    );
    let volts = || read("U2", "2")["effective"]["voltage_swing_v"]["value"]["value"].clone();
    assert_eq!(volts(), json!(1.8));
    assert_eq!(one(swing(json!({"reset": true})))["changed"], json!([0]));
    assert_eq!(volts(), json!(3.3));

    // Nothing else has changed, and the file has it all.
    assert_eq!(nets(), nets_before);
    assert_eq!(findings(), findings_before);
    let open = kicad.schematic().unwrap().design().unwrap();
    run("save_document", json!({"document": "schematic"}));
    drop(server);
    let saved = kicad_tools::read_project(&dir.join("main.kicad_pro")).unwrap();
    assert_eq!(custom_properties(&saved), custom_properties(&open));
    let server = Server::start(&kicad_cli(), Some(&file)).unwrap();
    let again = server.client().schematic().unwrap().design().unwrap();
    assert_eq!(custom_properties(&again), custom_properties(&open));
}

/// KT-EM-2.1, KT-EM-3.2: KiCad reads and saves again what this library writes into closed files.
#[test]
#[ignore = "needs KiCad 11"]
fn electrical_properties_in_files() {
    use ecad_model::electrical::{Property, Value};
    use kicad_tools::edit::{ElectricalChange, Keep, PropertyOwner, change_electrical_in_file};

    let dir = electrical_sample("electrical-files");
    let set = |owner: PropertyOwner, property: Property, value: f64| ElectricalChange {
        owner,
        property,
        value: Some(Value::Number(value)),
        meta: None,
        was: None,
    };
    let pin = |symbol: &str, pin: &str| PropertyOwner::Pin {
        symbol: symbol.into(),
        pin: pin.into(),
    };
    let read = || kicad_tools::read_project(&dir.join("main.kicad_pro")).unwrap();
    let upgrade = |kind: &str, file: &str| {
        let mut command = std::process::Command::new(kicad_cli());
        let command = command.args([kind, "upgrade", "--force"]);
        assert!(command.arg(dir.join(file)).status().unwrap().success());
    };
    let part = PropertyOwner::Symbol {
        symbol: "00000000-0000-4000-8000-000000000301".into(),
    };
    let sheet_pin = PropertyOwner::Label {
        id: "00000000-0000-4000-8000-000000000411".into(),
    };
    let default = PropertyOwner::LibraryPin {
        symbol: "BUF2".into(),
        pin: "2".into(),
    };
    let work = [
        (
            "main.kicad_sch",
            vec![
                set(pin("U1", "2"), Property::RiseTimeS, 8e-10),
                set(pin("U1", "3"), Property::AllowableNoiseV, 0.3),
                set(part, Property::SupplyVoltageV, 1.8),
                set(sheet_pin, Property::RoutingPriority, 3.0),
            ],
        ),
        (
            "channel.kicad_sch",
            vec![set(pin("U3", "2"), Property::VoltageSwingV, 1.8)],
        ),
        (
            "demo.kicad_sym",
            vec![set(default, Property::SourceImpedanceOhm, 30.0)],
        ),
    ];
    for (file, changes) in &work {
        let done = change_electrical_in_file(&dir.join(file), changes, Keep::Nothing).unwrap();
        assert_eq!(done.changed.len(), changes.len());
    }
    let written = custom_properties(&read());
    let library = || {
        let text = std::fs::read_to_string(dir.join("demo.kicad_sym")).unwrap();
        kicad_tools::read_symbol_library("demo.kicad_sym", &text).unwrap()
    };
    let default = format!("{:?}", library());
    upgrade("sch", "main.kicad_sch");
    upgrade("sch", "channel.kicad_sch");
    upgrade("sym", "demo.kicad_sym");
    let saved = custom_properties(&read());
    for (object, properties) in &written {
        assert_eq!(saved.get(object), Some(properties), "{object}");
    }
    assert_eq!(format!("{:?}", library()), default);
}

/// KT-LIVE-3.3: KiCad 11.0.0-rc1 changes an item only through its own sheet, so the tools have to go there.
#[test]
#[ignore = "needs KiCad 11"]
fn items_of_a_child_sheet_can_be_changed() {
    const PART: &str = "00000000-0000-4000-8000-000000000304";
    const ON_ROOT: &str = "00000000-0000-4000-8000-000000000303";
    let dir = electrical_sample("child-sheet");
    units_as_parts(&dir.join("main.kicad_sch"));
    let server = Server::start(&kicad_cli(), Some(&dir.join("main.kicad_sch"))).unwrap();
    let kicad = Toolbox::new(vec![server.client().clone()]);
    let run = |name: &str, args: Json| tool(&kicad, name, &args);
    let sheet = |name: &str| {
        let design = kicad.schematic().unwrap().design().unwrap();
        let mut sheets = design.schematic.unwrap().sheets.into_iter();
        sheets.find(|s| s.file_name.ends_with(name)).unwrap()
    };
    let symbol = |file: &str, id: &str| {
        let mut symbols = sheet(file).symbols.into_iter();
        symbols.find(|s| s.uid.as_deref() == Some(id)).unwrap()
    };
    let before = symbol("main.kicad_sch", ON_ROOT).position;
    // A part of each sheet in one step.
    let changes = json!([{"reference": PART, "value": "4k7"}, {"reference": ON_ROOT, "dy": 2.54}]);
    let done = run("edit_symbols", json!({ "changes": changes }));
    // The sheet is used twice, and each use has its row.
    assert_eq!(done["symbols"].as_array().unwrap().len(), 3);
    assert_eq!(symbol("channel.kicad_sch", PART).value, "4k7");
    assert_ne!(symbol("main.kicad_sch", ON_ROOT).position, before);

    let labels = || sheet("channel.kicad_sch").labels;
    let port = labels().into_iter().find_map(|l| l.uid).unwrap();
    let update =
        json!([{"id": port, "text": {"text": "RENAMED"}}, {"id": PART, "locked": "LS_LOCKED"}]);
    let done = run(
        "edit_items",
        json!({"document": "schematic", "update": update}),
    );
    assert_eq!(done["updated"].as_array().unwrap().len(), 2);
    let named = labels().into_iter().find(|l| l.uid.as_ref() == Some(&port));
    assert_eq!(named.unwrap().text.text, "RENAMED");
    run(
        "edit_items",
        json!({"document": "schematic", "delete": [port]}),
    );
    assert!(labels().iter().all(|l| l.uid.as_ref() != Some(&port)));
}
