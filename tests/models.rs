//! Synthetic KiCad embedded files and model geometry.
use std::fmt::Write;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::board::{ModelFormat, ModelSource};
use ecad_model::geometry::{Point3, mm};
use kicad_tools::{read_board, read_footprint};

// A single raw block in a single-segment zstd frame.
fn frame(bytes: &[u8]) -> Vec<u8> {
    let mut data = vec![
        0x28,
        0xb5,
        0x2f,
        0xfd,
        0x20,
        u8::try_from(bytes.len()).unwrap(),
    ];
    data.extend_from_slice(&((u32::try_from(bytes.len()).unwrap() << 3) | 1).to_le_bytes()[..3]);
    data.extend_from_slice(bytes);
    data
}

#[test]
fn board_store_precedes_footprint_records_and_keeps_bottom_model_values_as_written() {
    let source = STANDARD.encode(frame(b"ISO-10303-21;"));
    let (a, b) = source.split_at(7);
    let board = read_board("test.kicad_pcb",&format!(r#"(kicad_pcb
        (footprint "A" (layer "F.Cu")
          (embedded_files (file (name "case.step") (type model)))
          (model "kicad-embed://case.step"))
        (footprint "B" (layer "B.Cu")
          (model "kicad-embed://case.step" (offset (xyz 1 2 3)) (scale (xyz 2 1 1)) (rotate (xyz 0 0 30)))
          (embedded_files (file (name "case.step") (type model) (data "bad"))))
        (embedded_files (file (name "case.step") (type model)
            (data |{a}
             {b}|))))"#)).unwrap().board.unwrap();
    for c in &board.components {
        let m = &c.models[0];
        assert_eq!(m.format, ModelFormat::Step);
        assert_eq!(
            m.source,
            ModelSource::Embedded {
                name: "case.step".into(),
                data: b"ISO-10303-21;".as_slice().into()
            }
        );
    }
    // The bottom frame flips the footprint about its own X axis (CONTRACT D1), so the file's
    // offset and rotation need no compensation: they are stored as written (KiCad's positive
    // angles turn clockwise, hence the sign).
    let back = &board.components[1].models[0];
    assert_eq!(
        back.offset,
        Point3 {
            x: mm(1.0),
            y: mm(2.0),
            z: mm(3.0)
        }
    );
    assert!((back.rotation[2] + 30.0).abs() < 1e-9);
    assert!((back.scale[0] - 2.0).abs() < 1e-9);
}

fn footprint_model(bytes: &[u8]) -> ModelSource {
    let source = STANDARD.encode(bytes);
    let doc = read_footprint(
        "test.kicad_mod",
        &format!(
            r#"(footprint "A"
      (model "kicad-embed://part.stp")
      (embedded_files (file (name "part.stp") (type model) (data "{source}"))))"#
        ),
    )
    .unwrap();
    doc.footprints[0].components[0].models[0].source.clone()
}

#[test]
fn model_opacity_stays_within_the_board_contract() {
    let doc = read_footprint(
        "opacity.kicad_mod",
        r#"(footprint "A"
        (model "front.step" (opacity 1.5))
        (model "back.step" (opacity -0.4))
        (model "cap.step" (opacity 0.6)))"#,
    )
    .unwrap();
    let opacity: Vec<_> = doc.footprints[0].components[0]
        .models
        .iter()
        .map(|m| m.opacity)
        .collect();
    assert_eq!(opacity, [1.0, 0.0, 0.6]);
}

#[test]
fn embedded_models_respect_their_footprint_scope_and_share_library_defaults() {
    let record = |data: &[u8]| {
        let encoded = STANDARD.encode(frame(data));
        format!(r#"(embedded_files (file (name "part.step") (type model) (data "{encoded}")))"#)
    };
    let footprints = format!(
        r#"
        (footprint "A" (model "kicad-embed://part.step") {})
        (footprint "B" (model "kicad-embed://part.step") {})
        (footprint "C" (model "kicad-embed://part.step"))
        (footprint "D" (model "kicad-embed://part.step"))"#,
        record(b"one"),
        record(b"two")
    );
    let board = read_board("scope.kicad_pcb", &format!("(kicad_pcb {footprints})"))
        .unwrap()
        .board
        .unwrap();
    let source = format!("(kicad_footprint_lib {footprints} {})", record(b"shared"));
    let library = kicad_tools::read_footprints("scope.kicad_mod", &source).unwrap();
    let payload = |source: &ModelSource| match source {
        ModelSource::Embedded { data, .. } => std::sync::Arc::clone(data),
        _ => panic!("embedded payload missing"),
    };
    let library_data = |i: usize| payload(&library.footprints[i].components[0].models[0].source);
    for (i, expected) in [b"one", b"two"].iter().enumerate() {
        assert_eq!(&*payload(&board.components[i].models[0].source), *expected);
        assert_eq!(&*library_data(i), *expected);
    }
    assert!(matches!(
        board.components[2].models[0].source,
        ModelSource::Path { .. }
    ));
    assert_eq!(&*library_data(2), b"shared");
    assert!(std::sync::Arc::ptr_eq(&library_data(2), &library_data(3)));

    // KT-EMBED-4.1: one name with three payloads, the last used twice.
    let unpacked = kicad_tools::models::unpack_models(&source, "/t").unwrap();
    assert_eq!(unpacked.models.len(), 3);
    for (i, model) in unpacked.models.iter().enumerate() {
        assert_eq!(model.data, library_data(i));
        assert_eq!(model.path, format!("/t/model-{i}.step"));
    }
    let paths = [0, 1, 2, 2].map(|i| format!("/t/model-{i}.step"));
    let mut expected = source;
    for path in paths {
        expected = expected.replacen("kicad-embed://part.step", &path, 1);
    }
    assert_eq!(unpacked.text, expected);
}

#[test]
fn reads_footprint_store_and_keeps_damaged_records_unresolved() {
    let good = frame(b"abc");
    assert_eq!(
        footprint_model(&good),
        ModelSource::Embedded {
            name: "part.stp".into(),
            data: b"abc".as_slice().into()
        }
    );
    let mut wrong_size = good.clone();
    wrong_size[5] = 9;
    for bad in [
        b"not a frame".to_vec(),
        good[..good.len() - 1].to_vec(),
        good.repeat(2),
        wrong_size,
        vec![
            0x28, 0xb5, 0x2f, 0xfd, 0xe0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ],
        vec![0x28, 0xb5, 0x2f, 0xfd, 0x40, 0xff, 0, 0, 1, 0, 0],
    ] {
        assert!(matches!(footprint_model(&bad), ModelSource::Path { .. }));
    }
}

// A single-segment zstd frame of raw blocks, for payloads larger than one block.
fn big_frame(bytes: &[u8]) -> Vec<u8> {
    let mut data = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    data.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    let blocks: Vec<&[u8]> = bytes.chunks(128 * 1024).collect();
    for (i, block) in blocks.iter().enumerate() {
        let last = u32::from(i + 1 == blocks.len());
        let header = (u32::try_from(block.len()).unwrap() << 3) | last;
        data.extend_from_slice(&header.to_le_bytes()[..3]);
        data.extend_from_slice(block);
    }
    data
}

#[test]
fn an_embedded_file_used_by_many_footprints_is_decoded_once_and_shared() {
    // 700 kB × 200 placements is more than the 128 MB total budget; one decoded copy is not.
    let payload: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    let encoded = STANDARD.encode(big_frame(&payload));
    let mut source = String::from("(kicad_pcb (version 20241229)\n");
    for i in 0..200 {
        writeln!(
            source,
            "(footprint \"F{i}\" (layer \"F.Cu\") (model \"kicad-embed://body.step\"))"
        )
        .unwrap();
    }
    write!(
        source,
        "(embedded_files (file (name \"body.step\") (type model) (data \"{encoded}\"))))"
    )
    .unwrap();
    let board = read_board("many.kicad_pcb", &source)
        .unwrap()
        .board
        .unwrap();
    let mut first: Option<std::sync::Arc<[u8]>> = None;
    for c in &board.components {
        let ModelSource::Embedded { data, .. } = &c.models[0].source else {
            panic!("{} unresolved", c.footprint);
        };
        assert_eq!(data.len(), payload.len());
        match &first {
            Some(f) => assert!(std::sync::Arc::ptr_eq(f, data)),
            None => first = Some(data.clone()),
        }
    }
    assert_eq!(&first.unwrap()[..], &payload[..]);
}

/// KT-EMBED-1.1, KT-EMBED-1.2
#[test]
fn model_metadata_follows_the_same_scope_as_its_payload() {
    use kicad_tools::{models::ModelFiles, pcb::footprint_nodes, sexpr::parse};
    let entries = r#"(footprint "A" (embedded_files
            (file (name a.step) (type model) (id a) (data payload))
            (file (name b.step) (type model) (id b) (data one))))
        (module "B" (embedded_files
            (file (name a.step) (type model) (id other) (data payload))
            (file (name b.step) (type model) (id other) (data two))))
        (footprint "C")"#;
    let header = "(embedded_files
            (file (name a.step) (type font) (data x))
            (file (name a.step) (type model))
            (file (name b.step) (type model) (id header) (data file)))";
    let board = format!("(kicad_pcb {entries} {header})");
    let root = parse(&board).unwrap();
    let files = ModelFiles::new(&root);
    let parts: Vec<_> = footprint_nodes(&root).collect();
    assert_eq!(parts.len(), 3);
    let id = |fp, name| files.get(fp, name).and_then(|file| file.value("id"));
    assert_eq!(id(parts[0], "a.step"), Some("a"));
    assert_eq!(id(parts[1], "a.step"), Some("other"));
    assert_eq!(id(parts[2], "a.step"), Some("a"));
    assert_eq!(id(parts[0], "b.step"), Some("header"));

    let board = format!("(kicad_pcb {entries})");
    let root = parse(&board).unwrap();
    let files = ModelFiles::new(&root);
    assert!(
        files
            .get(footprint_nodes(&root).last().unwrap(), "b.step")
            .is_none()
    );

    let library = format!("(kicad_footprint_lib {entries} {header})");
    let root = parse(&library).unwrap();
    let files = ModelFiles::new(&root);
    let chosen = footprint_nodes(&root).map(|fp| files.get(fp, "b.step").unwrap().value("id"));
    assert_eq!(chosen.collect::<Vec<_>>(), [Some("b"), Some("header")]);
}
