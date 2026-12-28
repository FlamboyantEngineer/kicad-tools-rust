//! Read KiCad's embedded model store without decompressing unrelated attachments, and tell the
//! models for analysis in it by their names.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::Diagnostic;
use ecad_model::board::{Board, Component, Model3d, ModelFormat, ModelSource};
use ruzstd::decoding::StreamingDecoder;

use crate::pcb::ReadOptions;
use crate::sexpr::Node;

const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The scheme of a model path that names a file inside the footprint or board.
pub(crate) const EMBEDDED: &str = "kicad-embed://";
/// What the name of a model for analysis has before its extension.
pub(crate) const ANALYSIS: &str = ".analysis";
/// The footprint property that says where the models for analysis are, when that is not where the
/// first model for rendering is.
pub(crate) const PLACEMENT: &str = "Analysis model placement";

/// The parts of the name of a model for analysis, `<part>.analysis.<extension>`.
pub(crate) fn analysis_name(name: &str) -> Option<(&str, &str)> {
    let (stem, extension) = name.rsplit_once('.')?;
    let at = stem.len().checked_sub(ANALYSIS.len())?;
    let (part, mark) = (stem.get(..at)?, stem.get(at..)?);
    let model = ModelFormat::from_path(name) != ModelFormat::Unknown;
    (model && mark.eq_ignore_ascii_case(ANALYSIS)).then_some((part, extension))
}

/// Finds a free filename without losing the analysis marker or the format.
pub(crate) fn available_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, extension) = match (analysis_name(name), name.rsplit_once('.')) {
        (Some((stem, extension)), _) => (stem, format!("{ANALYSIS}.{extension}")),
        (None, Some((stem, extension))) => (stem, format!(".{extension}")),
        (None, None) => (name, String::new()),
    };
    let mut unique = name.to_owned();
    let mut n = 1;
    while taken(&unique) {
        n += 1;
        unique = format!("{stem}_{n}{extension}");
    }
    unique
}

/// Reads a [`PLACEMENT`]: `offset x y z rotate x y z scale x y z`, each as in the `(model …)` of a
/// footprint. A part that is left out keeps its value in `model`.
fn place(model: &mut Model3d, placement: &str) -> Option<()> {
    let words: Vec<&str> = placement.split_ascii_whitespace().collect();
    let (parts, []) = words.as_chunks::<4>() else {
        return None;
    };
    for [what, numbers @ ..] in parts {
        let mut v = [0.0; 3];
        for (v, text) in v.iter_mut().zip(numbers) {
            *v = text.parse().ok().filter(|n: &f64| n.is_finite())?;
        }
        match *what {
            "offset" => model.offset = crate::pcb::model_offset(v),
            "rotate" => model.rotation = v.map(|angle| -angle),
            "scale" => model.scale = v,
            _ => return None,
        }
    }
    Some(())
}

/// The designator of a component, or its footprint's name when it has none.
fn part_name(component: &Component) -> &str {
    let names = [&component.designator, &component.footprint];
    names
        .into_iter()
        .find(|n| !n.is_empty())
        .map_or("", String::as_str)
}

/// Adds the models for analysis that the store of `footprint` names. On a board, KiCad keeps the
/// names in the footprint and the data in the store of the board. A file that a model of the
/// footprint shows is one for rendering, whatever its name.
fn add_analysis(footprint: &Node, component: &mut Component, diagnostics: &mut Vec<Diagnostic>) {
    let files = footprint
        .children("embedded_files")
        .flat_map(|table| table.children("file"));
    let mut found: Vec<Model3d> = Vec::new();
    for file in files.filter(|file| file.value("type") == Some("model")) {
        let Some(name) = file.value("name").filter(|n| analysis_name(n).is_some()) else {
            continue;
        };
        let path = format!("{EMBEDDED}{name}");
        let source = ModelSource::Path { path: path.clone() };
        let mut known = component.models.iter().chain(&found);
        if !known.any(|m| m.source == source) {
            found.push(Model3d::from_path(&path));
        }
    }
    let placement = component.properties.get(PLACEMENT);
    for model in &mut found {
        if let Some(shown) = component.models.first() {
            model.offset = shown.offset;
            model.rotation = shown.rotation;
            model.scale = shown.scale;
        }
        if let Some(text) = placement
            && place(&mut *model, text).is_none()
        {
            diagnostics.push(
                Diagnostic::warning(
                    "kicad.pcb.embedded-model",
                    format!(
                        "the {PLACEMENT:?} {text:?} of {} is not understood",
                        component.footprint
                    ),
                )
                .about(part_name(component)),
            );
        }
    }
    component.analysis_models = found;
}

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
    /// Left for the models for rendering and for those for analysis, so that no detailed model
    /// takes the place of one to show.
    budgets: [usize; 2],
    cache: HashMap<*const Node<'n>, Option<Arc<[u8]>>>,
    diagnostics: &'d mut Vec<Diagnostic>,
    /// The models already reported.
    reported: HashSet<String>,
}

impl<'n, 'd> Payloads<'n, 'd> {
    fn new(diagnostics: &'d mut Vec<Diagnostic>) -> Self {
        Self {
            budgets: [4 * MAX_BYTES; 2],
            cache: HashMap::new(),
            diagnostics,
            reported: HashSet::new(),
        }
    }

    fn report(&mut self, component: &str, name: &str, why: &str) {
        if self.reported.insert(name.to_owned()) {
            self.diagnostics.push(
                Diagnostic::warning(
                    "kicad.pcb.embedded-model",
                    format!("the embedded 3D model {name} {why}"),
                )
                .about(component),
            );
        }
    }

    /// Resolve each model in the scope of the footprint that requested it.
    fn apply(&mut self, component: &mut Component, find: impl Fn(&str) -> Option<&'n Node<'n>>) {
        let [shown, detailed] = [component.models.len(), component.analysis_models.len()];
        let part = part_name(component).to_owned();
        let sets = std::iter::repeat_n(0, shown).chain(std::iter::repeat_n(1, detailed));
        for (model, set) in component.all_models_mut().zip(sets) {
            let ModelSource::Path { path } = &model.source else {
                continue;
            };
            let Some(name) = path.strip_prefix(EMBEDDED) else {
                continue;
            };
            if model.format == ModelFormat::Unknown || !model.visible {
                continue;
            }
            let Some(record) = find(name) else {
                self.report(&part, name, "is not in the file");
                continue;
            };
            let Some(budget) = self.budgets.get_mut(set) else {
                continue;
            };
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
                self.report(&part, name, "is damaged or too large");
                continue;
            };
            let name = name.to_owned();
            model.source = ModelSource::Embedded { name, data: bytes };
        }
    }
}

pub(crate) fn resolve(
    root: &Node,
    board: &mut Board,
    options: &ReadOptions,
    diagnostics: &mut Vec<Diagnostic>,
) {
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
        if let Some(component) = board.components.get_mut(i) {
            add_analysis(fp, component, diagnostics);
        }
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
    if !options.embedded_models {
        return;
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
    options: &ReadOptions,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (footprint, board) in footprints.iter().zip(&mut *boards) {
        for component in &mut board.components {
            add_analysis(footprint, component, diagnostics);
        }
    }
    if !options.embedded_models {
        return;
    }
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
