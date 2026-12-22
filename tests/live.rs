//! `live` against a real KiCad 11 without a window (KT-LIVE-9). They run when asked for:
//! `KICAD_CLI=<kicad-cli> python3 scripts/clean-build.py test --features live --test live -- --ignored`.
#![cfg(feature = "live")]

use std::collections::BTreeSet;
use std::path::PathBuf;

use kicad_tools::live::proto::Message;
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
    let wider = serde_json::json!({"width": {"valueNm": "500000"}});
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
