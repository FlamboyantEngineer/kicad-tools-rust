//! Exercise a KiCad round trip without writing to the source project.

mod fixture;
mod scratch;

use std::fs;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Write};
use std::path::Path;

use kicad_tools::{
    read_board,
    sexpr::{self, Node},
};

fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = DefaultHasher::new();
    hash.write(bytes);
    hash.finish()
}

#[test]
fn changed_owner_keeps_the_project() {
    let job = scratch::Project::new("comparison");
    let marker = job.join(".owner");
    fs::write(&marker, b"other owner").unwrap();
    drop(job);
    assert_eq!(fs::read(&marker).unwrap(), b"other owner");
    fs::remove_file(&marker).unwrap();
    fs::remove_dir(marker.parent().unwrap()).unwrap();
}

#[test]
fn failed_project_setup_removes_only_its_own_files() {
    let kept = scratch::Project::new("comparison");
    let board = kept.join("p.kicad_pcb");
    fs::write(&board, b"original").unwrap();
    let copy;
    {
        let job = scratch::Project::new("comparison");
        copy = job.join("roundtrip.tmp");
        fs::copy(&board, &copy).unwrap();
        assert_eq!(
            reload(&copy, b"replacement", false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&copy).unwrap(), b"original");
    }
    assert!(!copy.parent().unwrap().exists());
    assert_eq!(fs::read(board).unwrap(), b"original");
}

// The reader has no exporter. Serialize the parsed test tree in a compact form
// and check both the S-expression and the imported board after reloading it.
fn encode(node: &Node<'_>, out: &mut String) {
    match node {
        Node::List(items) => {
            out.push('(');
            for item in items {
                encode(item, out);
                out.push(' ');
            }
            out.push(')');
        }
        Node::Atom(atom) => out.push_str(atom),
        Node::Str(value) => {
            out.push('"');
            for c in value.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\r' => out.push_str("\\r"),
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    _ => out.push(c),
                }
            }
            out.push('"');
        }
    }
}

// The scratch file belongs only to this invocation. A failed write or read must
// close the handle and remove the copy before the next comparison.
fn reload(file: &Path, text: &[u8], interrupted: bool) -> io::Result<String> {
    let mut output = fs::File::create_new(file)?;
    let result = (|| {
        let (start, rest) = text.split_at(text.len() / 2);
        output.write_all(start)?;
        if interrupted {
            return Err(io::ErrorKind::Interrupted.into());
        }
        output.write_all(rest)?;
        drop(output);
        fs::read_to_string(file)
    })();
    fs::remove_file(file)?;
    result
}

#[test]
fn interrupted_comparison_then_board_round_trip() {
    const SOURCE: &str = "tests/samples/connector-demo.kicad_pcb";
    let text = fs::read_to_string(SOURCE).unwrap();
    let before = checksum(text.as_bytes());
    let tree = sexpr::parse(&text).unwrap();
    let mut compact = String::new();
    encode(&tree, &mut compact);
    let temp = fixture::Fixture::new();
    let scratch = temp.join("roundtrip.tmp");

    let error = reload(&scratch, compact.as_bytes(), true).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert!(!scratch.try_exists().unwrap());
    let round_trip = reload(&scratch, compact.as_bytes(), false).unwrap();
    assert!(!scratch.try_exists().unwrap());
    assert_eq!(sexpr::parse(&round_trip).unwrap(), tree);
    assert_eq!(
        read_board(SOURCE, &text).unwrap(),
        read_board(SOURCE, &round_trip).unwrap()
    );
    let after = fs::read(SOURCE).unwrap();
    assert_eq!(checksum(&after), before);
    assert_eq!(after, text.as_bytes());
}

#[test]
fn hostile_numbers_comments_and_nesting_do_not_panic() {
    // Out-of-range coordinates are clamped like KiCad's board units; non-finite ones are
    // not numbers.
    let board = read_board(
        "huge.kicad_pcb",
        r#"(kicad_pcb (gr_line (start 0 1e30) (end -1e300 0) (layer "F.SilkS") (width 0.1))
          (footprint "F" (at 1e30 -1e30 nan) (pad "1" smd rect (at 1e30 1e30 inf) (size 1e30 1) (layers "F.Cu")))
          (segment (start nan 0) (end 1 inf) (width nan) (layer "F.Cu")))"#,
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(board.graphics.len(), 1);
    assert!(board.components[0].rotation.is_finite());
    assert!(board.pads[0].rotation.is_finite());
    assert_eq!(board.tracks[0].width, 0);
    // KC3/KC5 (round 3): a huge footprint scale or paste ratio and an `In255.Cu` layer are
    // clamped or refused, not overflowed.
    let board = read_board(
        "scaled.kicad_pcb",
        r#"(kicad_pcb (version 20261031) (layers (0 "F.Cu" signal) (2 "B.Cu" signal))
          (footprint "T:X" (layer "F.Cu") (transform (translate 20 30) (scale 1e300 1))
            (pad "1" smd rect (at 2 0) (size 1 2) (layers "F.Cu" "F.Paste")
              (solder_paste_margin 0.1) (solder_paste_margin_ratio 1e300)))
          (footprint "T:Y" (layer "F.Cu") (transform (translate 2000 -2000) (scale 1e3 1e3))
            (pad "1" smd rect (at -2000 2000) (size 2000 2000) (layers "F.Cu")))
          (gr_line (start 0 0) (end 1 0) (stroke (width 0.1)) (layer "In255.Cu")))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let limit = 2_147_483_637_000;
    for pad in &board.pads {
        assert!(
            pad.position.x.abs() <= limit && pad.position.y.abs() <= limit,
            "{pad:?}"
        );
        assert!(
            pad.size.width <= limit && pad.size.height <= limit,
            "{pad:?}"
        );
    }
    assert_eq!(board.pads[0].position.x, 20_000_000 + 2_000_000 * 1000);
    assert_eq!(board.pads[0].paste_margin_ratio, Some(1.0));
    assert!(board.graphics.is_empty(), "{:?}", board.graphics);
    // A footprint file with leading comment lines reads, also through `read_any`.
    let text = "# generated by a script\n# second line\n(footprint \"X\" (layer \"F.Cu\"))";
    assert!(kicad_tools::read_footprint("x.kicad_mod", text).is_ok());
    assert!(kicad_tools::read_any("x.kicad_mod", text).is_ok());
    // Nesting far beyond any real file is an error, not a stack overflow.
    let deep = format!("(kicad_pcb {})", "(".repeat(200_000));
    assert!(read_board("deep.kicad_pcb", &deep).is_err());
}
