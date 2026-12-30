//! Changing boards that are not open in KiCad.

mod fixture;

use std::fs;

use ecad_edit::{Change, Options, Snapshot, Target, ViaFinish, copper, run};
use ecad_model::Board;
use ecad_model::board::{Via, ViaMask};
use ecad_model::geometry::{Point, Shape, normalize_degrees};
use ecad_model::layer::{Layer, LayerSpan};
use fixture::Fixture;
use kicad_tools::edit::{BoardFile, Changed, EditError, Keep, change_board, read_board};

const SENSOR: &str = "docs/samples/sensor-module.kicad_pcb";
const DEMO: &str = "tests/samples/connector-demo.kicad_pcb";

/// One board as each KiCad from 6 on writes it.
fn versions() -> Vec<(u32, String)> {
    [
        20_211_014, 20_221_018, 20_240_108, 20_241_229, 20_260_206, 20_261_018,
    ]
    .into_iter()
    .map(|version| (version, sample(version)))
    .collect()
}

fn sample(version: u32) -> String {
    let id = |n: u32| {
        let id = format!("00000000-0000-4000-8000-0000000000{n:02}");
        if version < 20_231_212 {
            format!("(tstamp {id})")
        } else {
            format!("(uuid \"{id}\")")
        }
    };
    let member = |n: u32| {
        let id = format!("00000000-0000-4000-8000-0000000000{n:02}");
        if version < 20_231_212 {
            id
        } else {
            format!("\"{id}\"")
        }
    };
    let named = version >= 20_250_901;
    let net = |n: u32, name: &str| match (named, name) {
        (true, name) => format!("(net \"{name}\")"),
        (false, _) => format!("(net {n})"),
    };
    let pad_net = |n: u32, name: &str| {
        if named {
            format!("(net \"{name}\")")
        } else {
            format!("(net {n} \"{name}\")")
        }
    };
    let table = if named {
        String::new()
    } else {
        "\t(net 0 \"\")\n\t(net 1 \"GND\")\n\t(net 2 \"/A{slash}B\")\n".to_owned()
    };
    let place = if version >= 20_260_616 {
        "(transform (translate 20 30) (rotate 90))"
    } else {
        "(at 20 30 90)"
    };
    let outline = if version >= 20_260_616 {
        "(xy -1 -1) (xy 1 -1) (xy 1 1)"
    } else {
        "(xy 19 31) (xy 19 29) (xy 21 29)"
    };
    let bottom = if version >= 20_241_006 { 2 } else { 31 };
    let group = if version < 20_231_212 {
        "(id 00000000-0000-4000-8000-000000000050)".to_owned()
    } else {
        id(50)
    };
    format!(
        r#"(kicad_pcb (version {version}) (generator pcbnew)
	(general (thickness 1.6))
	(layers
		(0 "F.Cu" signal)
		({bottom} "B.Cu" signal)
		(37 "F.SilkS" user "F.Silkscreen")
	)
	(setup (pad_to_mask_clearance 0) (future_setting 7))
{table}	(footprint "Lib:R" (layer "F.Cu")
		{id1}
		{place}
		(fp_text reference "R1" (at 0 -2 90) (layer "F.SilkS") {id2} (effects (font (size 1 1) (thickness 0.15))))
		(fp_text user "keep" (at 0 2 unlocked) (layer "F.SilkS") {id3}
			(effects (font (size 1 1) (thickness 0.15)))
			(render_cache "keep" 0 (polygon (pts (xy 1 1) (xy 2 1) (xy 2 2)))))
		(fp_line (start -1 0) (end 1 0) (layer "F.SilkS") (width 0.12) {id4})
		(fp_text_box "box" (start -2 1) (end 2 3) (margins 0.1 0.2 0.3 0.4) (layer "F.SilkS")
			(effects (font (size 0.5 0.5) (thickness 0.1)) (justify left top)) (border yes) (stroke (width 0.1) (type solid)))
		(pad "1" smd rect (at -1 0 90) (size 1 0.5) (layers "F.Cu") {p1} {id5})
		(pad "2" smd rect (at 1.123456 0.5 135) (size 1 0.5) (layers "F.Cu") {p2} {id6})
		(zone {n1} (net_name "GND") (layer "F.Cu") {id7} (hatch edge 0.5) (min_thickness 0.2)
			(polygon (pts {outline}))
			(filled_polygon (layer "F.Cu") (pts (xy 19 31) (xy 19 29) (xy 21 29)))
		)
	)
	(segment (start 1 1) (end 2 1) (width 0.25) (layer "F.Cu") {n1} {id10})
	(segment (start 2 1)
		(end 3 1) (width 0.25) (layer "F.Cu") {n2} {id11})
	(arc (start 3 1) (mid 3.7 1.3) (end 4 2) (width 0.25) (layer "B.Cu") {n2} {id12})
	(via (at 4 2) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") {n2} {id13})
	(zone {n1} (net_name "GND") (layer "B.Cu") {id20} (hatch edge 0.5) (min_thickness 0.2)
		(polygon (pts (xy 0 0) (xy 9 0) (xy 9 9))))
	(group "routes" {group}
		(members {m10} {m11}))
	(embedded_thing "not ours" 1.50000)
)
"#,
        id1 = id(1),
        id2 = id(2),
        id3 = id(3),
        id4 = id(4),
        id5 = id(5),
        id6 = id(6),
        id7 = id(7),
        id10 = id(10),
        id11 = id(11),
        id12 = id(12),
        id13 = id(13),
        id20 = id(20),
        m10 = member(10),
        m11 = member(11),
        n1 = net(1, "GND"),
        n2 = net(2, "/A{slash}B"),
        p1 = pad_net(1, "GND"),
        p2 = pad_net(2, "/A{slash}B"),
    )
}

fn read(text: &str) -> Snapshot {
    read_board("b.kicad_pcb", text, None, None).unwrap()
}

fn part(board: &Snapshot, designator: &str) -> usize {
    let parts = &board.board.components;
    parts
        .iter()
        .position(|c| c.designator == designator)
        .unwrap()
}

fn move_to(board: &Snapshot, designator: &str, at: (f64, f64), rotation: f64) -> Change {
    let id = &board.ids.components[part(board, designator)];
    Change::MoveComponent {
        id: id.clone().unwrap(),
        position: Point::from_mm(at.0, at.1),
        rotation,
    }
}

fn track(from: (f64, f64), to: (f64, f64), net: Option<&str>) -> Change {
    Change::AddTrack {
        layer: Layer::TOP_COPPER,
        width: 200_000,
        shape: Shape::Line {
            start: Point::from_mm(from.0, from.1),
            end: Point::from_mm(to.0, to.1),
        },
        net: net.map(str::to_owned),
    }
}

fn via(at: (f64, f64), net: Option<&str>) -> Change {
    Change::AddVia {
        position: Point::from_mm(at.0, at.1),
        diameter: 600_000,
        drill: 300_000,
        span: LayerSpan::THROUGH,
        net: net.map(str::to_owned),
        finish: None,
    }
}

fn change(text: &str, board: &Snapshot, changes: &[Change]) -> Changed {
    change_board(text, board, changes).unwrap()
}

/// The lines of `old` that `new` does not have, and the other way round.
fn differing(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let mut left: Vec<&str> = new.split_inclusive('\n').collect();
    let mut gone = Vec::new();
    for line in old.split_inclusive('\n') {
        match left.iter().position(|l| *l == line) {
            Some(i) => drop(left.remove(i)),
            None => gone.push(line.trim().to_owned()),
        }
    }
    (gone, left.iter().map(|l| l.trim().to_owned()).collect())
}

/// What the reader gives for a planned board and for its text, item by item. `rounding` is in nanometres.
fn assert_same(written: &Board, planned: &Board, rounding: f64) {
    let close = |a: Point, b: Point| assert!(a.distance(b) <= rounding, "{a:?} {b:?}");
    let turned = |a: f64, b: f64| {
        let off = normalize_degrees(a - b);
        assert!(off.min(360.0 - off) < 1e-5, "{a} {b}");
    };
    assert_eq!(written.components.len(), planned.components.len());
    for (a, b) in written.components.iter().zip(&planned.components) {
        close(a.position, b.position);
        turned(a.rotation, b.rotation);
    }
    assert_eq!(written.pads.len(), planned.pads.len());
    for (a, b) in written.pads.iter().zip(&planned.pads) {
        close(a.position, b.position);
        turned(a.rotation, b.rotation);
    }
    assert_eq!(written.graphics.len(), planned.graphics.len());
    for (a, b) in written.graphics.iter().zip(&planned.graphics) {
        close(a.shape.bbox().min, b.shape.bbox().min);
        close(a.shape.bbox().max, b.shape.bbox().max);
    }
    assert_eq!(written.texts.len(), planned.texts.len());
    for (a, b) in written.texts.iter().zip(&planned.texts) {
        close(a.text.position, b.text.position);
        // Texts of a footprint are never upside down.
        turned(2.0 * a.text.rotation, 2.0 * b.text.rotation);
    }
    assert_eq!(written.zones.len(), planned.zones.len());
    for (a, b) in written.zones.iter().zip(&planned.zones) {
        close(a.outline.bbox().min, b.outline.bbox().min);
        close(a.outline.bbox().max, b.outline.bbox().max);
        assert_eq!(a.fill.len(), b.fill.len());
        for (a, b) in a.fill.iter().zip(&b.fill) {
            close(a.outline.bbox().min, b.outline.bbox().min);
            close(a.outline.bbox().max, b.outline.bbox().max);
        }
    }
    let name = |b: &Board, net: Option<usize>| net.map(|n| b.nets[n].name.clone());
    assert_eq!(written.tracks.len(), planned.tracks.len());
    assert_eq!(written.vias.len(), planned.vias.len());
    for (a, b) in written.vias.iter().zip(&planned.vias) {
        close(a.position, b.position);
        assert_eq!(name(written, a.net), name(planned, b.net));
    }
}

/// KT-EDIT-1.1, KT-EDIT-2.1, KT-EDIT-2.2, KT-EDIT-2.4
#[test]
fn copper_is_added_and_removed_in_every_version() {
    for (version, text) in versions() {
        for text in [text.clone(), text.replace('\n', "\r\n")] {
            let board = read(&text);
            assert_eq!(board.ids.tracks.iter().flatten().count(), 3, "{version}");
            let arc = Change::AddTrack {
                layer: Layer::BOTTOM_COPPER,
                width: 300_000,
                shape: Shape::Arc {
                    center: Point::from_mm(10.0, -10.0),
                    radius: 2_000_000,
                    start_angle: 0.0,
                    sweep: 90.0,
                },
                net: None,
            };
            let changes = [
                Change::RemoveTrack {
                    id: board.ids.tracks[1].clone().unwrap(),
                },
                track((5.0, -5.0), (6.000_001, -5.5), Some("/A/B")),
                via((6.0, -6.0), Some("GND")),
                arc,
                Change::RemoveVia {
                    id: board.ids.vias[0].clone().unwrap(),
                },
            ];
            let changed = change(&text, &board, &changes);
            let written = read(&changed.text);
            assert_same(
                &written.board,
                &board.with(&changes).unwrap().board,
                f64::from(1),
            );
            assert_eq!(changed.added.len(), 3);
            assert_eq!(written.ids.tracks[2].as_ref(), Some(&changed.added[0]));
            assert_eq!(written.ids.vias[0].as_ref(), Some(&changed.added[1]));
            assert_eq!(written.ids.tracks[3].as_ref(), Some(&changed.added[2]));

            let (gone, new) = differing(&text, &changed.text);
            assert_eq!(gone.len(), 4, "{version} {gone:?}");
            assert_eq!(new.len(), 4, "{version} {new:?}");
            assert!(new[0].starts_with("(segment (start 5 5) (end 6.000001 5.5) (width 0.2)"));
            assert!(
                new[1]
                    .starts_with("(via (at 6 6) (size 0.6) (drill 0.3) (layers \"F.Cu\" \"B.Cu\")")
            );
            // The track also left its group.
            assert_eq!(new[3].matches("0000-4000").count(), 1);
            assert_eq!(
                changed.text.matches('\n').count() == changed.text.matches("\r\n").count(),
                text.contains('\r')
            );
            let codes: Vec<_> = changed
                .diagnostics
                .iter()
                .map(|d| (&*d.code, d.count))
                .collect();
            assert_eq!(codes, [("kicad.edit.zones-not-filled", Some(2))]);
        }
    }
}

/// A board of four layers with this in its setup and a via with these members.
fn finished(version: u32, setup: &str, via: &str) -> String {
    let bottom = if version >= 20_241_006 { 2 } else { 31 };
    let inner = if version >= 20_241_006 {
        [4, 6]
    } else {
        [1, 2]
    };
    format!(
        r#"(kicad_pcb (version {version}) (generator "pcbnew")
	(layers (0 "F.Cu" signal) ({} "In1.Cu" signal) ({} "In2.Cu" signal) ({bottom} "B.Cu" signal))
	(setup (pad_to_mask_clearance 0.05) {setup})
	(net 0 "") (net 1 "GND")
	(via (at 4 2) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") {via} (net 1) (uuid "00000000-0000-4000-8000-000000000001"))
)
"#,
        inner[0], inner[1]
    )
}

/// What sets the vias of a board apart from plain ones.
fn finishes(board: &Board) -> Vec<ViaFinish> {
    board.vias.iter().map(finish_of).collect()
}

fn finish_of(via: &Via) -> ViaFinish {
    ViaFinish {
        mask: via.mask,
        protection: via.protection,
        layer_diameters: via.layer_diameters.clone(),
    }
}

/// Takes the via away and puts one like it in its place, as taking back its removal does.
fn put_back(text: &str) -> (Snapshot, Changed) {
    let board = read(text);
    let mut changes = vec![Change::RemoveVia {
        id: board.ids.vias[0].clone().unwrap(),
    }];
    let new = copper(&board.board, &[], &board.board.vias);
    changes.extend(
        std::iter::zip(new, finishes(&board.board)).map(|(mut change, as_it_was)| {
            if let Change::AddVia { finish, .. } = &mut change {
                *finish = Some(as_it_was);
            }
            change
        }),
    );
    let changed = change(text, &board, &changes);
    (board, changed)
}

/// KT-EDIT-2.3
#[test]
fn a_via_that_comes_back_keeps_its_mask_filling_and_lands() {
    let lands = "(padstack (mode front_inner_back) (layer \"Inner\" (size 0.6)) (layer \"B.Cu\" (size 0.9)))";
    let closed = "(tenting (front no) (back yes)) (capping yes) (covering (front yes) (back no)) \
                  (plugging (front no) (back yes)) (filling yes)";
    let plain = "(tenting (front yes) (back yes)) (capping no) (covering (front no) (back no)) \
                 (plugging (front no) (back no)) (filling no)";
    let opened =
        "(tenting (front yes) (back no)) (capping no) (covering (front no) (back no)) (filling no)";
    let board_setup = "(tenting (front no) (back no)) (capping yes) (covering (front yes) (back yes)) \
                       (plugging (front yes) (back yes)) (filling yes)";
    for version in [20_250_228, 20_260_206] {
        for setup in ["", board_setup] {
            for via in [
                closed,
                opened,
                plain,
                lands,
                "(remove_unused_layers yes) (keep_end_layers yes)",
            ] {
                let text = finished(version, setup, via);
                let (board, changed) = put_back(&text);
                assert!(changed.diagnostics.is_empty(), "{:?}", changed.diagnostics);
                let written = read(&changed.text);
                assert_eq!(
                    finishes(&written.board),
                    finishes(&board.board),
                    "{version} {setup} {via}\n{}",
                    changed.text
                );
            }
        }
    }
    let lands = "(tenting front) (padstack (mode custom) (layer \"In1.Cu\" (size 0.6)))";
    let (board, changed) = put_back(&finished(20_241_229, "(tenting none)", lands));
    assert!(changed.diagnostics.is_empty(), "{:?}", changed.diagnostics);
    assert_eq!(finishes(&read(&changed.text).board), finishes(&board.board));
    // KiCad 9 leaves all vias of this board open but the one that covers itself.
    let (board, changed) = put_back(&finished(
        20_241_229,
        "(tenting none)",
        "(tenting front back)",
    ));
    assert_eq!(finishes(&board.board), [ViaFinish::default()]);
    assert!(changed.diagnostics.is_empty(), "{:?}", changed.diagnostics);
    assert_eq!(finishes(&read(&changed.text).board), finishes(&board.board));
}

/// KT-EDIT-2.3, KT-LIMIT-2.2
#[test]
fn a_finish_that_the_file_has_no_place_for_is_told() {
    let told = |changed: &Changed| -> Vec<_> {
        let told = changed.diagnostics.iter();
        told.map(|d| (d.code.clone(), d.count, d.at)).collect()
    };
    let at = Point::from_mm(6.0, -6.0);
    // KiCad 8 has no filled vias and no mask for one via alone.
    let text = finished(20_240_108, "", "");
    let mut filled = ViaFinish::default();
    filled.protection.filled = true;
    let mut new = via((6.0, -6.0), Some("GND"));
    if let Change::AddVia { finish, .. } = &mut new {
        *finish = Some(filled);
    }
    let changed = change(&text, &read(&text), &[new]);
    assert_eq!(
        told(&changed),
        [(
            "kicad.edit.via-finish-not-written".to_owned(),
            Some(1),
            Some(at)
        )]
    );

    // A via without a finish is as the board setup has it.
    let text = finished(20_260_206, "(tenting (front no) (back no))", "");
    let changed = change(&text, &read(&text), &[via((6.0, -6.0), Some("GND"))]);
    assert_eq!(
        told(&changed),
        [(
            "kicad.edit.via-as-board-setup".to_owned(),
            Some(1),
            Some(at)
        )]
    );
    assert!(
        !read(&changed.text).board.vias[1]
            .mask
            .contains(&ViaMask::Covered)
    );
}

/// KT-EDIT-1.1, KT-EDIT-3.1, KT-EDIT-3.2, KT-EDIT-3.3
#[test]
fn a_footprint_moves_with_all_that_is_in_it_in_every_version() {
    for (version, text) in versions() {
        let board = read(&text);
        for (at, rotation) in [
            ((20.0, -30.0), 90.0),
            ((25.5, -31.25), 90.0),
            ((25.5, -31.25), 180.0),
            ((-7.0, 3.0), 33.3),
            ((20.0, -30.0), 0.0),
        ] {
            let changes = [move_to(&board, "R1", at, rotation)];
            let changed = change(&text, &board, &changes);
            let written = read(&changed.text);
            let planned = board.with(&changes).unwrap();
            assert_same(&written.board, &planned.board, 2.0);
            assert_eq!(written.ids, board.ids);
            assert!(!changed.text.contains("render_cache"));
            let (_, new) = differing(&text, &changed.text);
            for line in new {
                let kind = line.trim_start_matches('(').split(' ').next().unwrap();
                let moves = [
                    "at",
                    "transform",
                    "fp_text",
                    "pad",
                    "polygon",
                    "filled_polygon",
                    "effects",
                ];
                assert!(moves.contains(&kind), "{version} {line}");
            }
        }
    }
}

/// KT-EDIT-1.1, KT-EDIT-2.1, KT-EDIT-3.1
#[test]
fn the_sample_boards_keep_every_other_line() {
    for path in [SENSOR, DEMO] {
        let text = fs::read_to_string(path).unwrap();
        let board = read(&text);
        assert_eq!(change(&text, &board, &[]).text, text);
        let net = board.board.nets[0].name.clone();
        let first = &board.board.components[0].designator;
        let spot = board.board.components[0].position;
        let changes = [
            Change::RemoveTrack {
                id: board.ids.tracks[0].clone().unwrap(),
            },
            track((101.0, -82.0), (102.0, -82.5), Some(&net)),
            via((102.0, -82.5), Some(&net)),
            Change::MoveComponent {
                id: board.ids.components[0].clone().unwrap(),
                position: spot + Point::from_mm(1.0, 2.0),
                rotation: board.board.components[0].rotation,
            },
        ];
        let changed = change(&text, &board, &changes);
        let written = read(&changed.text);
        let planned = board.with(&changes).unwrap();
        assert_same(&written.board, &planned.board, 1.0);
        let (gone, new) = differing(&text, &changed.text);
        // The place of the footprint, the new track and the new via.
        assert_eq!(new.len(), 3, "{path} {first} {new:?}");
        assert!(gone.len() <= 9, "{path} {gone:?}");

        // Taking all back gives the first text again, but for the removed track, which is new.
        let back = board.inverse(&changes, &changed.added).unwrap();
        let back = change(&changed.text, &written, &back);
        assert!(read(&back.text).content() == board.content(), "{path}");
        let (_, new) = differing(&text, &back.text);
        assert_eq!(new.len(), 1, "{path} {new:?}");
    }
}

/// KT-EDIT-2.3, KT-EDIT-2.5
#[test]
fn a_group_goes_with_its_last_member() {
    for (version, text) in versions() {
        let board = read(&text);
        let changes = [0, 1].map(|i| Change::RemoveTrack {
            id: board.ids.tracks[i].clone().unwrap(),
        });
        let changed = change(&text, &board, &changes);
        assert!(!changed.text.contains("(group"), "{version}");
        // Without the table of nets a new item can only name a net that something else is on.
        let copper = change(
            &changed.text,
            &read(&changed.text),
            &[via((1.0, 1.0), None)],
        );
        let written = read(&copper.text);
        assert_eq!(written.board.vias.last().unwrap().net, None, "{version}");
    }
}

/// KT-EDIT-1.3, KT-EDIT-3.5
#[test]
fn a_turn_at_the_origin_needs_a_place_for_both_angles() {
    let file = |placement: &str, pad: &str| {
        format!(
            r#"(kicad_pcb (version 20261018)
            (footprint "Lib:R" (layer "F.Cu") (uuid "00000000-0000-4000-8000-000000000001")
                {placement}
                (fp_text reference "R1" (at 0 0) (layer "F.SilkS"))
                (pad "1" smd rect {pad} (size 2 1) (layers "F.Cu"))))"#
        )
    };
    for text in [file("", "(at 0 0)"), file("(transform)", "")] {
        let board = read(&text);
        let turn = move_to(&board, "R1", (0.0, 0.0), 90.0);
        let result = change_board(&text, &board, &[turn]);
        assert!(matches!(result, Err(EditError::Refused(why)) if why[0].0 == 0));
    }
    let text = file("(  transform (scale 1 1))", "(at 0 0)");
    let board = read(&text);
    let changes = [move_to(&board, "R1", (0.0, 0.0), 270.0)];
    let changed = change(&text, &board, &changes);
    let transformed = "(  transform (translate 0 0) (rotate -90) (scale 1 1))";
    assert!(changed.text.contains(transformed));
    let written = read(&changed.text);
    assert_same(&written.board, &board.with(&changes).unwrap().board, 0.0);
    for stale in [
        file("(transform (rotate 90))", "(at 0 0)"),
        file("(transform)", "(at 0 0 90)"),
    ] {
        let result = change_board(&stale, &board, &[]);
        assert!(matches!(result, Err(EditError::NotAsPlanned)));
    }
}

/// KT-EDIT-1.3, KT-EDIT-2.2, KT-EDIT-3.4
#[test]
fn what_a_file_cannot_hold_is_named_and_nothing_is_changed() {
    let text = sample(20_241_229);
    let dimension = r#"(dimension (type orthogonal) (layer "F.SilkS") (pts (xy 1 1) (xy 2 1)) (height 1)
			(orientation 0) (format (units 3)) (style (thickness 0.1)))
		(fp_line"#;
    let text = text.replacen("(fp_line", dimension, 1);
    let board = read(&text);
    let far = track((3000.0, 0.0), (3001.0, 0.0), Some("GND"));
    let turned = move_to(&board, "R1", (0.0, 0.0), 0.0);
    match change_board(&text, &board, &[via((1.0, 1.0), None), far, turned]) {
        Err(EditError::Refused(why)) => {
            assert_eq!(why.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [1, 2]);
            assert!(why[0].1.starts_with("the track of GND at (3000, 0): "));
            assert!(why[1].1.starts_with("R1: it holds a dimension"));
        }
        other => panic!("{other:?}"),
    }
    // Moved only, the dimension goes along.
    let moved = change(&text, &board, &[move_to(&board, "R1", (21.0, -30.0), 90.0)]);
    assert!(moved.text.contains("(pts (xy 2 1) (xy 3 1))"));
}

/// KT-EDIT-1.4
#[test]
fn locked_items_and_shared_ids_cannot_be_changed() {
    let text = sample(20_241_229);
    let locked = text.replacen(
        "(segment (start 1 1)",
        "(segment (locked yes) (start 1 1)",
        1,
    );
    let board = read(&text);
    assert_eq!(read(&locked).ids.tracks[0], None);
    let id = board.ids.tracks[0].clone().unwrap();
    let remove = [Change::RemoveTrack { id }];
    let late = change_board(&locked, &board, &remove);
    assert!(late.unwrap_err().to_string().ends_with("it is locked"));
    let twice = text.replace("000000000011", "000000000010");
    assert_eq!(read(&twice).ids.tracks[..2], [None, None]);
    let group = text.replacen("(group \"routes\"", "(group \"routes\" (locked yes)", 1);
    assert_eq!(read(&group).ids.tracks[..2], [None, None]);
}

/// KT-EDIT-1.4, KT-EDIT-4.2, KT-LIVE-10.4
#[test]
fn a_burst_rechecks_which_item_each_id_names() {
    let dir = Fixture::new();
    let path = dir.join("items.kicad_pcb");
    let mut file = BoardFile::new(&path);
    let header = r#"(kicad_pcb (version 20240108)
        (layers (0 "F.Cu" signal) (31 "B.Cu" signal))
        (net 1 "A") (net 2 "B")"#;
    let first = r#"(segment (start 1 1) (end 3 1) (width 0.2) (layer "F.Cu") (net 1) (uuid "t1"))"#;
    let second =
        r#"(segment (start 5 1) (end 7 1) (width 0.2) (layer "F.Cu") (net 2) (uuid "t2"))"#;
    let others = r#"(via (at 2 2) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net 1) (uuid "v1"))
        (via (at 4 4) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (net 1) (uuid "v2"))
        (footprint "R" (layer "F.Cu") (at 8 3) (path "/a") (uuid "f1"))
        (footprint "R" (layer "F.Cu") (at 9 3) (path "/b") (uuid "f2"))"#;
    let original = format!("{header} {first} {second} {others})");
    fs::write(&path, &original).unwrap();
    let expected = file.read().unwrap();
    let mut swapped = original;
    for (one, two) in [("t1", "t2"), ("v1", "v2"), ("f1", "f2")] {
        swapped = swapped
            .replace(one, "temp")
            .replace(two, one)
            .replace("temp", two);
    }
    fs::write(&path, &swapped).unwrap();
    assert_eq!(file.read().unwrap().content(), expected.content());
    let remove = Change::RemoveTrack { id: "t1".into() };
    for change in [
        remove.clone(),
        Change::RemoveVia { id: "v1".into() },
        Change::MoveComponent {
            id: "f1".into(),
            position: Point::ZERO,
            rotation: 0.0,
        },
    ] {
        assert!(matches!(
            file.apply("", &expected, &[change]),
            Err(ecad_edit::ApplyError::Changed)
        ));
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), swapped);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), 1);

    // Reordering the items and changing an unrelated id is harmless.
    let reordered = format!("{header} {second} {first} {others})").replace("v1", "v3");
    fs::write(&path, reordered).unwrap();
    file.apply("", &expected, &[remove]).unwrap();
    let after = file.read().unwrap();
    assert_eq!(after.board.tracks, expected.board.tracks[1..]);
    assert_eq!(after.ids.vias[0].as_deref(), Some("v3"));
}

fn project() -> (Fixture, std::path::PathBuf) {
    let dir = Fixture::new();
    let path = dir.join("sensor-module.kicad_pcb");
    fs::copy(SENSOR, &path).unwrap();
    fs::copy(
        "docs/samples/sensor-module.kicad_pro",
        path.with_extension("kicad_pro"),
    )
    .unwrap();
    (dir, path)
}

/// KT-EDIT-4.1, KT-EDIT-4.3
#[test]
fn a_burst_on_disk_has_the_rules_of_the_project_and_one_backup() {
    let (dir, path) = project();
    let before = fs::read_to_string(&path).unwrap();
    let mut file = BoardFile::new(&path);
    let read = file.read().unwrap();
    let power = read.board.net_by_name("+3V3");
    assert_eq!(read.rules.of(&read.board, power).track_width, 400_000);
    assert_eq!(read.rules.of(&read.board, power).clearance, 150_000);

    let quiet = |_: &Snapshot, _: &[ecad_edit::Conflict]| Vec::new();
    let spot = read.board.components[part(&read, "C1")].position;
    let turn = Change::MoveComponent {
        id: read.ids.components[part(&read, "C1")].clone().unwrap(),
        position: spot + Point::from_mm(0.02, 0.0),
        rotation: 270.0,
    };
    let remove = Change::RemoveTrack {
        id: read.ids.tracks[0].clone().unwrap(),
    };
    for changes in [vec![remove], vec![turn]] {
        let options = Options::default();
        let base = file.read().unwrap();
        let report = run(&mut file, &base, changes.clone(), &options, quiet).unwrap();
        assert_eq!(report.applied, changes);
        assert_eq!(report.changed_after, []);
        assert!(
            report.diagnostics[0]
                .message
                .starts_with("Zones are filled as before")
        );
    }
    let backup = path.with_extension("kicad_pcb.bak");
    assert_eq!(file.backup(), Some(backup.clone()));
    assert_eq!(fs::read_to_string(&backup).unwrap(), before);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), 3);
    let after = file.read().unwrap();
    assert_eq!(after.board.tracks.len(), read.board.tracks.len() - 1);
    assert_eq!(file.written(), Some(after));
}

/// KT-EDIT-4.2, KT-EDIT-4.3
#[test]
fn an_open_or_changed_board_is_not_written() {
    let (dir, path) = project();
    let before = fs::read_to_string(&path).unwrap();
    let mut file = BoardFile::new(&path).keeping(Keep::Nothing);
    let read = file.read().unwrap();
    let changes = [via((101.0, -82.0), None)];
    let lock = kicad_tools::files::lock_file(&path);
    fs::write(&lock, "").unwrap();
    match file.apply("", &read, &changes) {
        Err(ecad_edit::ApplyError::Failed(EditError::Open { lock: found })) => {
            assert_eq!(found, lock);
        }
        other => panic!("{other:?}"),
    }
    let stack = read.board.stack();
    let mut thin = stack.clone();
    for layer in &mut thin.layers {
        layer.entry.thickness /= 2;
    }
    let refused = file.change_stackup(&stack, &thin);
    assert!(matches!(refused, Err(EditError::Open { .. })));
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    fs::remove_file(&lock).unwrap();

    file.change_stackup(&stack, &thin).unwrap();
    let again = file.change_stackup(&stack, &thin);
    assert!(matches!(again, Err(EditError::Changed(_))));
    // Nobody touched the copper, so the burst still fits; a track less is another board.
    fs::write(&path, &before).unwrap();
    let id = read.ids.tracks[0].clone().unwrap();
    let less = change(&before, &read, &[Change::RemoveTrack { id }]);
    fs::write(&path, &less.text).unwrap();
    assert!(matches!(
        file.apply("", &read, &changes),
        Err(ecad_edit::ApplyError::Changed)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), less.text);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), 2);

    fs::write(path.with_extension("kicad_pcb.editing"), "").unwrap();
    let busy = file.apply("", &file.clone().read().unwrap(), &changes);
    assert!(matches!(
        busy,
        Err(ecad_edit::ApplyError::Failed(EditError::Busy { .. }))
    ));
}

/// KT-EDIT-1.2
#[test]
fn a_kicad_5_board_takes_what_it_has_a_form_for() {
    let text = r#"(kicad_pcb (version 20171130) (host pcbnew 5.1)
  (layers (0 Top signal) (31 Bottom signal))
  (net 0 "")
  (net 1 GND)
  (module Lib:R (layer Bottom) (tedit 5A) (tstamp 5B000001) (at 10 10)
    (pad 1 smd rect (at 1 0) (size 1 1) (layers Bottom) (net 1 GND)))
  (segment (start 0 0) (end 1 0) (width 0.25) (layer Bottom) (net 1) (tstamp 5B000002))
)
"#;
    let board = read(text);
    let changes = [
        Change::RemoveTrack {
            id: "5B000002".into(),
        },
        Change::MoveComponent {
            id: "5B000001".into(),
            position: Point::from_mm(5.0, -5.0),
            rotation: 90.0,
        },
        track((0.0, 0.0), (1.0, 0.0), Some("GND")),
    ];
    let changed = change(text, &board, &changes);
    assert_same(
        &read(&changed.text).board,
        &board.with(&changes).unwrap().board,
        1.0,
    );
    let added = "  (segment (start 0 0) (end 1 0) (width 0.2) (layer \"Top\") (net 1) (tstamp ";
    assert!(changed.text.contains(added), "{}", changed.text);
    assert!(changed.text.contains("(at 5 5 90)") && changed.text.contains("(at 1 0 90)"));
    let arc = Change::AddTrack {
        layer: Layer::TOP_COPPER,
        width: 200_000,
        shape: Shape::Arc {
            center: Point::ZERO,
            radius: 1_000_000,
            start_angle: 0.0,
            sweep: 90.0,
        },
        net: None,
    };
    let refused = change_board(text, &board, &[arc]).unwrap_err();
    assert!(
        refused
            .to_string()
            .ends_with("KiCad 5 has no curved tracks")
    );
}

/// KT-EDIT-4.4
#[cfg(unix)]
#[test]
fn a_link_to_a_board_stays_a_link() {
    let (dir, path) = project();
    let link = dir.join("link.kicad_pcb");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let mut file = BoardFile::new(&link).keeping(Keep::Nothing);
    let read = file.read().unwrap();
    file.apply("", &read, &[via((101.0, -82.0), None)]).unwrap();
    assert!(link.symlink_metadata().unwrap().is_symlink());
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(
        self::read(&text).board.vias.len(),
        read.board.vias.len() + 1
    );
    // The board is open under its own name.
    fs::write(kicad_tools::files::lock_file(&path), "").unwrap();
    let now = file.read().unwrap();
    let open = file.apply("", &now, &[via((102.0, -82.0), None)]);
    assert!(matches!(
        open,
        Err(ecad_edit::ApplyError::Failed(EditError::Open { .. }))
    ));
    fs::remove_file(&link).unwrap();
}
