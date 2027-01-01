//! Footprints that lost something on the way into a file, or got something they did not have.

use ecad_model::board::{
    Board, BoardText, Component, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad, PadKind,
    PadShape, TextRole,
};
use ecad_model::geometry::{BBox, Contour, Coord, Point, Polygon, Shape, Size, Stroke, mm};
use ecad_model::layer::{Layer, LayerSpan, Side};
use kicad_tools::library::{LibraryError, update_footprint};
use kicad_tools::read_footprint;
use kicad_tools::write::{FootprintOptions, WriteError, Written, footprint};

const EFFECTS: &str = "(effects (font (size 1 1) (thickness 0.15)))";

fn read(text: &str) -> Board {
    let read = read_footprint("t.kicad_mod", text).unwrap_or_else(|e| panic!("{e}: {text}"));
    read.footprints.into_iter().next().unwrap()
}

fn try_write(board: &Board) -> Result<Written, WriteError> {
    let options = FootprintOptions {
        embed_models: true,
        ..FootprintOptions::default()
    };
    footprint(board, &options)
}

fn write(board: &Board) -> Written {
    try_write(board).unwrap()
}

fn file(items: &str) -> String {
    format!(
        "(footprint \"S\" (version 20241229) (generator \"x\")\n\t(layer \"F.Cu\")\n{items}\n)\n"
    )
}

fn board() -> Board {
    read(&file(""))
}

fn silk(shape: Shape) -> Graphic {
    Graphic {
        id: None,
        layer: Layer::Silkscreen(Side::Top),
        shape,
        stroke: Stroke {
            width: mm(0.12),
            ..Stroke::default()
        },
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
    }
}

fn arc(sweep: f64) -> Shape {
    Shape::Arc {
        center: Point::from_mm(1.0, 2.0),
        radius: mm(1.0),
        start_angle: 30.0,
        sweep,
    }
}

fn bbox(board: &Board) -> BBox {
    let boxes = board.graphics.iter().map(|g| g.shape.bbox());
    boxes
        .reduce(|mut a, b| {
            a.union(&b);
            a
        })
        .unwrap()
}

fn assert_full_circle(board: &Board, what: &str) {
    let b = bbox(board);
    let near = |a: Coord, b: f64| (a - mm(b)).abs() <= 20;
    assert!(
        near(b.min.x, 0.0) && near(b.max.x, 2.0) && near(b.min.y, 1.0) && near(b.max.y, 3.0),
        "{what}: {b:?}"
    );
}

#[test]
fn an_arc_that_closes_is_a_circle() {
    for sweep in [360.0, -360.0, 359.999_99, 359.5, 400.0, -720.0] {
        let mut b = board();
        b.graphics.push(silk(arc(sweep)));
        let w = write(&b);
        assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
        assert_eq!(w.text.contains("fp_circle"), sweep.abs() >= 360.0);
        assert_full_circle(&read(&w.text), &sweep.to_string());

        // In place, from a half circle.
        let half = file(
            "\t(fp_arc (start 2 -2) (mid 1 -3) (end 0 -2) (stroke (width 0.12) (type solid)) (layer \"F.SilkS\"))",
        );
        let mut b = read(&half);
        b.graphics[0].shape = arc(sweep);
        let new = update_footprint(&half, &b).unwrap().text;
        assert_full_circle(&read(&new), &format!("{sweep} in place"));
    }
    // One of KiCad 5, given back and moved.
    let old = "(module S (layer F.Cu) (fp_arc (start 1 -2) (end 2 -2) (angle 360) (layer F.SilkS) (width 0.12) (tstamp 5A)) (fp_arc (start 9 0) (end 8 0) (angle 90) (layer F.SilkS) (width 0.12)))";
    let mut b = read(old);
    let w = write(&b);
    assert_eq!(w.text.matches("(fp_circle").count(), 1, "{}", w.text);
    assert_eq!(update_footprint(old, &b).unwrap().text, old);
    b.graphics.truncate(1);
    b.graphics[0].layer = Layer::Fabrication(Side::Top);
    let new = update_footprint(old, &b).unwrap().text;
    assert!(new.contains("5A") && !new.contains("fp_arc"), "{new}");
    assert_full_circle(&read(&new), "moved to another layer");
}

#[test]
fn a_hole_without_copper_gets_none() {
    for (kind, layers) in [
        ("thru_hole", "\"*.Mask\""),
        ("np_thru_hole", "\"*.Mask\""),
        ("np_thru_hole", "\"*.Cu\" \"*.Mask\""),
        ("thru_hole", "\"*.Cu\""),
        ("thru_hole", "\"F.Cu\" \"F.Mask\""),
    ] {
        for size in ["1 1", "2 2"] {
            let text = file(&format!(
                "(pad \"1\" {kind} circle (at 0 0) (size {size}) (drill 1) (layers {layers}))"
            ));
            let b = read(&text);
            let w = write(&b);
            assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
            assert_eq!(read(&w.text).pads, b.pads, "{kind} {layers} {size}");
        }
    }
}

/// KT-FOOTPRINT-4.8, KT-WFOOT-4.4
#[test]
fn an_omitted_land_matches_the_offset_slot_including_its_size() {
    let mut board = read(&file(
        r#"(pad "1" thru_hole rect (at 1 2) (size 3 2)
        (drill oval 0.8 1.2 (offset 0.2 0)) (layers "F.Cu" "*.Mask"))"#,
    ));
    let written = write(&board);
    assert_eq!(written.diagnostics, []);
    assert_eq!(read(&written.text).pads, board.pads);

    let (layer, land) = &mut board.pads[0].layer_overrides[0];
    assert_eq!(*layer, Layer::BOTTOM_COPPER);
    assert_eq!(land.offset, Point::from_mm(-0.2, 0.0));
    assert_eq!(land.size, Size::new(mm(0.8), mm(1.2)));
    land.size = Size::default();
    let written = write(&board);
    assert_eq!(written.diagnostics[0].code, "kicad.lib.copper-not-written");
    assert!(written.text.contains(r#"(layers "*.Cu" "*.Mask")"#));
}

#[test]
fn a_hole_that_ends_inside_the_board_lists_its_layers() {
    let mut b = board();
    b.pads.push(Pad {
        number: "1".into(),
        kind: PadKind::ThroughHole,
        size: Size::new(mm(2.0), mm(2.0)),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::Copper(1),
        }),
        drill: Some(ecad_model::board::Drill {
            diameter: mm(1.0),
            plated: true,
            ..Default::default()
        }),
        ..Pad::default()
    });
    let w = write(&b);
    assert!(
        w.text.contains("(layers \"F.Cu\" \"In1.Cu\")"),
        "{}",
        w.text
    );
    assert_eq!(w.diagnostics.len(), 1, "{:?}", w.diagnostics);
}

#[test]
fn the_right_one_of_two_pads_at_one_place_goes() {
    for (kind, a, b) in [
        ("thru_hole", "\"*.Mask\"", "\"*.Cu\" \"*.Mask\""),
        ("smd", "\"F.Cu\" \"F.Mask\"", "\"F.Paste\""),
        ("smd", "\"F.Mask\"", "\"F.Cu\" \"F.Mask\""),
        ("smd", "\"F.Cu\" \"F.Paste\"", "\"F.Cu\" \"F.Mask\""),
    ] {
        for (a, b) in [(a, b), (b, a)] {
            let drill = if kind == "smd" { "" } else { "(drill 0.6)" };
            let pad = |layers: &str| {
                format!("(pad \"2\" {kind} rect (at 1 0) (size 1 1) {drill} (layers {layers}))")
            };
            let text = file(&format!("{}\n{}", pad(a), pad(b)));
            let old = read(&text);
            for i in 0..2 {
                let mut after = old.clone();
                after.pads.remove(i);
                let new = update_footprint(&text, &after).unwrap().text;
                assert_eq!(read(&new).pads, after.pads, "{a} | {b} without {i}");
            }
        }
    }
    // Written alike, as single layers have no form here: refused rather than mixed up.
    let pad = |layers: &str| {
        format!(
            "(pad \"2\" thru_hole rect (at 1 0) (size 1 1) (drill 0.6) (layers \"*.Cu\") (die_delay {layers}))"
        )
    };
    let text = file(&format!("{}\n{}", pad("5"), pad("7")));
    let mut after = read(&text);
    after.pads.remove(0);
    match update_footprint(&text, &after) {
        Ok(new) => assert_eq!(read(&new.text).pads, after.pads),
        Err(e) => assert!(matches!(e, LibraryError::Unsupported(_)), "{e}"),
    }
}

#[test]
fn a_change_of_a_pad_that_has_no_form_is_an_error() {
    let text = file(
        "(pad \"2\" smd rect (at 1 0) (size 1 1) (layers \"F.Cu\") (die_length 1) (die_delay 5))",
    );
    let old = read(&text);
    let mut b = old.clone();
    b.pads[0].number = "3".into();
    assert_eq!(
        read(&update_footprint(&text, &b).unwrap().text).pads[0].number,
        "3"
    );
    let mut b = old.clone();
    b.pads[0].die.as_mut().unwrap().delay_ps = Some(9.0);
    assert!(update_footprint(&text, &b).is_err());
    let mut b = old.clone();
    b.components[0].height = Some(mm(1.0));
    assert!(update_footprint(&text, &b).is_err());
    let mut b = old;
    b.components[0].position.x = mm(1.0);
    assert!(update_footprint(&text, &b).is_err());
}

fn embedded(name: &str, format: ModelFormat, data: &[u8]) -> Model3d {
    Model3d {
        source: ModelSource::Embedded {
            name: name.into(),
            data: data.into(),
        },
        format,
        ..Model3d::from_path("")
    }
}

#[test]
fn one_table_holds_all_embedded_files() {
    let font = "(file (name \"f.ttf\") (type font) (data |AAAA|) (checksum \"0\"))";
    let model = |name: &str, fill| embedded(name, ModelFormat::Step, &[fill; 32]);
    let table = format!("\t(embedded_files\n\t\t{font}\n\t)");
    let text = file(&table);
    let mut b = read(&text);
    b.components[0].models.push(model("a.step", 1));
    let one = update_footprint(&text, &b).unwrap().text;
    assert_eq!(one.matches("(embedded_files").count(), 1, "{one}");

    // Also in a file that has two tables already, with the model in either.
    let start = one.find("(file").unwrap();
    assert!(
        one[start..].starts_with(font) && one.contains("a.step"),
        "{one}"
    );
    let before = one.replacen(
        "\t(embedded_files",
        &format!("{table}\n\t(embedded_files"),
        1,
    );
    let after = format!("{}\n{table}\n)\n", one.strip_suffix("\n)\n").unwrap());
    for (text, tables) in [(one, 1), (before, 2), (after, 2)] {
        assert_eq!(text.matches("(embedded_files").count(), tables);
        let mut b = read(&text);
        assert_eq!(b.components[0].models.len(), 1, "{text}");
        b.components[0].models.push(model("b.step", 2));
        let two = update_footprint(&text, &b).unwrap().text;
        assert_eq!(two.matches("(embedded_files").count(), tables, "{two}");
        assert_eq!(read(&two).components[0].models, b.components[0].models);
        b.components[0].models[0] = model("a.step", 3);
        let three = update_footprint(&two, &b).unwrap().text;
        assert_eq!(read(&three).components[0].models, b.components[0].models);
        b.components[0].models.clear();
        let none = update_footprint(&three, &b).unwrap().text;
        assert!(none.contains(font) && !none.contains(".step"), "{none}");
    }
}

#[test]
fn an_embedded_model_reads_back() {
    let with = |name: &str, format, data: &[u8]| {
        let mut b = board();
        b.components[0].models.push(embedded(name, format, data));
        b
    };
    for (name, format, stored) in [
        ("SOT23", ModelFormat::Step, "SOT23.step"),
        ("a.wrl", ModelFormat::Step, "a.wrl.step"),
        ("step", ModelFormat::Step, "step.step"),
        ("a.STP", ModelFormat::Step, "a.STP"),
        ("a.stpZ", ModelFormat::Step, "a.stpZ"),
        ("a.stp.gz", ModelFormat::Step, "a.stp.gz"),
        ("a.p21", ModelFormat::Step, "a.p21.step"),
        ("a.stepz", ModelFormat::Step, "a.stepz.step"),
        ("b", ModelFormat::Wrl, "b.wrl"),
        ("c", ModelFormat::Iges, "c.igs"),
    ] {
        let w = write(&with(name, format, &[1; 32]));
        let back = read(&w.text).components.remove(0).models.remove(0);
        assert_eq!(back.format, format);
        let ModelSource::Embedded { name, data } = back.source else {
            panic!("{:?}", back.source);
        };
        assert_eq!((name.as_str(), &data[..]), (stored, &[1; 32][..]));
    }
    // KiCad unpacks a file only by its name.
    for (name, stored) in [
        ("a.stepz", "a.stepz.stpz"),
        ("a.stp", "a.stp.stpz"),
        ("a.step", "a.step.stpz"),
        ("a.p21.gz", "a.p21.gz.stpz"),
    ] {
        let data = b"PK\x03\x04";
        let w = write(&with(name, ModelFormat::Step, data));
        assert!(w.text.contains(stored), "{}", w.text);
        assert_eq!(
            read(&w.text).components[0].models,
            [embedded(stored, ModelFormat::Step, data)]
        );
    }
    let w = write(&with("empty.step", ModelFormat::Step, &[]));
    assert!(!w.text.contains("embed"), "{}", w.text);
    assert!(
        w.diagnostics[0].message.contains("empty.step"),
        "{:?}",
        w.diagnostics
    );
}

#[test]
fn compressed_model_names_survive_collisions_analysis_and_unpacking() {
    let mut b = board();
    let model = |name: &str, fill| embedded(name, ModelFormat::Step, &[0x1f, 0x8b, fill]);
    let first = model("µ.A.STP.Gz", 1);
    let second = model("µ.A.STP.Gz", 2);
    b.components[0].models = vec![first.clone(), second.clone()];
    b.components[0].analysis_models = vec![first.clone(), second];
    let written = write(&b);
    assert!(written.diagnostics.is_empty(), "{:?}", written.diagnostics);
    let back = read(&written.text);
    assert_eq!(back.components[0].models, [first, model("µ.A_2.STP.Gz", 2)]);
    assert_eq!(
        back.components[0].analysis_models,
        [
            model("µ.A.analysis.STP.Gz", 1),
            model("µ.A_2.analysis.STP.Gz", 2)
        ]
    );
    assert_eq!(write(&back).text, written.text);
    let unpacked = kicad_tools::models::unpack_models(&written.text, "/tmp").unwrap();
    assert_eq!(unpacked.models.len(), 2);
    for (i, file) in unpacked.models.iter().enumerate() {
        assert_eq!(file.path, format!("/tmp/model-{i}.STP.Gz"));
        assert!(unpacked.text.contains(&file.path));
    }
}

#[test]
fn texts_that_name_the_part_follow_it() {
    let items = format!(
        "(property \"Reference\" \"REF**\" (at 0 0 0) (layer \"F.SilkS\") {EFFECTS})
(property \"Value\" \"S\" (at 0 1 0) (layer \"F.Fab\") {EFFECTS})
(fp_text user \"${{REFERENCE}}\" (at 0 2 0) (layer \"F.Fab\") {EFFECTS})
(fp_text user \"REF**\" (at 0 3 0) (layer \"F.Fab\") {EFFECTS})
(fp_text user \"${{VALUE}} of ${{REFERENCE}}\" (at 0 4 0) (layer \"F.Fab\") {EFFECTS})"
    );
    let text = file(&items);
    let mut b = read(&text);
    b.components[0].designator = "U1".into();
    let new = update_footprint(&text, &b).unwrap().text;
    assert_eq!(
        new,
        text.replace("\"Reference\" \"REF**\"", "\"Reference\" \"U1\"")
    );
    b.components[0].value = "V".into();
    // The caller moves one of them and gives another a text of its own.
    b.texts[2].text.position.x = mm(1.0);
    b.texts[3].text.text = "mine".into();
    let new = update_footprint(&text, &b).unwrap().text;
    assert!(
        new.contains("(fp_text user \"${REFERENCE}\" (at 1 2 0)"),
        "{new}"
    );
    assert!(new.contains("${VALUE} of ${REFERENCE}"), "{new}");
    let texts: Vec<String> = read(&new).texts.into_iter().map(|t| t.text.text).collect();
    assert_eq!(texts, ["U1", "V", "U1", "mine", "V of U1"]);
}

#[test]
fn every_designator_and_value_text_is_written() {
    let mut b = board();
    b.components[0].designator = "REF**".into();
    b.components[0].value = "V".into();
    let text = |role, y: f64, component| BoardText {
        role,
        component,
        ..{
            let t = format!("(fp_text user \"T\" (at 3 {y} 0) (layer \"F.Fab\") {EFFECTS})");
            read(&file(&t)).texts.remove(0)
        }
    };
    b.texts = vec![
        text(TextRole::Designator, 1.0, None),
        text(TextRole::Value, 2.0, None),
        text(TextRole::Designator, 3.0, Some(0)),
        text(TextRole::Value, 4.0, Some(0)),
    ];
    let w = write(&b);
    assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
    let mut back: Vec<(String, Coord)> = read(&w.text)
        .texts
        .into_iter()
        .map(|t| (t.text.text, t.text.position.y))
        .collect();
    back.sort_by_key(|(_, y)| -y);
    let wanted = [("REF**", 1.0), ("V", 2.0), ("REF**", 3.0), ("V", 4.0)];
    assert_eq!(back, wanted.map(|(t, y)| (t.to_owned(), mm(-y))));
}

#[test]
fn a_text_becomes_bold_in_every_version() {
    for version in ["20241229", "20260826"] {
        let user = |name: &str, bold: &str| {
            format!(
                "(fp_text user \"{name}\" (at 0 0 0) (layer \"F.Fab\") (effects (font (size 1 1) (thickness 0.1){bold})))"
            )
        };
        let text = file(&format!("{}\n{}", user("A", ""), user("B", " (bold yes)")))
            .replace("20241229", version);
        let mut b = read(&text);
        b.texts[0].text.style.bold = true;
        b.texts[1].text.style.bold = false;
        let mut new = b.texts[0].clone();
        new.text.text = "C".into();
        new.text.position.y = mm(2.0);
        b.texts.push(new);
        let new = update_footprint(&text, &b)
            .unwrap_or_else(|e| panic!("{version}: {e}"))
            .text;
        let back = read(&new);
        for (a, b) in back.texts.iter().zip(&b.texts) {
            assert_eq!(a.text.text, b.text.text);
            assert_eq!(a.text.style.bold, b.text.style.bold);
            assert!((a.text.style.thickness - b.text.style.thickness).abs() <= 1);
        }
    }
}

type Change = fn(&mut Board, f64);

#[test]
fn numbers_that_are_not_finite_are_refused() {
    let base = file(&format!(
        "(fp_text user \"T\" (at 0 0 0) (layer \"F.Fab\") {EFFECTS})
(pad \"1\" thru_hole rect (at 0 0) (size 2 2) (drill oval 1 1.5) (layers \"*.Cu\"))
(model \"a.step\" (offset (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0)))"
    ));
    let changes: [Change; 11] = [
        |b, v| b.pads[0].rotation = v,
        |b, v| {
            b.holes.push(Hole::default());
            b.holes[0].drill.slot_rotation = v;
        },
        |b, v| b.pads[0].paste_margin_ratio = Some(v),
        |b, v| b.pads[0].drill.as_mut().unwrap().slot_rotation = v,
        |b, v| b.texts[0].text.rotation = v,
        |b, v| b.components[0].rotation = v,
        |b, v| b.components[0].models[0].scale[1] = v,
        |b, v| b.components[0].models[0].rotation[2] = v,
        |b, v| b.components[0].models[0].opacity = v,
        |b, v| {
            b.graphics.push(silk(Shape::Ellipse {
                center: Point::ZERO,
                radius_x: 5,
                radius_y: 3,
                rotation: v,
            }));
        },
        |b, v| b.graphics.push(silk(arc(v))),
    ];
    for (i, change) in changes.iter().enumerate() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut b = read(&base);
            change(&mut b, v);
            let e = try_write(&b).unwrap_err();
            assert!(matches!(e, WriteError::NotFinite(_)), "{i} {v}: {e:?}");
            let e = update_footprint(&base, &b).unwrap_err();
            assert!(matches!(e, LibraryError::Unsupported(_)), "{i} {v}: {e:?}");
        }
    }
}

#[test]
fn a_description_adds_no_field() {
    let text = file("\t(descr \"old\")\n\t(tags \"a\")");
    let mut b = read(&text);
    let properties = &mut b.components[0].properties;
    properties.insert("description".into(), "new".into());
    let new = update_footprint(&text, &b).unwrap().text;
    assert_eq!(new, text.replace("old", "new"));
    // The data sheet has no other place than its field.
    let properties = &mut b.components[0].properties;
    properties.insert("datasheet".into(), "d.pdf".into());
    let new = update_footprint(&text, &b).unwrap().text;
    assert_eq!(read(&new).components[0].properties["datasheet"], "d.pdf");
    // One that is asked for by its name is added.
    let properties = &mut b.components[0].properties;
    properties.insert("Description".into(), "new".into());
    let new = update_footprint(&text, &b).unwrap().text;
    assert!(new.contains("(property \"Description\" \"new\""), "{new}");
}

#[test]
fn changed_files_keep_their_line_ends() {
    let text = file("\t(descr \"old\")\n\t(fp_line (start 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer \"F.Fab\"))")
        .replace('\n', "\r\n");
    let mut b = read(&text);
    let mut line = b.graphics[0].clone();
    line.shape = arc(90.0);
    b.graphics.push(line);
    let properties = &mut b.components[0].properties;
    properties.insert("MPN".into(), "x".into());
    b.components[0].models.push(Model3d {
        source: ModelSource::Embedded {
            name: "a.step".into(),
            data: (0..=255).collect::<Vec<u8>>().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    });
    let new = update_footprint(&text, &b).unwrap().text;
    assert_eq!(
        new.matches('\n').count(),
        new.matches("\r\n").count(),
        "{new:?}"
    );
    assert_eq!(read(&new).components[0].models, b.components[0].models);
}

fn land(mask_margin: Option<Coord>, paste_margin: Option<Coord>) -> Pad {
    Pad {
        number: "1".into(),
        component: Some(0),
        shape: PadShape::Rect,
        size: Size::new(mm(1.2), mm(0.6)),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        mask: [true, false],
        paste: [true, false],
        mask_margin,
        paste_margin,
        ..Pad::default()
    }
}

#[test]
fn a_margin_of_zero_is_reported() {
    let mut b = board();
    b.pads = vec![land(Some(0), Some(0)); 3];
    let w = write(&b);
    assert_eq!(w.diagnostics.len(), 2, "{:?}", w.diagnostics);
    assert!(w.diagnostics[0].message.contains("mask") && w.diagnostics[0].message.contains('3'));
    b.pads = vec![land(None, Some(-1000)), land(Some(1000), None)];
    let lost = write(&b).diagnostics;
    assert!(lost.is_empty(), "{lost:?}");
    // A file of this version tells it from the board's setting, one of KiCad 7 does not.
    b.pads = vec![land(Some(mm(0.1)), None)];
    let text = write(&b).text;
    let mut b = read(&text);
    b.pads[0].mask_margin = Some(0);
    let new = update_footprint(&text, &b).unwrap().text;
    assert_eq!(read(&new).pads, b.pads);
    let old = text.replace("20241229", "20221018");
    assert!(update_footprint(&old, &b).is_err());
}

#[test]
fn a_placed_part_is_reported() {
    let base = file("(pad \"1\" smd rect (at 0 0) (size 1 1) (layers \"F.Cu\"))");
    for (at, turn, side, lines) in [
        ((0.0, 0.0), 0.0, Side::Top, 0),
        ((10.0, 5.0), 0.0, Side::Top, 1),
        ((0.0, 0.0), 90.0, Side::Top, 1),
        ((0.0, 0.0), 0.0, Side::Bottom, 1),
        ((10.0, 5.0), 90.0, Side::Bottom, 2),
    ] {
        let mut b = read(&base);
        b.components[0] = Component {
            position: Point::from_mm(at.0, at.1),
            rotation: turn,
            side,
            ..b.components[0].clone()
        };
        let lost = write(&b).diagnostics;
        assert_eq!(lost.len(), lines, "{lost:?}");
    }
    let flipped = base.replace("F.Cu", "B.Cu");
    let mut b = read(&flipped);
    assert_eq!(update_footprint(&flipped, &b).unwrap().text, flipped);
    b.pads[0].size.width = mm(2.0);
    assert_eq!(
        read(&update_footprint(&flipped, &b).unwrap().text).pads,
        b.pads
    );
}

/// The areas of the mask and paste openings on top.
fn openings(b: &Board) -> [f64; 2] {
    let mut area = [0.0; 2];
    for p in &b.pads {
        // The anchor of a free-form pad lies inside its outline.
        let largest = |polygons: Vec<Polygon>| -> f64 {
            let areas = polygons.iter().map(|p| p.outline.signed_area().abs());
            areas.fold(0.0, f64::max) / 1e12
        };
        if p.mask_open(Side::Top) {
            let copper = p.mask_geometry(Side::Top);
            area[0] += largest(p.placed_polygons(&copper, p.mask_margin.unwrap_or(0)));
        }
        area[1] += largest(p.paste_polygons(Side::Top));
    }
    area
}

#[test]
fn openings_without_copper_keep_their_size() {
    let shapes = [
        PadShape::Rect,
        PadShape::Circle,
        PadShape::Oval,
        PadShape::RoundRect {
            corner_radius: mm(0.1),
        },
        PadShape::Octagon,
        PadShape::Trapezoid {
            delta: Size::new(mm(0.2), 0),
        },
        PadShape::Chamfered {
            chamfer: mm(0.15),
            corners: [true, false, false, true],
            corner_radius: 0,
        },
    ];
    for shape in shapes {
        for (mask, paste, ratio, both) in [
            (None, Some(-mm(0.1)), None, false),
            (Some(mm(0.1)), Some(-mm(0.05)), None, true),
            (Some(mm(0.1)), Some(mm(0.1)), None, true),
            (None, Some(-mm(0.02)), Some(-0.1), true),
        ] {
            let mut b = board();
            b.pads.push(Pad {
                copper: None,
                mask: [both, false],
                shape: shape.clone(),
                rotation: 30.0,
                paste_margin_ratio: ratio,
                ..land(mask, paste)
            });
            let w = write(&b);
            assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
            assert!(!w.text.contains("_margin"), "{}", w.text);
            let (a, c) = (openings(&b), openings(&read(&w.text)));
            for (a, c) in a.into_iter().zip(c) {
                assert!((a - c).abs() < 0.002, "{shape:?}: {a} {c}\n{}", w.text);
            }
        }
    }
    // One that its margin closes.
    let mut b = board();
    b.pads.push(Pad {
        copper: None,
        mask: [false; 2],
        ..land(None, Some(-mm(0.3)))
    });
    let w = write(&b);
    assert_eq!(read(&w.text).pads, []);
    assert_eq!(w.diagnostics.len(), 1);
}

#[test]
fn a_colon_is_not_part_of_a_name() {
    let named = |name: &str, library: Option<&str>| {
        let mut b = board();
        b.components[0].footprint = name.into();
        b.components[0].library = library.map(Into::into);
        let w = write(&b);
        let name = read(&w.text).components.remove(0).footprint;
        (name, w.diagnostics.len())
    };
    assert_eq!(named("SOT:23", None), ("SOT_23".into(), 1));
    assert_eq!(named("Device:", None), ("Device_".into(), 1));
    assert_eq!(named("Lib:SOT", Some("Lib")), ("SOT".into(), 0));
    assert_eq!(named("SOT", Some("Lib")), ("SOT".into(), 0));
    let text = file("");
    let mut b = read(&text);
    b.components[0].footprint = "SOT:23".into();
    assert!(update_footprint(&text, &b).is_err());
}

/// KT-WFOOT-7.2: filled and open drawings anywhere are added to a footprint and removed again, and
/// what was there keeps its bytes.
#[test]
fn drawings_are_added_and_removed_in_place() {
    let at = Point::from_mm;
    let text = file(
        "\t(fp_line (start 0 0) (end 1 0) (stroke (width 0.12) (type solid)) (layer \"F.SilkS\") (uuid \"kept\"))\n\t(fp_text user \"T\" (at 3 3) (layer \"F.Fab\") (effects (font (size 1 1) (thickness 0.15))))\n\t(pad \"1\" smd rect (at 0 0) (size 1 1) (layers \"F.Cu\") (uuid \"pad\"))",
    );
    let before = read(&text);
    let filled = |shape| Graphic {
        filled: true,
        stroke: Stroke::default(),
        ..silk(shape)
    };
    let corners = [at(5.0, 1.0), at(8.0, 1.0), at(6.0, 4.0)];
    let polygon = Shape::Polygon(Polygon::simple(Contour::from_points(&corners)));
    let rect = |corner_radius| Shape::Rect {
        min: at(-9.0, -4.0),
        max: at(-5.0, -2.0),
        corner_radius,
    };
    let mut b = before;
    b.graphics.extend([
        filled(polygon.clone()),
        silk(polygon),
        filled(rect(0)),
        silk(rect(mm(0.4))),
        filled(rect(mm(0.4))),
        filled(Shape::Circle {
            center: at(7.0, -7.0),
            radius: mm(1.5),
        }),
        silk(arc(120.0)),
        Graphic {
            layer: Layer::Courtyard(Side::Bottom),
            ..silk(rect(0))
        },
    ]);
    let new = update_footprint(&text, &b).unwrap().text;
    assert!(new.contains("\"kept\"") && new.contains("\"pad\""), "{new}");
    let mut after = read(&new);
    assert_eq!(after.graphics.len(), 9, "{new}");
    // Items of one kind stand together in the file.
    let kinds = |b: &Board| {
        let one = |g: &Graphic| (g.shape.bbox(), g.filled, g.layer, g.stroke.width);
        let mut all: Vec<String> = b.graphics.iter().map(|g| format!("{:?}", one(g))).collect();
        all.sort();
        all
    };
    assert_eq!(kinds(&after), kinds(&b), "{new}");

    // Two go, the others stay as they are.
    let mut fewer = after.clone();
    fewer.graphics.remove(4);
    fewer.graphics.remove(2);
    let less = update_footprint(&new, &fewer).unwrap().text;
    assert_eq!(read(&less).graphics, fewer.graphics, "{less}");
    after.graphics.truncate(1);
    assert_eq!(update_footprint(&new, &after).unwrap().text, text);
}

/// KT-WFOOT-2.1: two fields with one text, where the later one in the file comes first by name.
#[test]
fn a_field_keeps_its_text_when_another_one_says_the_same() {
    let field = |name: &str, text: &str, y: i32| {
        format!(
            "\t(property \"{name}\" \"{text}\" (at 0 {y} 0) (layer \"F.Fab\") (hide yes) {EFFECTS})"
        )
    };
    let text = |description: &str, comment: &str| {
        file(&format!(
            "\t(descr \"{description}\")\n{}\n{}\n{}",
            field("Value", "100nF", 0).replace("size 1 1", "size 2 2"),
            field("Description", description, 1),
            field("Comment", comment, 2)
        ))
    };
    let old = text("100nF", "100nF");
    let mut after = read(&old);
    let properties = &mut after.components[0].properties;
    properties.insert("description".into(), "New".into());
    let new = update_footprint(&old, &after).unwrap().text;
    assert_eq!(new, text("New", "100nF"));
    let mut after = read(&old);
    let properties = &mut after.components[0].properties;
    properties.insert("Comment".into(), "Other".into());
    let new = update_footprint(&old, &after).unwrap().text;
    assert_eq!(new, text("100nF", "Other"));
}

/// KT-WFOOT-2.1: a description in its field alone, beside fields with one text that are not in the order of their names.
#[test]
fn a_description_without_a_line_of_its_own_changes_beside_equal_fields() {
    let field = |name: &str, text: &str, layer: &str| {
        format!(
            "\t(property \"{name}\" \"{text}\" (at 0 0 0) (layer \"{layer}\") (hide yes) {EFFECTS})"
        )
    };
    let text = |description: &str| {
        file(&format!(
            "{}\n{}\n{}\n{}",
            field("Datasheet", "", "B.Fab"),
            field("Description", description, "B.Fab"),
            field("Primitive", "C", "B.Fab"),
            field("Density", "C", "F.Fab"),
        ))
    };
    let old = text("");
    let mut after = read(&old);
    let properties = &mut after.components[0].properties;
    assert!(!properties.contains_key("description"));
    properties.insert("Description".into(), "New".into());
    let changed = update_footprint(&old, &after).unwrap();
    let fields = [
        ("Datasheet", "", "B.Fab"),
        ("Description", "New", "B.Fab"),
        ("Primitive", "C", "B.Fab"),
        ("Density", "C", "F.Fab"),
    ];
    for (name, text, layer) in fields {
        let line = field(name, text, layer);
        assert!(changed.text.contains(&line), "{name}: {}", changed.text);
    }
}
