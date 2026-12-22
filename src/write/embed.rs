//! Embedded files: the `(embedded_files …)` table that carries 3D models inside a footprint.

use std::fmt::Write as _;

use base64::{Engine, engine::general_purpose::STANDARD};
use ruzstd::encoding::{CompressionLevel, compress_to_vec};

use super::quote;

/// Characters of base64 text per line, as KiCad wraps them.
const LINE: usize = 76;
/// The seed KiCad hashes embedded files with.
const SEED: u64 = 0xABBA_2345;

/// Appends the `(embedded_files …)` table holding `models` as `(name, contents)`.
pub(super) fn write_models(o: &mut String, models: &[(String, Vec<u8>)]) {
    if models.is_empty() {
        return;
    }
    o.push_str("\t(embedded_files\n");
    for (name, data) in models {
        let data = padded(name, data);
        let text = STANDARD.encode(frame(&data));
        let _ = write!(
            o,
            "\t\t(file\n\t\t\t(name {})\n\t\t\t(type model)\n\t\t\t(data |",
            quote(name)
        );
        // Base64 text is ASCII, so any byte offset is a character boundary.
        for (i, start) in (0..text.len()).step_by(LINE).enumerate() {
            if i > 0 {
                o.push_str("\n\t\t\t\t");
            }
            o.push_str(&text[start..text.len().min(start + LINE)]);
        }
        let _ = write!(
            o,
            "|\n\t\t\t)\n\t\t\t(checksum \"{}\")\n\t\t)\n",
            checksum(&data)
        );
    }
    o.push_str("\t)\n");
}

/// STEP text filled up with line ends to whole 16-byte blocks. KiCad 9 and later versions hash
/// an incomplete last block differently; with whole blocks they agree on the checksum.
fn padded<'a>(name: &str, data: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    let step = std::path::Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("step") || e.eq_ignore_ascii_case("stp"));
    if !step || data.len().is_multiple_of(16) {
        return data.into();
    }
    let mut out = data.to_vec();
    out.resize(data.len().next_multiple_of(16), b'\n');
    out.into()
}

/// One Zstandard frame that states its content size, which KiCad needs to allocate the output.
fn frame(data: &[u8]) -> Vec<u8> {
    let plain = compress_to_vec(data, CompressionLevel::Fastest);
    // The encoder writes the magic number, a descriptor without a content size and the window
    // size. Declare an eight-byte size and put it after the window size.
    let (&descriptor, window) = (&plain[4], plain[5]);
    debug_assert_eq!(
        descriptor & 0b1110_0011,
        0,
        "no size, dictionary or segment"
    );
    let mut out = Vec::with_capacity(plain.len() + 8);
    out.extend_from_slice(&plain[..4]);
    out.push(descriptor | 0b1100_0000);
    out.push(window);
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&plain[6..]);
    out
}

/// `MurmurHash3` (x64, 128 bits) of `data` with KiCad's seed, in upper-case hexadecimal.
fn checksum(data: &[u8]) -> String {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let word = |b: &[u8]| {
        let mut w = [0; 8];
        w[..b.len()].copy_from_slice(b);
        u64::from_le_bytes(w)
    };
    let mix1 = |k: u64| k.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    let mix2 = |k: u64| k.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    let (mut h1, mut h2) = (SEED, SEED);
    let (blocks, tail) = data.as_chunks::<16>();
    for b in blocks {
        h1 = (h1 ^ mix1(word(&b[..8])))
            .rotate_left(27)
            .wrapping_add(h2)
            .wrapping_mul(5)
            .wrapping_add(0x52dc_e729);
        h2 = (h2 ^ mix2(word(&b[8..])))
            .rotate_left(31)
            .wrapping_add(h1)
            .wrapping_mul(5)
            .wrapping_add(0x3849_5ab5);
    }
    let (low, high) = tail.split_at(tail.len().min(8));
    h1 ^= mix1(word(low));
    h2 ^= mix2(word(high));
    let finish = |mut k: u64| {
        k ^= k >> 33;
        k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
        k ^= k >> 33;
        k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        k ^ (k >> 33)
    };
    h1 ^= data.len() as u64;
    h2 ^= data.len() as u64;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = finish(h1);
    h2 = finish(h2);
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    format!("{h1:016X}{h2:016X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_state_their_size_and_decode() {
        for data in [
            vec![7u8; 100_000],
            (0..=255).collect(),
            b"ISO-10303-21;".to_vec(),
        ] {
            let f = frame(&data);
            assert_eq!(f[6..14], (data.len() as u64).to_le_bytes());
            let mut out = Vec::new();
            let mut d = ruzstd::decoding::StreamingDecoder::new(f.as_slice()).unwrap();
            std::io::Read::read_to_end(&mut d, &mut out).unwrap();
            assert_eq!(out, data);
        }
    }

    #[test]
    fn step_text_fills_whole_blocks() {
        assert_eq!(
            padded("a.step", b"END;").as_ref(),
            b"END;\n\n\n\n\n\n\n\n\n\n\n\n"
        );
        assert_eq!(padded("a.wrl", b"END;").as_ref(), b"END;");
    }
}
