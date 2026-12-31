//! Read KiCad's embedded model store without decompressing unrelated attachments, and tell the
//! models for analysis in it by their names.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use ecad_model::Diagnostic;
use ecad_model::board::{Component, Model3d, ModelFormat, ModelSource};
use ruzstd::decoding::StreamingDecoder;

use crate::pcb::{ReadOptions, footprint_nodes};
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
    let (stem, extension) = ModelFormat::split_name(name)?;
    let at = stem.len().checked_sub(ANALYSIS.len())?;
    let (part, mark) = (stem.get(..at)?, stem.get(at..)?);
    (mark.eq_ignore_ascii_case(ANALYSIS) && ModelFormat::from_path(name) != ModelFormat::Unknown)
        .then_some((part, extension))
}

/// Finds a free filename without losing the analysis marker or the format.
pub(crate) fn available_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let stem = analysis_name(name)
        .or_else(|| ModelFormat::split_name(name))
        .map_or(name, |(stem, _)| stem);
    let suffix = &name[stem.len()..];
    let mut n = 2;
    loop {
        let unique = format!("{stem}_{n}{suffix}");
        if !taken(&unique) {
            return unique;
        }
        n += 1;
    }
}

/// Reads a [`PLACEMENT`]: `offset x y z rotate x y z scale x y z`, each as in the `(model …)` of a
/// footprint. A part that is left out keeps its value in `model`.
fn place(model: &mut Model3d, placement: &str) -> Option<()> {
    // A bad group must not leave the preceding groups applied.
    let (mut offset, mut rotation, mut scale) = (model.offset, model.rotation, model.scale);
    let mut words = placement.split_ascii_whitespace();
    while let Some(what) = words.next() {
        let mut v = [0.0; 3];
        for number in &mut v {
            *number = words.next()?.parse().ok().filter(|n: &f64| n.is_finite())?;
        }
        match what {
            "offset" => offset = crate::pcb::model_offset(v),
            "rotate" => rotation = v.map(|angle| -angle),
            "scale" => scale = v,
            _ => return None,
        }
    }
    (model.offset, model.rotation, model.scale) = (offset, rotation, scale);
    Some(())
}

/// The designator of a component, or its footprint's name when it has none.
fn part_name<'a>(designator: &'a str, footprint: &'a str) -> &'a str {
    if designator.is_empty() {
        footprint
    } else {
        designator
    }
}

/// Adds the models for analysis that the store of `footprint` names. On a board, KiCad keeps the
/// names in the footprint and the data in the store of the board. A file that a model of the
/// footprint shows is one for rendering, whatever its name.
fn add_analysis(footprint: &Node, component: &mut Component, diagnostics: &mut Vec<Diagnostic>) {
    let files = footprint
        .children("embedded_files")
        .flat_map(|table| table.children("file"));
    let mut names = files
        .filter(|file| file.value("type") == Some("model"))
        .filter_map(|file| file.value("name"))
        .filter(|name| analysis_name(name).is_some())
        .peekable();
    if names.peek().is_none() {
        return;
    }
    let mut known: HashSet<_> = component
        .models
        .iter()
        .filter_map(|m| match &m.source {
            ModelSource::Path { path } => path.strip_prefix(EMBEDDED),
            _ => None,
        })
        .collect();
    let mut found: Vec<_> = names
        .filter(|name| known.insert(*name))
        .map(|name| Model3d::from_path(&format!("{EMBEDDED}{name}")))
        .collect();
    if let Some((first, others)) = found.split_first_mut() {
        if let Some(shown) = component.models.first() {
            first.offset = shown.offset;
            first.rotation = shown.rotation;
            first.scale = shown.scale;
        }
        if let Some(text) = component.properties.get(PLACEMENT)
            && place(first, text).is_none()
        {
            diagnostics.push(
                Diagnostic::warning(
                    "kicad.pcb.embedded-model",
                    format!(
                        "the {PLACEMENT:?} {text:?} of {} is not understood",
                        component.footprint
                    ),
                )
                .about(part_name(&component.designator, &component.footprint)),
            );
        }
        for model in others {
            model.offset = first.offset;
            model.rotation = first.rotation;
            model.scale = first.scale;
        }
    }
    component.analysis_models = found;
}

#[derive(Clone, Copy)]
struct Record<'n> {
    file: &'n Node<'n>,
    // Identical payloads can share a decoder result even if their metadata differs.
    data: &'n Node<'n>,
}

fn records<'n>(parent: &'n Node<'n>) -> impl Iterator<Item = (&'n str, Record<'n>)> {
    parent
        .children("embedded_files")
        .flat_map(|table| table.children("file"))
        .filter(|file| file.value("type") == Some("model"))
        .filter_map(|file| {
            let name = file.value("name")?;
            let data = file.child("data")?;
            data.arg_str(0)?;
            Some((name, Record { file, data }))
        })
}

/// The embedded model files of a parsed board or footprint library. Only references
/// to the syntax tree are kept. Looking up a file never decodes its data.
pub struct ModelFiles<'n> {
    header: HashMap<&'n str, Record<'n>>,
    local: HashMap<(usize, &'n str), Record<'n>>,
    shared: HashMap<&'n str, Option<Record<'n>>>,
}

impl<'n> ModelFiles<'n> {
    /// Index the model records with data, taking the first of a name in each table.
    pub fn new(root: &'n Node<'n>) -> Self {
        let mut header = HashMap::new();
        for (name, record) in records(root) {
            header.entry(name).or_insert(record);
        }
        let mut local = HashMap::new();
        let mut shared = HashMap::new();
        let board = root.is("kicad_pcb");
        for fp in footprint_nodes(root).filter(|fp| !std::ptr::eq(*fp, root)) {
            for (name, mut record) in records(fp) {
                if board && header.contains_key(name) {
                    continue;
                }
                // Two placements of the same footprint may have distinct local stores.
                let key = (std::ptr::from_ref(fp).addr(), name);
                let std::collections::hash_map::Entry::Vacant(entry) = local.entry(key) else {
                    continue;
                };
                if board {
                    let candidate = shared.entry(name).or_insert(Some(record));
                    if let Some(first) = *candidate
                        && !std::ptr::eq(first.data, record.data)
                    {
                        if first.data == record.data {
                            record.data = first.data;
                        } else {
                            *candidate = None;
                        }
                    }
                }
                entry.insert(record);
            }
        }
        Self {
            header,
            local,
            shared,
        }
    }

    /// The `(file ...)` record for `kicad-embed://<name>` in a footprint from
    /// [`footprint_nodes`]. Pass the name without the scheme. The board's table
    /// wins over a local one, which wins over a library header. A board can also
    /// share a record between footprints when its data is unambiguous.
    pub fn get(&self, footprint: &Node, name: &str) -> Option<&'n Node<'n>> {
        self.record(footprint, name).map(|record| record.file)
    }

    fn record(&self, footprint: &Node, name: &str) -> Option<Record<'n>> {
        self.local
            .get(&(std::ptr::from_ref(footprint).addr(), name))
            .or_else(|| self.header.get(name))
            .copied()
            .or_else(|| self.shared.get(name).copied().flatten())
    }
}

enum Payload {
    Data(Arc<[u8]>),
    Damaged,
    Needs(usize),
}

impl Payload {
    fn read(record: &Node, budget: &mut usize) -> Self {
        let Some(frame) = frame(record) else {
            return Self::Damaged;
        };
        let Some(size) = checked_size(&frame) else {
            return Self::Damaged;
        };
        // Charged before decoding, since a damaged frame costs the same work.
        let Some(left) = budget.checked_sub(size) else {
            return Self::Needs(size);
        };
        *budget = left;
        decode(&frame, size).map_or(Self::Damaged, |bytes| Self::Data(bytes.into()))
    }
}

/// Decoded payloads shared by every model that names the same record, with the total budget
/// charged once per distinct record, whether or not its frame turns out to be damaged.
struct Payloads<'n, 'd> {
    /// Left for the models for rendering and for those for analysis, so that no detailed model
    /// takes the place of one to show.
    budgets: [usize; 2],
    cache: HashMap<*const Node<'n>, Payload>,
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
        let part = part_name(&component.designator, &component.footprint);
        let sets = [&mut component.models, &mut component.analysis_models];
        for (set, models) in sets.into_iter().enumerate() {
            for model in models {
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
                    self.report(part, name, "is not in the file");
                    continue;
                };
                let budget = &mut self.budgets[set];
                let payload = self
                    .cache
                    .entry(std::ptr::from_ref(record))
                    .or_insert_with(|| Payload::read(record, budget));
                // A file that did not fit in one set may fit in the other.
                if let Payload::Needs(size) = payload
                    && *size <= *budget
                {
                    *payload = Payload::read(record, budget);
                }
                let Payload::Data(bytes) = payload else {
                    self.report(part, name, "is damaged or too large");
                    continue;
                };
                model.source = ModelSource::Embedded {
                    name: name.to_owned(),
                    data: bytes.clone(),
                };
            }
        }
    }
}

pub(crate) fn resolve<'c>(
    root: &Node,
    components: impl IntoIterator<Item = &'c mut Component>,
    options: &ReadOptions,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let files = options.embedded_models.then(|| ModelFiles::new(root));
    // Placement diagnostics precede those about damaged or missing files.
    let mut notes = Vec::new();
    let mut payloads = Payloads::new(&mut notes);
    for (fp, component) in footprint_nodes(root).zip(components) {
        add_analysis(fp, component, diagnostics);
        if let Some(files) = &files {
            payloads.apply(component, |name| Some(files.record(fp, name)?.data));
        }
    }
    diagnostics.append(&mut notes);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exhausted_analysis_budget_cannot_hide_a_display_model() {
        // One raw Zstandard block of five bytes.
        let record = crate::sexpr::parse("(data |KLUv/SAFKQAAc29saWQ=|)").unwrap();
        let mut notes = Vec::new();
        let mut payloads = Payloads::new(&mut notes);
        payloads.budgets = [5, 4];
        let model = Model3d::from_path("kicad-embed://A.analysis.step");
        let mut first = Component {
            analysis_models: vec![model.clone()],
            ..Component::default()
        };
        let mut second = Component {
            models: vec![model.clone(), model.clone()],
            ..Component::default()
        };
        payloads.apply(&mut first, |_| Some(&record));
        payloads.apply(&mut second, |_| Some(&record));
        assert_eq!(payloads.budgets, [0, 4]);
        assert_eq!(notes.len(), 1);
        assert_eq!(first.analysis_models, [model]);
        let [a, b] = [0, 1].map(|i| &second.models[i].source);
        let (ModelSource::Embedded { data, .. }, ModelSource::Embedded { data: other, .. }) =
            (a, b)
        else {
            panic!("both displayed copies should share the stored model");
        };
        assert_eq!(&**data, b"solid");
        assert!(Arc::ptr_eq(data, other));
    }
}
