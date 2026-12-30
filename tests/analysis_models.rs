//! KT-EMBED-3: a detailed model for analysis beside the one that KiCad shows.

use ecad_model::board::{Board, Component, Model3d, ModelFormat, ModelSet, ModelSource};
use ecad_model::geometry::{Point3, mm};
use kicad_tools::library::update_footprint;
use kicad_tools::write::{FootprintOptions, OLDEST_FOOTPRINT_VERSION, footprint};
use kicad_tools::{read_board, read_footprint};

/// STEP text of whole 16-byte blocks, which is stored without padding.
fn step(name: &str, what: &str) -> Model3d {
    let text = format!("{:<63}\n", format!("ISO-10303-21; {what}"));
    Model3d {
        source: ModelSource::Embedded {
            name: name.into(),
            data: text.into_bytes().into(),
        },
        ..Model3d::from_path("part.step")
    }
}

fn part(models: Vec<Model3d>, analysis_models: Vec<Model3d>) -> Board {
    Board {
        components: vec![Component {
            footprint: "PART".into(),
            models,
            analysis_models,
            ..Component::default()
        }],
        ..Board::default()
    }
}

fn embedding() -> FootprintOptions {
    FootprintOptions {
        embed_models: true,
        ..FootprintOptions::default()
    }
}

fn read(text: &str) -> Component {
    let mut read = read_footprint("part.kicad_mod", text).unwrap();
    assert!(read.diagnostics.is_empty(), "{:?}", read.diagnostics);
    read.footprints.remove(0).components.remove(0)
}

/// The names of the stored files of `models`; a model without its data counts as its path.
fn names(models: &[Model3d]) -> Vec<&str> {
    models
        .iter()
        .map(|m| match &m.source {
            ModelSource::Embedded { name, .. } => name.as_str(),
            ModelSource::Path { path } => path.as_str(),
            ModelSource::Extruded { .. } => "extruded",
        })
        .collect()
}

/// KT-EMBED-3.1, 3.4: both are stored, only the simplified one is a model of the footprint, and
/// both come back.
#[test]
fn both_models_are_stored_and_only_one_is_attached() {
    let shown = step("SOIC-8.step", "simple");
    let detailed = step("SOIC-8.analysis.step", "detailed");
    let board = part(vec![shown.clone()], vec![detailed.clone()]);
    let written = footprint(&board, &embedding()).unwrap();
    assert_eq!(written.diagnostics, []);
    let text = written.text;
    assert_eq!(text.matches("(model \"").count(), 1, "{text}");
    assert!(text.contains("(model \"kicad-embed://SOIC-8.step\""));
    assert_eq!(text.matches("(type model)").count(), 2);
    assert!(!text.contains("Analysis model placement"));
    let back = read(&text);
    assert_eq!(back.models, [shown]);
    assert_eq!(back.analysis_models, [detailed]);
    assert_eq!(
        names(back.models_of(ModelSet::Analysis)),
        ["SOIC-8.analysis.step"]
    );

    // The detailed one is stored even when the other is a file of its own.
    let options = FootprintOptions {
        model_paths: vec!["${KIPRJMOD}/SOIC-8.step".into()],
        embed_models: false,
        ..FootprintOptions::default()
    };
    let back = read(&footprint(&board, &options).unwrap().text);
    assert_eq!(names(&back.models), ["${KIPRJMOD}/SOIC-8.step"]);
    assert_eq!(names(&back.analysis_models), ["SOIC-8.analysis.step"]);
}

/// KT-EMBED-3.4 and 2.4: a detailed model gets a name that tells what it is.
#[test]
fn a_detailed_model_of_any_name_is_found_again() {
    let shown = step("A.step", "simple");
    let detailed = vec![
        step("A.step", "one"),
        step("A.step", "two"),
        step("B.ANALYSIS.stp", "three"),
        step("C", "four"),
    ];
    let back = read(
        &footprint(&part(vec![shown], detailed), &embedding())
            .unwrap()
            .text,
    );
    assert_eq!(names(&back.models), ["A.step"]);
    assert_eq!(
        names(&back.analysis_models),
        [
            "A.analysis.step",
            "A_2.analysis.step",
            "B.ANALYSIS.stp",
            "C.analysis.step"
        ]
    );
}

/// KT-EMBED-3.1: even identical bytes need separate records if one model is attached.
#[test]
fn an_attached_file_cannot_hide_a_detailed_model() {
    let shared = step("A.analysis.step", "same");
    let board = part(vec![shared.clone()], vec![shared]);
    let written = footprint(&board, &embedding()).unwrap();
    assert_eq!(written.diagnostics, []);
    let back = read(&written.text);
    assert_eq!(back.models, board.components[0].models);
    assert_eq!(back.analysis_models, [step("A_2.analysis.step", "same")]);
}

/// KT-EMBED-3.4, 3.5: omitted entries cannot supply a default for the saved ones.
#[test]
fn only_stored_models_determine_the_placement() {
    let mut shown = step("A.step", "omitted");
    shown.rotation = [0.0, -90.0, 0.0];
    let detailed = Model3d {
        rotation: shown.rotation,
        ..step("A.analysis.step", "detailed")
    };
    let options = FootprintOptions {
        embed_models: false,
        ..embedding()
    };
    let mut board = part(vec![shown], vec![detailed.clone()]);
    let written = footprint(&board, &options).unwrap();
    assert_eq!(written.diagnostics.len(), 1);
    let back = read(&written.text);
    assert_eq!(back.models, Vec::<Model3d>::new());
    assert_eq!(back.analysis_models, board.components[0].analysis_models);

    let older = FootprintOptions {
        version: OLDEST_FOOTPRINT_VERSION,
        ..embedding()
    };
    let written = footprint(&board, &older).unwrap();
    assert!(!written.text.contains("Analysis model placement"));
    assert!(!written.text.contains("(embedded_files"));

    let kept = Model3d::from_path("B.step");
    board.components[0].models.push(kept.clone());
    board.components[0]
        .analysis_models
        .insert(0, Model3d::from_path("missing.step"));
    let written = footprint(&board, &options).unwrap();
    assert_eq!(written.diagnostics.len(), 2);
    let back = read(&written.text);
    assert_eq!(back.models, [kept]);
    assert_eq!(back.analysis_models, [detailed]);
}

/// KT-EMBED-3.3: an in-place patch preserves the link to a hidden display model.
#[test]
fn a_hidden_link_still_supplies_the_default_during_an_update() {
    let mut shown = step("A.step", "simple");
    shown.visible = false;
    shown.rotation[2] = 90.0;
    let mut detailed = step("A.analysis.step", "detailed");
    detailed.rotation[2] = 45.0;
    let text = footprint(&part(vec![shown], vec![detailed]), &embedding())
        .unwrap()
        .text;
    let mut board = read_footprint("part.kicad_mod", &text).unwrap();
    let board = &mut board.footprints[0];
    board.components[0].analysis_models[0].rotation = [0.0; 3];
    let changed = update_footprint(&text, board).unwrap();
    let back = read(&changed.text);
    assert_eq!(back.models, board.components[0].models);
    assert_eq!(back.analysis_models, board.components[0].analysis_models);
}

/// KT-EMBED-3.3: a bad final field invalidates the placement for the whole part.
#[test]
fn invalid_placement_preserves_the_inherited_transform() {
    let mut shown = step("A.step", "simple");
    shown.offset.x = mm(5.0);
    let mut board = part(
        vec![shown],
        vec![
            step("A.analysis.step", "one"),
            step("B.analysis.step", "two"),
        ],
    );
    let text = footprint(&board, &embedding()).unwrap().text;
    let text = text.replace(
        "offset 0 0 0 rotate 0 0 0 scale 1 1 1",
        "offset 7 8 9 rotate 90 0 0 scale 1 bad 1",
    );
    let read = read_footprint("part.kicad_mod", &text).unwrap();
    let codes: Vec<_> = read.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["kicad.pcb.embedded-model"]);
    for model in &mut board.components[0].analysis_models {
        model.offset.x = mm(5.0);
    }
    assert_eq!(
        read.footprints[0].components[0].analysis_models,
        board.components[0].analysis_models
    );
}

/// KT-EMBED-3.3: the detailed model is where the simplified one is, or where the property says.
#[test]
fn a_detailed_model_keeps_its_place() {
    let moved = |mut model: Model3d, x: f64, turn: f64| {
        model.offset = Point3 {
            x: mm(x),
            y: mm(-0.25),
            z: mm(0.1),
        };
        model.rotation = [-90.0, 0.0, turn];
        model.scale = [1.0, 1.0, 2.5];
        model
    };
    let shown = moved(step("A.step", "simple"), 1.0, 0.0);
    let same = moved(step("A.analysis.step", "detailed"), 1.0, 0.0);
    let other = moved(step("A.analysis.step", "detailed"), 3.0, 45.0);
    for (models, detailed, property) in [
        (vec![shown.clone()], same.clone(), None),
        (
            vec![shown],
            other.clone(),
            Some("offset 3 -0.25 0.1 rotate 90 0 -45 scale 1 1 2.5"),
        ),
        (vec![], step("A.analysis.step", "detailed"), None),
        (
            vec![],
            other,
            Some("offset 3 -0.25 0.1 rotate 90 0 -45 scale 1 1 2.5"),
        ),
    ] {
        let board = part(models, vec![detailed]);
        let text = footprint(&board, &embedding()).unwrap().text;
        let back = read(&text);
        assert_eq!(back.models, board.components[0].models);
        assert_eq!(back.analysis_models, board.components[0].analysis_models);
        let placement = back.properties.get("Analysis model placement");
        assert_eq!(placement.map(String::as_str), property);
        // What was read is written the same way again, and after a move back without the property.
        let mut read = read_footprint("part.kicad_mod", &text).unwrap();
        assert_eq!(
            footprint(&read.footprints[0], &embedding()).unwrap().text,
            text
        );
        let part = &mut read.footprints[0].components[0];
        part.models.clear();
        part.analysis_models = vec![step("A.analysis.step", "detailed")];
        let text = footprint(&read.footprints[0], &embedding()).unwrap().text;
        assert!(!text.contains("offset 3"), "{text}");
        let back = crate::read(&text);
        assert_eq!(back.analysis_models[0].offset, Point3::default());
    }

    // A part of the placement alone, and a text that says nothing.
    let text = |placement: &str| {
        let board = part(vec![], vec![same.clone()]);
        let text = footprint(&board, &embedding()).unwrap().text;
        text.replace("offset 1 -0.25 0.1 rotate 90 0 0 scale 1 1 2.5", placement)
    };
    let back = &read(&text("rotate 0 0 90")).analysis_models[0];
    assert_eq!(back.offset, Point3::default());
    assert!((back.rotation[2] + 90.0).abs() < 1e-9);
    for bad in [
        "beside it",
        "offset 1 2",
        "offset 1 2 x",
        "offset 1 2 inf",
        "at 1 2 3",
        "offset 3 4 5 rotate 1 2 nan",
        "scale 2 2 2 typo 1 2 3",
    ] {
        let read = read_footprint("part.kicad_mod", &text(bad)).unwrap();
        let codes: Vec<_> = read.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(codes, ["kicad.pcb.embedded-model"], "{bad}");
        let models = &read.footprints[0].components[0].analysis_models;
        assert_eq!(models, &[step("A.analysis.step", "detailed")], "{bad}");
    }
}

/// KT-EMBED-3.2: KiCad moves the data to the store of the board and leaves the names in the
/// footprints. A file that a footprint shows is not one for analysis.
#[test]
fn a_board_gives_each_footprint_its_detailed_model() {
    let board = part(
        vec![step("A.step", "simple")],
        vec![step("A.analysis.step", "detailed")],
    );
    let text = footprint(&board, &embedding()).unwrap().text;
    let store = &text[text.find("(embedded_files").unwrap()..text.rfind(')').unwrap()];
    let names_only = r#"(embedded_files (file (name "A.analysis.step") (type model) (checksum "0"))
        (file (name "A.step") (type model) (checksum "0"))
        (file (name "notes.analysis.txt") (type model)) (file (name "f.analysis.step") (type other)))"#;
    let text = format!(
        r#"(kicad_pcb
        (footprint "A" (layer "F.Cu") {names_only} (model "kicad-embed://A.step" (offset (xyz 1 0 0))))
        (footprint "B" (layer "F.Cu") {names_only} (model "kicad-embed://A.analysis.step" (hide yes)))
        (footprint "C" (layer "F.Cu") (model "kicad-embed://A.step"))
        {store})"#
    );
    let read = read_board("a.kicad_pcb", &text).unwrap();
    assert!(read.diagnostics.is_empty(), "{:?}", read.diagnostics);
    let [a, b, c] = &read.board.unwrap().components[..] else {
        panic!("three parts expected");
    };
    assert_eq!(names(&a.analysis_models), ["A.analysis.step"]);
    assert_eq!(a.analysis_models[0].offset.x, mm(1.0));
    assert_eq!(
        (names(&a.models), a.models[0].format),
        (vec!["A.step"], ModelFormat::Step)
    );
    assert_eq!(names(&b.analysis_models), [""; 0]);
    assert_eq!(names(&c.analysis_models), [""; 0]);
}

/// KT-EMBED-3.5 and KT-LIB: the detailed model of a library file can be added, kept and removed.
#[test]
fn a_library_footprint_gets_and_loses_a_detailed_model() {
    let plain = footprint(&part(vec![step("A.step", "simple")], vec![]), &embedding())
        .unwrap()
        .text;
    let edited = |text: &str, change: &dyn Fn(&mut Component)| {
        let mut board = read_footprint("part.kicad_mod", text).unwrap();
        change(&mut board.footprints[0].components[0]);
        update_footprint(text, &board.footprints[0]).map(|c| c.text)
    };
    let detailed = Model3d {
        offset: Point3 {
            x: mm(2.0),
            ..Point3::default()
        },
        ..step("own.analysis.step", "detailed")
    };
    let with = edited(&plain, &|c| c.analysis_models = vec![detailed.clone()]).unwrap();
    assert_eq!(read(&with).analysis_models, [detailed]);
    assert_eq!(edited(&with, &|_| {}).unwrap(), with);
    let described = edited(&with, &|c| {
        c.properties.insert("description".into(), "new".into());
    });
    assert_eq!(
        read(&described.unwrap()).analysis_models,
        read(&with).analysis_models
    );
    let without = edited(&with, &|c| c.analysis_models.clear()).unwrap();
    assert_eq!(read(&without).analysis_models, []);
    assert_eq!(names(&read(&without).models), ["A.step"]);

    let mut empty = step("A.analysis.step", "");
    empty.source = ModelSource::Embedded {
        name: "A.analysis.step".into(),
        data: Vec::new().into(),
    };
    let written = footprint(&part(vec![], vec![empty]), &embedding()).unwrap();
    let [told] = written.diagnostics.as_slice() else {
        panic!("{:?}", written.diagnostics);
    };
    assert_eq!(told.code, "kicad.lib.model-not-written");
    assert_eq!(told.items, ["A.analysis.step"]);
}
