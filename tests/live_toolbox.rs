//! What a program gets from a [`Toolbox`] besides its tools, against a stand-in for KiCad.
#![cfg(all(feature = "live-tools", unix))]
#[path = "round8_live_tools_lib/util.rs"]
mod util;

use std::path::{Path, PathBuf};
use std::time::Duration;

use kicad_tools::live::tools::PictureFormat;
use kicad_tools::live::tools::Toolbox;
use kicad_tools::live::{Client, Options};
use util::*;

const SVG: &str = "<?xml version=\"1.0\"?>\n<svg width=\"297mm\" height=\"210mm\" viewBox=\"0 0 297 210\"><g/></svg>";

/// The folders for pictures that this program has.
fn folders() -> Vec<PathBuf> {
    let name = format!("kicad-tools-{}-", std::process::id());
    let all = std::env::temp_dir().read_dir().unwrap().flatten();
    let all = all.filter(|e| e.file_name().to_string_lossy().starts_with(&name));
    all.map(|e| e.path()).collect()
}

/// A KiCad with a window that also draws.
fn drawing(case: &Case) -> Toolbox {
    let (socket, world) = (case.root.join("draws"), case.world.clone());
    let at = socket.clone();
    std::thread::spawn(move || {
        listen(&at, move |c| {
            if !c.kind().starts_with("RunBoardJob") {
                return answer(&world.lock().unwrap(), c);
            }
            let file = c.text("job_settings.output_path");
            std::fs::write(file, if file.ends_with("png") { "PNG" } else { SVG }).unwrap();
            Ok(m("common.types.RunJobResponse")
                .with("status", "JS_SUCCESS")
                .with_all("output_path", [file]))
        });
    });
    let options = Options {
        timeout: Duration::from_secs(20),
        ..Options::default()
    };
    let mut client = Client::open(&socket, options.clone());
    for _ in 0..200 {
        if client.is_ok() {
            break;
        }
        // anti-slop: allow(sleep-in-test) -- tries again, 200 times at most
        std::thread::sleep(Duration::from_millis(20));
        client = Client::open(&socket, options.clone());
    }
    Toolbox::new(vec![client.unwrap()])
}

/// KT-TOOLS-8.8
#[test]
fn a_captured_picture_leaves_no_file() {
    let case = Case::new("capture");
    let kicad = drawing(&case);
    let args = json!({"document": "pcb", "region": [10, 20, 30, 40], "layers": ["F.Cu"]});
    let picture = kicad.capture(&args).unwrap();
    assert_eq!(picture.format, PictureFormat::Svg);
    assert_eq!(picture.about, json!({"region": [10.0, 20.0, 30.0, 40.0]}));
    let text = String::from_utf8(picture.bytes.clone()).unwrap();
    assert!(
        text.contains(r#"width="20mm" height="20mm" viewBox="10 20 20 20">"#),
        "{text}"
    );
    let white = String::from_utf8(picture.with_background("#fff").bytes).unwrap();
    let (before, after) = white.split_once(r##"fill="#fff"/>"##).unwrap();
    assert!(
        before.contains("20 20\"><rect ") && after == "<g/></svg>",
        "{white}"
    );

    let view = kicad
        .capture(&json!({"document": "pcb", "view": "3d"}))
        .unwrap();
    assert_eq!(
        (view.format, &view.bytes[..]),
        (PictureFormat::Png, &b"PNG"[..])
    );
    assert_eq!(view.with_background("#fff").bytes, b"PNG");

    assert!(kicad.capture(&json!({"view": "4d"})).is_err());
    assert_eq!(folders(), Vec::<PathBuf>::new());

    // The tool leaves the file for the agent.
    let kept = kicad.call("capture_image", &args).unwrap();
    let file = Path::new(kept["image"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(file).unwrap(), text);
    std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
}

/// KT-TOOLS-1.10
#[test]
fn a_toolbox_hands_out_what_its_tools_work_on() {
    let case = Case::new("parts");
    let board = case.kicad.board().unwrap();
    assert_eq!(board.path().unwrap(), case.at("a.kicad_pcb"));
    assert_eq!(case.kicad.clients()[0].socket(), board.client().socket());
    assert!(case.kicad.schematic().is_err());
}
