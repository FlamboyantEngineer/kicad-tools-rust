//! Embedded Zstandard frames that ask for far more than they state.

use std::fmt::Write as _;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::Design;
use ecad_model::board::ModelSource;
use kicad_tools::read_footprint;

/// A footprint with one model for each frame, named `0.step`, `1.step` and so on.
fn load(frames: &[Vec<u8>]) -> Design {
    let mut text = String::from("(footprint \"A\" ");
    for i in 0..frames.len() {
        let _ = write!(text, "(model \"kicad-embed://{i}.step\")");
    }
    text += "(embedded_files ";
    for (i, frame) in frames.iter().enumerate() {
        let data = STANDARD.encode(frame);
        let _ = write!(
            text,
            "(file (name \"{i}.step\") (type model) (data |{data}|))"
        );
    }
    text += "))";
    read_footprint("t.kicad_mod", &text).unwrap()
}

/// Which models were found in the store.
fn found(design: &Design) -> Vec<bool> {
    design.footprints[0].components[0]
        .models
        .iter()
        .map(|m| matches!(m.source, ModelSource::Embedded { .. }))
        .collect()
}

/// States 8 bytes, and holds a raw block of 8 bytes and one block of `n` matches of 65,539 bytes.
#[cfg(target_os = "linux")]
fn block_bomb(n: usize) -> Vec<u8> {
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 8];
    frame.extend([8 << 3, 0, 0]);
    frame.extend(b"ISO-1030");
    let mut block = vec![0u8]; // no literals
    block.extend([(n >> 8) as u8 + 128, n as u8]);
    // One code for all sequences: no literals, the last offset, match length code 52.
    block.extend([0x54, 0, 0, 52]);
    block.extend(std::iter::repeat_n(0, 2 * n));
    block.push(1);
    let header = (block.len() << 3) | (2 << 1) | 1;
    frame.extend(&header.to_le_bytes()[..3]);
    frame.extend(block);
    frame
}

/// The most memory this process has used, in kB.
#[cfg(target_os = "linux")]
fn peak_memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// KC8-1, KT-EMBED-1.4.
#[cfg(target_os = "linux")]
#[test]
fn a_block_cannot_expand_past_the_limit_of_the_format() {
    let frame = block_bomb(4000);
    assert!(frame.len() < 10_000, "{}", frame.len());
    let before = peak_memory();
    let design = load(&[frame]);
    let used = peak_memory() - before;
    assert!(used < 64 * 1024, "{used} kB for a frame of 8 bytes");
    assert_eq!(found(&design), [false]);
    assert_eq!(design.diagnostics.len(), 1, "{:?}", design.diagnostics);
    assert_eq!(design.diagnostics[0].code, "kicad.pcb.embedded-model");
}

/// KC8-2, KT-EMBED-1.4: decoding a damaged file costs as much as a good one.
#[test]
fn damaged_files_count_against_the_total() {
    // States 32 MiB and ends after its first block of 5 bytes.
    let mut damaged = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    damaged.extend((32u32 << 20).to_le_bytes());
    damaged.extend([(5 << 3) | 1, 0, 0]);
    damaged.extend(b"solid");
    let mut good = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 5];
    good.extend([(5 << 3) | 1, 0, 0]);
    good.extend(b"solid");

    let mut files = vec![damaged.clone(); 3];
    files.push(good.clone());
    assert_eq!(found(&load(&files)), [false, false, false, true]);

    let mut files = vec![damaged; 4];
    files.push(good);
    let design = load(&files);
    assert_eq!(found(&design), [false; 5]);
    assert_eq!(design.diagnostics.len(), 5, "{:?}", design.diagnostics);
}
