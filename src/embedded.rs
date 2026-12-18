//! Read KiCad's embedded model store without decompressing unrelated attachments.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::board::{Board, ModelFormat, ModelSource};
use ruzstd::decoding::StreamingDecoder;

use crate::sexpr::Node;

const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Model records by file name, from the `embedded_files` tables of `parents`; the first
/// record of a name wins.
fn records<'n, 'a>(parents: impl Iterator<Item = &'n Node<'a>>) -> HashMap<&'n str, &'n Node<'a>> {
    let mut records = HashMap::new();
    for parent in parents {
        for file in parent
            .children("embedded_files")
            .flat_map(|table| table.children("file"))
        {
            if file.value("type") == Some("model")
                && let (Some(name), Some(data)) = (file.value("name"), file.child("data"))
                && data.arg_str(0).is_some()
            {
                records.entry(name).or_insert(data);
            }
        }
    }
    records
}

/// Decoded payloads shared by every model that names the same record, with the total budget
/// charged once per distinct record.
struct Payloads<'n> {
    budget: usize,
    cache: HashMap<*const Node<'n>, Option<Arc<[u8]>>>,
}

impl<'n> Payloads<'n> {
    fn new() -> Self {
        Self {
            budget: 4 * MAX_BYTES,
            cache: HashMap::new(),
        }
    }

    /// Points the board's embedded models at their payloads in `records`.
    fn apply(&mut self, records: &HashMap<&str, &'n Node<'n>>, board: &mut Board) {
        for model in board.components.iter_mut().flat_map(|c| &mut c.models) {
            let ModelSource::Path { path } = &model.source else {
                continue;
            };
            let Some(name) = path.strip_prefix("kicad-embed://") else {
                continue;
            };
            if model.format == ModelFormat::Unknown || !model.visible {
                continue;
            }
            let Some(&record) = records.get(name) else {
                continue;
            };
            let budget = &mut self.budget;
            let bytes = self
                .cache
                .entry(std::ptr::from_ref(record))
                .or_insert_with(|| {
                    let bytes = decode(record, *budget)?;
                    *budget -= bytes.len();
                    Some(Arc::from(bytes))
                });
            let Some(bytes) = bytes else {
                continue;
            };
            model.source = ModelSource::Embedded {
                name: name.to_owned(),
                data: Arc::clone(bytes),
            };
        }
    }
}

pub(crate) fn resolve(root: &Node, board: &mut Board) {
    // Footprints can have a metadata-only record while the board contains the payload.
    let records = records(std::iter::once(root).chain(root.children("footprint")));
    if !records.is_empty() {
        Payloads::new().apply(&records, board);
    }
}

/// Resolves the models of a footprint file: `boards[i]` was read from `footprints[i]`, whose
/// own records come before those of the file's header.
pub(crate) fn resolve_footprints<'n>(
    root: &'n Node<'n>,
    footprints: &[&'n Node<'n>],
    boards: &mut [Board],
) {
    let mut payloads = Payloads::new();
    for (footprint, board) in footprints.iter().zip(boards) {
        let records = records([*footprint, root].into_iter());
        if !records.is_empty() {
            payloads.apply(&records, board);
        }
    }
}

fn decode(record: &Node, budget: usize) -> Option<Vec<u8>> {
    // KiCad line wraps the base64 payload between vertical bars. Quoted
    // strings also occur. Keep the original spelling of number-like atoms.
    let mut encoded = String::new();
    for part in record.items().iter().skip(1) {
        for word in part.as_str()?.split_ascii_whitespace() {
            if encoded.len().checked_add(word.len())? > MAX_BYTES * 4 / 3 + 2 {
                return None;
            }
            encoded.push_str(word);
        }
    }
    let data = if let Some(s) = encoded.strip_prefix('|') {
        s.strip_suffix('|')?
    } else {
        &encoded
    };
    let frame = STANDARD.decode(data).ok()?;
    let size = checked_size(&frame)?;
    if size > budget {
        return None;
    }
    // A StreamingDecoder consumes exactly one frame. Do not accept data left
    // over after decoding it, including an additional unchecked frame.
    let mut stream = StreamingDecoder::new(frame.as_slice()).ok()?;
    let mut bytes = Vec::new();
    (&mut stream)
        .take(size as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() != size || !stream.get_ref().is_empty() {
        return None;
    }
    if let Some(expected) = stream.decoder.get_checksum_from_data()
        && stream.decoder.get_calculated_checksum() != Some(expected)
    {
        return None;
    }
    Some(bytes)
}

// The decoder allocates its window at construction. Reject unknown lengths,
// dictionaries and oversized windows before giving it a frame.
fn checked_size(frame: &[u8]) -> Option<usize> {
    let [0x28, 0xb5, 0x2f, 0xfd, descriptor, first, ..] = *frame else {
        return None;
    };
    if descriptor & 0x0b != 0 {
        return None;
    }
    let single = descriptor & 0x20 != 0;
    let offset = if single {
        5
    } else {
        let base = 1u64 << (10 + (first >> 3));
        if base + base / 8 * u64::from(first & 7) > MAX_BYTES as u64 {
            return None;
        }
        6
    };
    let width = match descriptor >> 6 {
        0 if single => 1,
        0 => return None,
        n => 1 << n,
    };
    let mut raw = [0; 8];
    raw[..width].copy_from_slice(frame.get(offset..offset + width)?);
    let size = u64::from_le_bytes(raw) + if width == 2 { 256 } else { 0 };
    (size > 0 && size <= MAX_BYTES as u64).then_some(size as usize)
}
