//! Exercise a KiCad round trip without writing to the source project.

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
    let temp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(temp).unwrap();
    let scratch = temp.join(format!("roundtrip-{}.tmp", std::process::id()));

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
