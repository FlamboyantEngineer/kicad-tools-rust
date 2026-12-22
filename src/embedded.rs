//! Read KiCad's embedded model store without decompressing unrelated attachments.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component, ModelFormat, ModelSource};
use ruzstd::decoding::StreamingDecoder;

use crate::sexpr::Node;

const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Model records by file name, from the `embedded_files` tables of `parent`; the first
/// record of a name wins.
fn records<'n, 'a>(parent: &'n Node<'a>) -> HashMap<&'n str, &'n Node<'a>> {
    let mut records = HashMap::new();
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
    records
}

/// Decoded payloads shared by every model that names the same record, with the total budget
/// charged once per distinct record, whether or not its frame turns out to be damaged.
struct Payloads<'n, 'd> {
    budget: usize,
    cache: HashMap<*const Node<'n>, Option<Arc<[u8]>>>,
    diagnostics: &'d mut Vec<Diagnostic>,
    /// The models already reported.
    reported: HashSet<String>,
}

impl<'n, 'd> Payloads<'n, 'd> {
    fn new(diagnostics: &'d mut Vec<Diagnostic>) -> Self {
        Self {
            budget: 4 * MAX_BYTES,
            cache: HashMap::new(),
            diagnostics,
            reported: HashSet::new(),
        }
    }

    fn report(&mut self, name: &str, why: &str) {
        if self.reported.insert(name.to_owned()) {
            self.diagnostics.push(Diagnostic::warning(
                "kicad.pcb.embedded-model",
                format!("the embedded 3D model {name} {why}"),
            ));
        }
    }

    /// Resolve each model in the scope of the footprint that requested it.
    fn apply(&mut self, component: &mut Component, find: impl Fn(&str) -> Option<&'n Node<'n>>) {
        for model in &mut component.models {
            let ModelSource::Path { path } = &model.source else {
                continue;
            };
            let Some(name) = path.strip_prefix("kicad-embed://") else {
                continue;
            };
            if model.format == ModelFormat::Unknown || !model.visible {
                continue;
            }
            let Some(record) = find(name) else {
                self.report(name, "is not in the file");
                continue;
            };
            let budget = &mut self.budget;
            let bytes = self
                .cache
                .entry(std::ptr::from_ref(record))
                .or_insert_with(|| {
                    let frame = frame(record)?;
                    let size = checked_size(&frame)?;
                    // Charged before decoding: a damaged frame costs the same work.
                    *budget = budget.checked_sub(size)?;
                    Some(Arc::from(decode(&frame, size)?))
                });
            let Some(bytes) = bytes.clone() else {
                self.report(name, "is damaged or too large");
                continue;
            };
            let name = name.to_owned();
            model.source = ModelSource::Embedded { name, data: bytes };
        }
    }
}

pub(crate) fn resolve(root: &Node, board: &mut Board, diagnostics: &mut Vec<Diagnostic>) {
    let header = records(root);
    // Components follow file order. The board store wins; two footprints may have
    // distinct local payloads with the same name. Share another footprint's payload
    // only when the name is unambiguous.
    let mut local = HashMap::new();
    let mut shared = HashMap::new();
    for (i, fp) in root
        .lists()
        .filter(|n| n.is("footprint") || n.is("module"))
        .enumerate()
    {
        for (name, data) in records(fp) {
            if !header.contains_key(name) {
                let candidate = shared.entry(name).or_insert(Some(data));
                if candidate.is_some_and(|first| first != data) {
                    *candidate = None;
                }
                local.insert((i, name), candidate.unwrap_or(data));
            }
        }
    }
    let mut payloads = Payloads::new(diagnostics);
    for (i, component) in board.components.iter_mut().enumerate() {
        payloads.apply(component, |name| {
            header
                .get(name)
                .or_else(|| local.get(&(i, name)))
                .copied()
                .or_else(|| shared.get(name).copied().flatten())
        });
    }
}

/// Resolves the models of a footprint file: `boards[i]` was read from `footprints[i]`, whose
/// own records come before those of the file's header.
pub(crate) fn resolve_footprints<'n>(
    root: &'n Node<'n>,
    footprints: &[&'n Node<'n>],
    boards: &mut [Board],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut payloads = Payloads::new(diagnostics);
    // Index the library header once, independent of how many definitions use it.
    let header = records(root);
    for (footprint, board) in footprints.iter().zip(boards) {
        let local = if std::ptr::eq(*footprint, root) {
            HashMap::new()
        } else {
            records(footprint)
        };
        for component in &mut board.components {
            payloads.apply(component, |name| {
                local.get(name).or_else(|| header.get(name)).copied()
            });
        }
    }
}

/// The compressed bytes of a record.
fn frame(record: &Node) -> Option<Vec<u8>> {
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
    STANDARD.decode(data).ok()
}

/// Decompresses a `frame` that states `size` bytes.
fn decode(frame: &[u8], size: usize) -> Option<Vec<u8>> {
    // A StreamingDecoder consumes exactly one frame. Do not accept data left
    // over after decoding it, including an additional unchecked frame.
    let mut stream = StreamingDecoder::new(frame).ok()?;
    let mut bytes = Vec::new();
    (&mut stream)
        .take(size as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() != size || !stream.get_ref().is_empty() {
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
