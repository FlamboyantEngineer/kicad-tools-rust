//! What another tool's parts keep on the way into a KiCad library, and what the writer tells of the rest.

use ecad_model::board::{
    Board, Component, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad, PadKind, PadShape,
    TextRole, Track, Via, ViaMask,
};
use ecad_model::geometry::{Color, Coord, Point, Shape, Size, Stroke, mm};
use ecad_model::layer::{Layer, LayerSpan, Side};
use ecad_model::schematic::{Pin, PinElectrical, SchSymbol, SimModel, SimNode, UnitBody};
use ecad_model::{Diagnostic, Severity};
use kicad_tools::library::{
    LibraryError, put_symbol, put_symbols, read_symbol, symbol_names, update_footprint,
    update_symbol,
};
use kicad_tools::write::{
    self, FOOTPRINT_VERSION, FootprintOptions, OLDEST_FOOTPRINT_VERSION, SYMBOL_VERSION,
    WriteError, footprint,
};

fn codes(notes: &[Diagnostic]) -> Vec<&str> {
    notes.iter().map(|d| d.code.as_str()).collect()
}

fn read(text: &str) -> Board {
    let read = kicad_tools::read_footprint("t.kicad_mod", text);
    read.unwrap().footprints.remove(0)
}

fn land(number: &str, x: Coord, size: Coord) -> Pad {
    Pad {
        component: Some(0),
        number: number.into(),
        position: Point::new(x, 0),
        shape: PadShape::Rect,
        size: Size::new(size, size),
        copper: Some(LayerSpan {
            from: Layer::TOP_COPPER,
            to: Layer::TOP_COPPER,
        }),
        mask: [true, false],
        paste: [true, false],
        ..Pad::default()
    }
}

/// A part as a reader of another tool gives it: without texts.
fn part() -> Board {
    let mut board = Board::default();
    board.components.push(Component {
        footprint: "QFN".into(),
        ..Component::default()
    });
    board.pads = vec![land("1", mm(-3.0), mm(0.5)), land("33", 0, mm(3.0))];
    board
}

/// KT-WFOOT-4.8
#[test]
fn vias_become_pads_of_the_copper_they_are_in() {
    let mut board = part();
    let mut inside = Via::new(Point::new(mm(1.0), mm(-1.0)), mm(0.4), mm(0.2));
    inside.mask[Side::Bottom as usize] = ViaMask::Open { diameter: mm(0.5) };
    board.vias = vec![
        inside,
        Via::new(Point::new(mm(5.0), 0), mm(0.4), mm(0.2)),
        Via {
            span: LayerSpan {
                from: Layer::TOP_COPPER,
                to: Layer::Copper(1),
            },
            ..Via::new(Point::ZERO, mm(0.4), mm(0.2))
        },
    ];
    let written = footprint(&board, &FootprintOptions::default()).unwrap();
    let back = read(&written.text);
    let holes: Vec<_> = back.pads.iter().filter(|p| p.drill.is_some()).collect();
    let numbers: Vec<_> = holes.iter().map(|p| p.number.as_str()).collect();
    assert_eq!(numbers, ["33", ""]);
    for (pad, via) in holes.iter().zip(&board.vias) {
        assert_eq!(pad.kind, PadKind::ThroughHole);
        assert_eq!((pad.position, pad.size.width), (via.position, via.diameter));
        assert_eq!(pad.drill.unwrap().diameter, via.drill);
    }
    assert_eq!(holes[0].mask, [false, true]);
    assert_eq!(holes[0].mask_margin, Some(mm(0.05)));
    assert_eq!(holes[1].mask, [false, false]);
    // The part itself stays one for surface mounting.
    assert!(written.text.contains("(attr smd)"));
    let [buried] = written.diagnostics.as_slice() else {
        panic!("{:?}", written.diagnostics);
    };
    assert_eq!(buried.code, "kicad.lib.copper-not-written");
    assert_eq!(
        (buried.severity, buried.count),
        (Severity::Warning, Some(1))
    );
}

/// KT-WFOOT-3.3
#[test]
fn tracks_become_copper_lines() {
    let mut board = part();
    let line = Shape::Line {
        start: Point::ZERO,
        end: Point::new(mm(2.0), mm(1.0)),
    };
    let arc = Shape::Arc {
        center: Point::ZERO,
        radius: mm(2.0),
        start_angle: 0.0,
        sweep: 90.0,
    };
    board.tracks = vec![
        Track::new(Layer::TOP_COPPER, mm(0.3), line.clone()),
        Track::new(Layer::BOTTOM_COPPER, mm(0.2), arc),
    ];
    let written = footprint(&board, &FootprintOptions::default()).unwrap();
    assert_eq!(written.diagnostics, []);
    let back = read(&written.text).graphics;
    let drawn: Vec<_> = back.iter().map(|g| (g.layer, g.stroke.width)).collect();
    assert_eq!(
        drawn,
        [
            (Layer::TOP_COPPER, mm(0.3)),
            (Layer::BOTTOM_COPPER, mm(0.2))
        ]
    );
    assert_eq!(back[0].shape, line);
}

/// KT-WFOOT-7.8
#[test]
fn vias_and_tracks_are_added_in_place() {
    let text = footprint(&part(), &FootprintOptions::default())
        .unwrap()
        .text;
    let mut board = read(&text);
    board
        .vias
        .push(Via::new(Point::new(mm(1.0), 0), mm(0.4), mm(0.2)));
    let line = Shape::Line {
        start: Point::ZERO,
        end: Point::new(mm(2.0), 0),
    };
    board
        .tracks
        .push(Track::new(Layer::TOP_COPPER, mm(0.3), line));
    let changed = update_footprint(&text, &board).unwrap();
    assert_eq!(changed.item.pads.len(), 3);
    assert_eq!(changed.item.pads[2].number, "33");
    assert_eq!(changed.item.graphics.len(), 1);
}

/// KT-WFOOT-2.1
#[test]
fn a_part_without_texts_gets_its_reference_and_value_beside_it() {
    let mut board = part();
    let text = footprint(&board, &FootprintOptions::default())
        .unwrap()
        .text;
    let back = read(&text);
    assert_eq!(back.components[0].designator, "REF**");
    assert_eq!(back.components[0].value, "QFN");
    let place = |board: &Board, role| {
        let mut texts = board.texts.iter();
        texts.find(|t| t.role == role).unwrap().text.position
    };
    // The largest pad reaches 1.5 mm up and down, and a text 0.5 mm.
    assert_eq!(place(&back, TextRole::Designator).y, mm(2.5));
    assert_eq!(place(&back, TextRole::Value).y, mm(-2.5));
    // The courtyard counts too.
    board.graphics.push(Graphic {
        id: None,
        layer: Layer::Courtyard(Side::Top),
        shape: Shape::Rect {
            min: Point::from_mm(-4.0, -4.0),
            max: Point::from_mm(4.0, 4.0),
            corner_radius: 0,
        },
        stroke: Stroke::default(),
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
    });
    let back = read(
        &footprint(&board, &FootprintOptions::default())
            .unwrap()
            .text,
    );
    assert_eq!(place(&back, TextRole::Designator).y, mm(5.0));
    // What the part says itself stays.
    board.components[0].value = "TPS1".into();
    let back = read(
        &footprint(&board, &FootprintOptions::default())
            .unwrap()
            .text,
    );
    assert_eq!(back.components[0].value, "TPS1");
}

/// KT-WFOOT-6.1, KT-LIMIT-2.2
#[test]
fn each_kind_of_loss_has_its_code() {
    let mut board = part();
    board.components[0].height = Some(mm(1.0));
    let told = footprint(&board, &FootprintOptions::default()).unwrap();
    let [height] = told.diagnostics.as_slice() else {
        panic!("{:?}", told.diagnostics);
    };
    assert_eq!(height.code, "kicad.lib.height-not-written");
    assert_eq!(height.severity, Severity::Info);
    assert_eq!(
        height.message,
        "The file does not hold the component height."
    );

    board.components[0].footprint = "QFN:1".into();
    board.pads[0].mask_margin = Some(0);
    board.holes = vec![Hole::default(); 2];
    let ghost = Graphic {
        id: None,
        clear: true,
        layer: Layer::Silkscreen(Side::Top),
        shape: Shape::Circle {
            center: Point::ZERO,
            radius: mm(1.0),
        },
        stroke: Stroke::default(),
        filled: true,
        component: Some(0),
        net: None,
        keepout: None,
    };
    board.graphics = vec![ghost.clone(), ghost];
    board.components[0]
        .models
        .push(Model3d::from_path("kicad-embed://a.step"));
    let told = footprint(&board, &FootprintOptions::default()).unwrap();
    let mut found = codes(&told.diagnostics);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "kicad.lib.copper-not-written",
            "kicad.lib.height-not-written",
            "kicad.lib.model-not-written",
            "kicad.lib.name-changed",
            "kicad.lib.not-written",
            "kicad.lib.zero-margin-not-written",
        ]
    );
    let erased = told.diagnostics.iter();
    let erased = erased
        .filter(|d| d.code == "kicad.lib.not-written")
        .collect::<Vec<_>>();
    assert_eq!(erased[0].count, Some(2));
    assert_eq!(erased[0].layer.as_deref(), Some("F.SilkS"));
}

/// KT-WFOOT-6.3
#[test]
fn a_board_of_several_parts_is_no_footprint() {
    let mut board = part();
    board.components.push(Component::default());
    let refused = footprint(&board, &FootprintOptions::default());
    assert_eq!(refused, Err(WriteError::SeveralComponents(2)));
}

/// KT-WFOOT-1.1, KT-WFOOT-5.1
#[test]
fn a_footprint_can_be_for_kicad_8_and_of_another_program() {
    let mut board = part();
    board.components[0].models.push(Model3d {
        source: ModelSource::Embedded {
            name: "a.step".into(),
            data: b"ISO-10303-21;".to_vec().into(),
        },
        format: ModelFormat::Step,
        ..Model3d::from_path("")
    });
    let usual = footprint(&board, &FootprintOptions::default()).unwrap();
    assert_eq!(usual.diagnostics, []);
    let models = read(&usual.text).components.remove(0).models;
    assert!(matches!(models[0].source, ModelSource::Embedded { .. }));
    let head = format!(
        "(footprint \"QFN\"\n\t(version {FOOTPRINT_VERSION})\n\t(generator \"kicad-tools\")\n"
    );
    assert!(usual.text.starts_with(&head), "{}", usual.text);

    let old = FootprintOptions {
        version: OLDEST_FOOTPRINT_VERSION,
        generator: "part server".into(),
        generator_version: "2".into(),
        ..FootprintOptions::default()
    };
    let written = footprint(&board, &old).unwrap();
    assert!(!written.text.contains("embedded_files"));
    assert!(written.text.contains("(version 20240108)"));
    let author = "(generator \"part server\")\n\t(generator_version \"2\")";
    assert!(written.text.contains(author));
    assert_eq!(codes(&written.diagnostics), ["kicad.lib.model-not-written"]);
    let older = FootprintOptions {
        version: 20_221_018,
        ..old
    };
    assert_eq!(
        footprint(&board, &older),
        Err(WriteError::Version(20_221_018))
    );
}

fn pin(number: &str, name: &str, pads: &[&str], y: f64) -> Pin {
    Pin {
        number: number.into(),
        name: name.into(),
        pad_numbers: pads.iter().map(|&p| p.into()).collect(),
        position: Point::from_mm(-5.08, y),
        length: mm(2.54),
        electrical: PinElectrical::PowerOut,
        show_name: true,
        show_number: true,
        ..Pin::default()
    }
}

fn mosfet() -> SchSymbol {
    SchSymbol {
        lib_id: "MOS".into(),
        designator: "Q".into(),
        value: "MOS".into(),
        unit: 1,
        pins: vec![
            pin("8", "D", &["8", "17"], 0.0),
            pin("G", "G", &["3"], 2.54),
        ],
        other_units: vec![UnitBody {
            unit: 2,
            graphics: Vec::new(),
            pins: vec![pin("S", "S", &["5", "6"], 0.0)],
        }],
        ..SchSymbol::default()
    }
}

/// KT-WSYM-3.6
#[test]
fn every_pad_of_a_pin_gets_a_pin() {
    let done = put_symbol(None, &mosfet(), false).unwrap();
    let pads = |s: &SchSymbol| -> Vec<(String, Point, bool)> {
        let units = s.other_units.iter().flat_map(|u| &u.pins);
        let pins = s.pins.iter().chain(units);
        pins.map(|p| (p.number.clone(), p.position, p.show_number))
            .collect()
    };
    let at = |y| Point::from_mm(-5.08, y);
    let expected = [
        ("8".to_owned(), at(0.0), true),
        ("17".to_owned(), at(0.0), false),
        ("3".to_owned(), at(2.54), true),
        ("5".to_owned(), at(0.0), true),
        ("6".to_owned(), at(0.0), false),
    ];
    assert_eq!(pads(&done.item), expected);
    // Two outputs at one place would be an error in KiCad's check.
    let kinds: Vec<_> = done.item.pins.iter().map(|p| p.electrical).collect();
    assert_eq!(
        kinds[..2],
        [PinElectrical::PowerOut, PinElectrical::Passive]
    );
    assert!(done.item.pins.iter().all(|p| !p.hidden));
    // The texts of the second pin do not lie on those of the first.
    assert_eq!(done.item.pins[1].number_size, 0);
    assert_eq!(done.item.properties["Pin numbers"], "G=3 S=5,6");
    assert_eq!(
        codes(&done.diagnostics),
        ["kicad.lib.pin-number-changed"; 2]
    );
    assert_eq!(done.diagnostics[0].items, ["G"]);
    // Written once more nothing changes.
    let again = put_symbol(None, &done.item, false).unwrap();
    assert_eq!(again.text, done.text);
}

/// KT-WSYM-3.6
#[test]
fn a_model_follows_the_numbers_of_the_pads() {
    let mut symbol = mosfet();
    let node = |name: &str, pin: &str| SimNode {
        name: name.into(),
        pin: Some(pin.into()),
    };
    symbol.simulation = Some(SimModel {
        kind: "SUBCKT".into(),
        name: "MOS".into(),
        nodes: vec![node("d", "8"), node("g", "G"), node("s", "S")],
        ..SimModel::default()
    });
    let done = put_symbol(None, &symbol, false).unwrap();
    assert_eq!(done.item.properties["Sim.Pins"], "8=d 3=g 5=s");
}

/// KT-WSYM-5.10
#[test]
fn a_pin_gets_pads_in_place() {
    let mut symbol = mosfet();
    for pins in [&mut symbol.pins, &mut symbol.other_units[0].pins] {
        for pin in pins {
            pin.pad_numbers.clear();
        }
    }
    let text = put_symbol(None, &symbol, false).unwrap().text;
    let mut after = read_symbol(&text, "MOS").unwrap().item;
    after.pins[0].pad_numbers = vec!["8".into(), "17".into()];
    let changed = update_symbol(&text, "MOS", &after).unwrap();
    assert_eq!(changed.diagnostics, []);
    let mut numbers: Vec<_> = changed.item.pins.iter().map(|p| &p.number).collect();
    numbers.sort_unstable();
    assert_eq!(numbers, ["17", "8", "G"]);
    after.pins[1].pad_numbers = vec!["3".into()];
    let changed = update_symbol(&text, "MOS", &after).unwrap();
    assert_eq!(
        codes(&changed.diagnostics),
        ["kicad.lib.pin-number-changed"]
    );
    assert_eq!(changed.item.properties["Pin numbers"], "G=3");
}

/// KT-WSYM-3.6: the maps of the symbol before name pins that are gone.
#[test]
fn pin_maps_do_not_apply_to_pins_that_have_the_numbers_of_pads() {
    let library = format!(
        "(kicad_symbol_lib (version {SYMBOL_VERSION}) (symbol \"MOS\" (pin_maps (pin_map \"A\" (map \"G\" \"3\"))) \
         (symbol \"MOS_1_1\" (pin input line (at 0 0 0) (length 1) (name \"G\") (number \"G\")))))"
    );
    let done = put_symbol(Some(&library), &mosfet(), true).unwrap();
    assert!(!done.text.contains("pin_map"));
    let maps = |d: &&Diagnostic| d.message.contains("pin maps");
    assert_eq!(done.diagnostics.iter().filter(maps).count(), 1);
    let mut plain = mosfet();
    plain.pins = vec![pin("G", "G", &[], 0.0)];
    plain.other_units.clear();
    let done = put_symbol(Some(&library), &plain, true).unwrap();
    assert!(done.text.contains("(pin_map \"A\""));
}

/// KT-WSYM-3.7
#[test]
fn placeholders_of_other_tools_do_not_become_texts() {
    let mut symbol = mosfet();
    symbol.pins.clear();
    symbol.other_units.clear();
    for (reference, value, written, told) in [
        ("R?", "10k", ("R", "10k"), 0),
        ("R", "*", ("R", "MOS"), 1),
        ("*", "10k", ("U", "10k"), 1),
        ("", "10k", ("", "10k"), 0),
    ] {
        symbol.designator = reference.into();
        symbol.value = value.into();
        let done = put_symbol(None, &symbol, false).unwrap();
        let item = &done.item;
        assert_eq!((item.designator.as_str(), item.value.as_str()), written);
        assert_eq!(
            codes(&done.diagnostics),
            vec!["kicad.lib.placeholder-replaced"; told]
        );
    }
}

/// KT-WSYM-1.3
#[test]
fn what_is_before_a_colon_is_told() {
    let mut symbol = mosfet();
    symbol.pins.clear();
    symbol.other_units.clear();
    symbol.lib_id = "LM7805:TO220:A".into();
    let done = put_symbol(None, &symbol, false).unwrap();
    assert_eq!(done.item.lib_id, "TO220:A");
    assert_eq!(codes(&done.diagnostics), ["kicad.lib.name-changed"]);
    assert_eq!(done.diagnostics[0].items, ["LM7805"]);

    // A file that has such a name keeps it.
    let library = "(kicad_symbol_lib (version 20241209)\n\t(symbol \"A:B\" (property \"Value\" \"1\" (at 0 0 0)))\n)\n";
    let mut own = read_symbol(library, "A:B").unwrap().item;
    assert_eq!(update_symbol(library, "A:B", &own).unwrap().text, library);
    own.value = "2".into();
    let changed = update_symbol(library, "A:B", &own).unwrap();
    assert_eq!(changed.item.lib_id, "A:B");
    assert_eq!(changed.item.value, "2");
    let replaced = put_symbol(Some(library), &own, true).unwrap();
    assert_eq!(symbol_names(&replaced.text).unwrap(), ["A:B"]);
}

/// KT-LIMIT-2.2: what connects weighs more than looks.
#[test]
fn losses_of_a_symbol_differ_in_code_and_severity() {
    let mut symbol = mosfet();
    symbol.other_units.clear();
    symbol.pins = vec![pin("1", "A", &[], 0.0), pin("2", "B", &[], 2.54)];
    for p in &mut symbol.pins {
        p.color = Some(Color::rgb(1, 2, 3));
    }
    symbol.pins[0].hidden_net = Some("GND".into());
    let told = write::symbol(&symbol, SYMBOL_VERSION).diagnostics;
    let found: Vec<_> = told
        .iter()
        .map(|d| (d.code.as_str(), d.severity, d.count))
        .collect();
    assert_eq!(
        found,
        [
            ("kicad.lib.copper-not-written", Severity::Warning, None),
            ("kicad.lib.look-not-written", Severity::Info, Some(2)),
        ]
    );
}

/// KT-WSYM-1.6
#[test]
fn many_symbols_go_into_a_library_at_once() {
    let symbols: Vec<SchSymbol> = (0..20)
        .map(|i| SchSymbol {
            lib_id: format!("S{i}"),
            ..mosfet()
        })
        .collect();
    let mut one_by_one: Option<String> = None;
    for symbol in &symbols {
        let done = put_symbol(one_by_one.as_deref(), symbol, false).unwrap();
        one_by_one = Some(done.text);
    }
    let done = put_symbols(None, &symbols, false).unwrap();
    assert_eq!(Some(&done.text), one_by_one.as_ref());
    assert_eq!(done.item.len(), 20);
    assert_eq!(done.item[7].lib_id, "S7");
    assert_eq!(done.diagnostics[0].items[0], "S0");

    // Some are there and some are new.
    let mut mixed = symbols[18..].to_vec();
    mixed[0].value = "new".into();
    mixed.push(SchSymbol {
        lib_id: "S20".into(),
        ..mosfet()
    });
    let taken = put_symbols(Some(&done.text), &mixed, false);
    assert_eq!(taken, Err(LibraryError::Exists("S18".into())));
    let more = put_symbols(Some(&done.text), &mixed, true).unwrap();
    assert_eq!(symbol_names(&more.text).unwrap().len(), 21);
    assert_eq!(read_symbol(&more.text, "S18").unwrap().item.value, "new");
    let twice = [symbols[0].clone(), symbols[0].clone()];
    assert_eq!(
        put_symbols(None, &twice, true),
        Err(LibraryError::Exists("S0".into()))
    );
}

/// KT-WSYM-1.1
#[test]
fn a_library_is_for_the_version_of_an_empty_one() {
    let empty = "(kicad_symbol_lib (version 20231120) (generator \"part server\"))\n";
    let done = put_symbols(Some(empty), &[mosfet()], false).unwrap();
    assert!(
        done.text
            .starts_with("(kicad_symbol_lib (version 20231120) (generator \"part server\")")
    );
    assert_eq!(done.item[0].pins.len(), 3);
}
