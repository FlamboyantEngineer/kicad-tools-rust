//! Changes the stack-up of a board file and leaves the rest of its text alone.

use std::collections::BTreeMap;
use std::ops::Range;

use ecad_model::geometry::Color;
use ecad_model::layer::{Layer, Side, StackEntry, StackMaterial};
use ecad_model::stackup::{
    DielectricKind, DielectricModel, EdgeConnector, FinishSupport, LayerField, Lost, Stackup,
    StackupSupport, SurfaceFinish,
};
use ecad_model::{Board, Diagnostic};

use super::super::{NAMED_COLORS, file_version, layer_table, read_board};
use super::{Read, entries};
use crate::Error;
use crate::sexpr::{Node, ParseError, RootLists, root_lists};
use crate::write::patch::{Edits, line_end, with_line, with_line_ends};
use crate::write::{decimal, mm, quote};

/// The file format version from which KiCad knows the frequency and the model of a dielectric.
const FREQUENCIES: u64 = 20_260_511;
/// The file format version from which the inner copper layers have the numbers 4, 6, 8 and so on.
const EVEN_COPPER: u64 = 20_241_006;

/// The material of a dielectric that has figures and no material. KiCad drops the figures of a layer without one, or with
/// `Not specified`, when it saves the board.
const UNNAMED: &str = "Unnamed";

const NOT_WRITTEN: &str = "kicad.pcb.stackup-not-written";
const CHANGED: &str = "kicad.pcb.stackup-changed";
const COPPER_CHANGED: &str = "kicad.pcb.copper-layers-changed";

/// What a board file stores of a stack-up.
const SUPPORT: StackupSupport = StackupSupport {
    most_copper: 32,
    movable: &[StackMaterial::Copper, StackMaterial::Dielectric],
    copper: &[LayerField::Name, LayerField::Thickness],
    dielectric: DIELECTRIC.split_at(DIELECTRIC.len() - 2).0,
    mask: &[
        LayerField::Thickness,
        LayerField::Color,
        LayerField::Substance,
        LayerField::DielectricConstant,
        LayerField::LossTangent,
    ],
    print: &[LayerField::Color, LayerField::Substance],
    finish: FinishSupport::Name,
    hole_plating: false,
    other_plating: false,
    build: true,
};

/// The last two came with the version [`FREQUENCIES`].
const DIELECTRIC: &[LayerField] = &[
    LayerField::Thickness,
    LayerField::ThicknessLocked,
    LayerField::Color,
    LayerField::Kind,
    LayerField::Substance,
    LayerField::DielectricConstant,
    LayerField::LossTangent,
    LayerField::FrequencyHz,
    LayerField::DielectricModel,
];

/// What a `.kicad_pcb` of this format version stores of a stack-up, which is `SourceInfo::version` of the design
/// that was read. [`change_stackup`] writes nothing else. A layer without a name has the one KiCad gives it.
///
/// ```
/// use ecad_model::layer::StackMaterial;
/// use ecad_model::stackup::LayerField;
/// use kicad_tools::pcb::stackup_support;
///
/// let has = |version| {
///     let fields = stackup_support(version).fields(StackMaterial::Dielectric);
///     fields.contains(&LayerField::FrequencyHz)
/// };
/// assert!(!has(Some("20241229")) && has(Some("20260601")));
/// ```
pub fn stackup_support(version: Option<&str>) -> StackupSupport {
    let version = version.and_then(|v| v.parse::<u64>().ok());
    support_of(version.is_some_and(|v| v >= FREQUENCIES))
}

fn support_of(frequencies: bool) -> StackupSupport {
    StackupSupport {
        dielectric: if frequencies {
            DIELECTRIC
        } else {
            SUPPORT.dielectric
        },
        ..SUPPORT
    }
}

/// A board file with another stack-up.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StackupChanged {
    /// The text of the file.
    pub text: String,
    /// The stack-up as the file reads now.
    pub stack: Stackup,
    /// The figures of materials that were given and KiCad has no place for.
    pub lost: Vec<Lost>,
    /// What the user has to know: what KiCad does not store or stores in another way, and what to look at.
    pub diagnostics: Vec<Diagnostic>,
}

/// Why a stack-up was not written.
#[derive(Debug)]
#[non_exhaustive]
pub enum StackupError {
    /// The file could not be read.
    Read(Error),
    /// The stack-up does not fit the board or KiCad. Each reason is a sentence for the user.
    Refused(Vec<String>),
}

impl std::fmt::Display for StackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => e.fmt(f),
            Self::Refused(why) => f.write_str(&why.join(". ")),
        }
    }
}

impl std::error::Error for StackupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(e) => Some(e),
            Self::Refused(_) => None,
        }
    }
}

impl From<Error> for StackupError {
    fn from(e: Error) -> Self {
        Self::Read(e)
    }
}

impl From<ParseError> for StackupError {
    fn from(e: ParseError) -> Self {
        Self::Read(e.into())
    }
}

fn refused(why: impl Into<String>) -> StackupError {
    StackupError::Refused(vec![why.into()])
}

/// The attributes of a row or of a sublayer in the text of the file: keyword and item.
type Attributes = Vec<(String, String)>;

/// The order KiCad writes attributes in.
const ORDER: [&str; 9] = [
    "type",
    "color",
    "thickness",
    "material",
    "epsilon_r",
    "loss_tangent",
    "spec_frequency",
    "dielectric_model",
    "",
];

fn set(attributes: &mut Attributes, key: &str, value: Option<String>) {
    attributes.retain(|(k, _)| k != key);
    if let Some(value) = value {
        attributes.push((key.to_owned(), format!("({key} {value})")));
    }
}

/// A row of the file.
struct Row {
    text: String,
    parts: Vec<Attributes>,
}

fn row(text: &str) -> Result<Row, ParseError> {
    let RootLists { lists, atoms, .. } = root_lists(text)?;
    let breaks: Vec<usize> = atoms
        .iter()
        .filter(|(_, a)| matches!(a, Node::Atom("addsublayer")))
        .map(|(r, _)| r.start)
        .collect();
    let mut parts = vec![Attributes::new(); breaks.len() + 1];
    for (range, node) in lists {
        let part = breaks.iter().filter(|b| **b < range.start).count();
        if let (Some(attributes), Some(head)) = (parts.get_mut(part), node.head()) {
            attributes.push((head.to_owned(), text[range].to_owned()));
        }
    }
    Ok(Row {
        text: text.to_owned(),
        parts,
    })
}

/// The stack-up in the text of the file.
struct Source {
    rows: Vec<Row>,
    read: Vec<Read>,
    /// The items beside the layers.
    rest: Attributes,
}

fn color_text(c: Color) -> String {
    let named = NAMED_COLORS.iter().find(|(_, known)| *known == c);
    // KiCad knows only these of the names, and compares them with their capitals.
    let plain = ["Green", "Red", "Blue", "Purple", "Black", "White", "Yellow"];
    let name = named.and_then(|(n, _)| plain.iter().find(|p| p.eq_ignore_ascii_case(n)));
    name.map_or_else(
        || quote(&format!("#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a)),
        |n| quote(n),
    )
}

fn number(v: f64) -> String {
    if v.abs() >= 1000.0 {
        // A frequency needs no decimals.
        format!("{v:.0}")
    } else {
        decimal(v, 6)
    }
}

/// The attributes of `new`, which was `old`, from those in the file.
fn attributes(
    from: Option<&Attributes>,
    old: Option<&StackEntry>,
    new: &StackEntry,
    frequencies: bool,
) -> Attributes {
    let mut out = from.cloned().unwrap_or_default();
    out.retain(|(k, _)| k != "type");
    let changed = |same: &dyn Fn(&StackEntry) -> bool| from.is_none() || !old.is_some_and(same);
    if changed(&|o| o.color == new.color) && new.material != StackMaterial::Copper {
        set(&mut out, "color", new.color.map(color_text));
    }
    let thick = new.material != StackMaterial::Silkscreen;
    if thick
        && changed(&|o| o.thickness == new.thickness && o.thickness_locked == new.thickness_locked)
    {
        let lock = new.thickness_locked && new.material == StackMaterial::Dielectric;
        let lock = if lock { " locked" } else { "" };
        set(
            &mut out,
            "thickness",
            Some(format!("{}{lock}", mm(new.thickness))),
        );
    }
    if new.material == StackMaterial::Copper {
        return out;
    }
    if changed(&|o| o.substance == new.substance) {
        let name = Some(&new.substance).filter(|s| !s.is_empty());
        set(&mut out, "material", name.map(|s| quote(s)));
    }
    if !thick {
        return out;
    }
    if changed(&|o| o.dielectric_constant == new.dielectric_constant) {
        set(&mut out, "epsilon_r", new.dielectric_constant.map(number));
    }
    if changed(&|o| o.loss_tangent == new.loss_tangent) {
        set(&mut out, "loss_tangent", new.loss_tangent.map(number));
    }
    if frequencies && new.material == StackMaterial::Dielectric {
        let p = &new.properties;
        if changed(&|o| o.properties.frequency_hz == p.frequency_hz) {
            set(&mut out, "spec_frequency", p.frequency_hz.map(number));
        }
        if changed(&|o| o.properties.dielectric_model == p.dielectric_model) {
            let model = p.dielectric_model.map(|m| match m {
                DielectricModel::Constant => "constant".to_owned(),
                DielectricModel::DjordjevicSarkar => "djordjevic_sarkar".to_owned(),
            });
            set(&mut out, "dielectric_model", model);
        }
    }
    let has = |key: &str| out.iter().any(|(k, _)| k == key);
    if new.substance.is_empty() && (has("epsilon_r") || has("loss_tangent")) {
        set(&mut out, "material", Some(quote(UNNAMED)));
    }
    out
}

/// The figures of `new` that differ from `old` and that KiCad does not store, by name.
fn not_stored(old: &StackEntry, new: &StackEntry, frequencies: bool) -> Vec<String> {
    let mut out = Vec::new();
    let stored = |name: &str| frequencies && name == "Frequency";
    let before = old.properties.figures();
    for figure in new.properties.figures() {
        if !before.contains(&figure) && !stored(figure.0) {
            out.push(figure.0.to_lowercase());
        }
    }
    let (a, b) = (&old.properties, &new.properties);
    for (name, differs) in [
        ("manufacturer", a.manufacturer != b.manufacturer),
        ("description", a.description != b.description),
        ("construction", a.construction != b.construction),
        ("process", a.process != b.process),
        ("flammability", a.flammability != b.flammability),
        ("other properties", a.other != b.other),
        (
            "dielectric model",
            !frequencies && a.dielectric_model != b.dielectric_model,
        ),
        (
            "name",
            new.material != StackMaterial::Copper && old.name != new.name,
        ),
        (
            "material",
            new.material == StackMaterial::Copper && old.substance != new.substance,
        ),
        (
            "locked thickness",
            new.material != StackMaterial::Dielectric
                && !old.thickness_locked
                && new.thickness_locked,
        ),
        (
            "permittivity",
            matches!(
                new.material,
                StackMaterial::Copper | StackMaterial::Silkscreen
            ) && old.dielectric_constant != new.dielectric_constant,
        ),
        (
            "thickness of the ink",
            new.material == StackMaterial::Silkscreen && old.thickness != new.thickness,
        ),
    ] {
        if differs {
            out.push(name.to_owned());
        }
    }
    out
}

/// The name of a copper layer in the file.
fn copper_name(layer: Layer) -> String {
    match layer {
        Layer::TOP_COPPER => "F.Cu".to_owned(),
        Layer::BOTTOM_COPPER => "B.Cu".to_owned(),
        Layer::Copper(n) => format!("In{n}.Cu"),
        other => other.key(),
    }
}

fn is_plain_inner(name: &str) -> bool {
    let number = name.strip_prefix("In").and_then(|n| n.strip_suffix(".Cu"));
    number.is_some_and(|n| n.parse::<u8>().is_ok())
}

/// The names of layers in the text, with where they are: the plain arguments of the items that take a layer.
fn layer_names(text: &str) -> Vec<(Range<usize>, &str)> {
    const HEADS: [&str; 3] = ["layer", "layers", "zone_layer_connections"];
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    // For each open list whether it takes layers, `None` until its keyword is read.
    let mut open: Vec<Option<bool>> = Vec::new();
    let mut i = 0;
    while let Some(&c) = bytes.get(i) {
        let start = i;
        let word = match c {
            b'(' => {
                open.push(None);
                i += 1;
                continue;
            }
            b')' => {
                open.pop();
                i += 1;
                continue;
            }
            b'"' => {
                i += 1;
                while bytes.get(i).is_some_and(|&c| c != b'"') {
                    i += if bytes.get(i) == Some(&b'\\') { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                text.get(start + 1..i - 1)
            }
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            _ => {
                let end = |c: &u8| c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'"');
                i += bytes[i..].iter().position(end).unwrap_or(bytes.len() - i);
                text.get(start..i)
            }
        };
        let Some(word) = word else { continue };
        match open.last_mut() {
            Some(head @ None) => *head = Some(HEADS.contains(&word)),
            Some(Some(true)) => out.push((start..i, word)),
            Some(Some(false)) | None => {}
        }
    }
    out
}

/// What the changes of the copper layers mean for the rest of the file.
struct Copper {
    /// New name of each inner layer; `None` for one that is gone.
    renamed: BTreeMap<String, Option<String>>,
}

impl Copper {
    fn of(new: &Stackup, old: &Stackup) -> Self {
        let moved = new.moved_copper(old).into_iter();
        let renamed = moved.map(|(from, to)| (copper_name(from), to.map(copper_name)));
        Self {
            renamed: renamed.collect(),
        }
    }

    /// Edits for the names outside `skip`, which are the layer table and the stack-up.
    fn rename(
        &self,
        text: &str,
        skip: &[Range<usize>],
        edits: &mut Edits,
    ) -> Result<(), StackupError> {
        let mut used: BTreeMap<&str, usize> = BTreeMap::new();
        for (range, name) in layer_names(text) {
            if skip.iter().any(|s| s.contains(&range.start)) {
                continue;
            }
            match self.renamed.get(name) {
                Some(None) => *used.entry(name).or_default() += 1,
                Some(Some(to)) if to != name => put(edits, range, quote(to))?,
                Some(Some(_)) | None => {}
            }
        }
        if used.is_empty() {
            return Ok(());
        }
        let why = used.into_iter().map(|(name, n)| {
            let items = if n == 1 { "item is" } else { "items are" };
            format!("{name} cannot be removed: {n} {items} on it. Move or delete them first")
        });
        Err(StackupError::Refused(why.collect()))
    }
}

fn put(edits: &mut Edits, range: Range<usize>, new: String) -> Result<(), StackupError> {
    edits.put(&range, new).map_err(|e| refused(e.to_string()))
}

/// Checks what KiCad asks of a stack-up beside [`Stackup::check_change`].
fn check(new: &Stackup) -> Result<(), StackupError> {
    let format = SUPPORT.issues(new).into_iter();
    let mut why: Vec<String> = format.map(|issue| issue.text).collect();
    let copper = new.copper();
    if copper.len() < 2 || copper.len() % 2 == 1 {
        why.push(format!(
            "KiCad needs an even number of copper layers, and these are {}",
            copper.len()
        ));
    }
    let inside = |i: usize| copper.first() < Some(&i) && Some(&i) < copper.last();
    let mut coats = std::collections::BTreeSet::new();
    for (i, l) in new.layers.iter().enumerate() {
        let e = &l.entry;
        match e.material {
            StackMaterial::Copper => {}
            StackMaterial::Dielectric if inside(i) => {}
            StackMaterial::Dielectric => why.push(format!(
                "KiCad has no place for the dielectric {} outside the outer copper layers",
                e.name
            )),
            StackMaterial::SolderMask | StackMaterial::Silkscreen => {
                let above = copper.first().is_none_or(|c| i < *c);
                if !coats.insert((e.material == StackMaterial::SolderMask, above)) {
                    why.push(format!(
                        "KiCad has one coat of a kind on a side: {} is one more",
                        e.name
                    ));
                }
            }
            StackMaterial::SolderPaste
            | StackMaterial::Coverlay
            | StackMaterial::Adhesive
            | StackMaterial::Stiffener => why.push(format!(
                "KiCad's stack-up has no layer of this kind: {}",
                e.name
            )),
        }
    }
    if why.is_empty() {
        Ok(())
    } else {
        Err(StackupError::Refused(why))
    }
}

/// The text of a row from its attributes.
fn row_text(name: &str, kind: &str, parts: Vec<Attributes>) -> String {
    let place = |key: &str| ORDER.iter().position(|k| *k == key).unwrap_or(ORDER.len());
    let parts = parts.into_iter().map(|mut attributes| {
        attributes.sort_by_key(|(k, _)| place(k));
        let texts: Vec<String> = attributes.into_iter().map(|(_, t)| t).collect();
        texts.join(" ")
    });
    let parts: Vec<String> = parts.collect();
    let body = parts.join(" addsublayer ");
    let space = if body.is_empty() { "" } else { " " };
    format!(
        "(layer {} (type {}){space}{body})",
        quote(name),
        quote(kind)
    )
}

struct Writer<'a> {
    source: Option<Source>,
    old: &'a Stackup,
    frequencies: bool,
    diagnostics: Vec<Diagnostic>,
}

impl Writer<'_> {
    fn part(&mut self, new: &Stackup, i: usize) -> (Option<String>, Attributes) {
        let layer = &new.layers[i];
        let old = layer.was.and_then(|w| self.old.layers.get(w));
        let old = old.map(|l| &l.entry);
        let read = self.source.as_ref().and_then(|s| {
            let read = s.read.get(layer.was?)?;
            s.rows.get(read.row).map(|row| (read, row))
        });
        let from = read.and_then(|(read, row)| row.parts.get(read.part));
        let kind = read.and_then(|(_, row)| {
            let first = row.parts.first()?.iter().find(|(k, _)| k == "type")?;
            let list = crate::sexpr::parse(&first.1).ok()?;
            list.arg_str(0).map(str::to_owned)
        });
        let none = StackEntry {
            name: layer.entry.name.clone(),
            ..StackEntry::default()
        };
        let lost = not_stored(old.unwrap_or(&none), &layer.entry, self.frequencies);
        if !lost.is_empty() {
            let message = format!(
                "KiCad does not store this of {}: {}.",
                layer.entry.name,
                lost.join(", ")
            );
            let note = Diagnostic::warning(NOT_WRITTEN, message);
            self.diagnostics.push(note.on_layer(&layer.entry.name));
        }
        let out = attributes(from, old, &layer.entry, self.frequencies);
        let named = |a: &Attributes| {
            a.iter()
                .any(|(_, text)| *text == format!("(material {})", quote(UNNAMED)))
        };
        if named(&out) && !from.is_some_and(named) {
            let message = format!(
                "KiCad keeps a permittivity only with a material, so that of {} is called {UNNAMED}.",
                layer.entry.name
            );
            let note = Diagnostic::info(CHANGED, message);
            self.diagnostics.push(note.on_layer(&layer.entry.name));
        }
        (kind, out)
    }

    /// Paste rows as they were, or as KiCad writes them for a board that has none yet.
    fn paste(&self, side: Side) -> Option<String> {
        let (name, kind) = match side {
            Side::Top => ("F.Paste", "Top Solder Paste"),
            Side::Bottom => ("B.Paste", "Bottom Solder Paste"),
        };
        let Some(source) = &self.source else {
            return Some(row_text(name, kind, Vec::new()));
        };
        let named = |r: &&Row| {
            let node = crate::sexpr::parse(&r.text);
            node.is_ok_and(|n| n.arg_str(0) == Some(name))
        };
        source.rows.iter().find(named).map(|r| r.text.clone())
    }

    fn rows(&mut self, new: &Stackup) -> Vec<String> {
        let copper = new.copper();
        let (first, last) = (
            copper.first().copied().unwrap_or(0),
            copper.last().copied().unwrap_or(0),
        );
        let mut out = Vec::new();
        let mut gap = 0;
        let mut pasted = [false; 2];
        let mut i = 0;
        while i < new.layers.len() {
            let e = &new.layers[i].entry;
            let side = if i < first { Side::Top } else { Side::Bottom };
            // Above the copper at the latest, when nothing but ink is on it.
            if i == first && !copper.is_empty() && !pasted[Side::Top as usize] {
                pasted[Side::Top as usize] = true;
                out.extend(self.paste(Side::Top));
            }
            // Paste is between the ink and the mask.
            let due = match side {
                Side::Top => e.material != StackMaterial::Silkscreen,
                Side::Bottom => i > last && e.material == StackMaterial::Silkscreen,
            };
            if due && !pasted[side as usize] {
                pasted[side as usize] = true;
                out.extend(self.paste(side));
            }
            let (word, front) = match side {
                Side::Top => ("Top", "F"),
                Side::Bottom => ("Bottom", "B"),
            };
            let (name, usual) = match e.material {
                StackMaterial::SolderMask => {
                    (format!("{front}.Mask"), format!("{word} Solder Mask"))
                }
                StackMaterial::Silkscreen => {
                    (format!("{front}.SilkS"), format!("{word} Silk Screen"))
                }
                StackMaterial::Copper => (
                    copper_name(e.layer.unwrap_or(Layer::TOP_COPPER)),
                    "copper".to_owned(),
                ),
                StackMaterial::Dielectric
                | StackMaterial::SolderPaste
                | StackMaterial::Coverlay
                | StackMaterial::Adhesive
                | StackMaterial::Stiffener => {
                    gap += 1;
                    let kind = match e.kind {
                        Some(DielectricKind::Core) => "core",
                        Some(DielectricKind::Prepreg) | None => "prepreg",
                    };
                    (format!("dielectric {gap}"), kind.to_owned())
                }
            };
            if e.material != StackMaterial::Dielectric {
                let (kind, attributes) = self.part(new, i);
                out.push(row_text(&name, &kind.unwrap_or(usual), vec![attributes]));
                i += 1;
                continue;
            }
            // All that lies between two foils is one item with sublayers.
            let start = i;
            let mut parts = Vec::new();
            let mut kept = None;
            while let Some(l) = new.layers.get(i)
                && l.entry.material == StackMaterial::Dielectric
            {
                let (kind, attributes) = self.part(new, i);
                if i == start {
                    kept = kind;
                }
                if l.entry.kind != new.layers[start].entry.kind {
                    let message = format!(
                        "KiCad has one type for all that lies between two copper layers: {} became {usual}.",
                        l.entry.name
                    );
                    let note = Diagnostic::warning(CHANGED, message);
                    self.diagnostics.push(note.on_layer(&l.entry.name));
                }
                parts.push(attributes);
                i += 1;
            }
            let was = new.layers[start].was.and_then(|w| self.old.layers.get(w));
            let same = was.is_some_and(|w| w.entry.kind == new.layers[start].entry.kind);
            let kind = kept.filter(|_| same).unwrap_or(usual);
            out.push(row_text(&name, &kind, parts));
        }
        if !pasted[1] {
            out.extend(self.paste(Side::Bottom));
        }
        out
    }

    /// The items after the layers.
    fn rest(&mut self, new: &Stackup) -> Vec<String> {
        let mut rest = self
            .source
            .as_ref()
            .map(|s| s.rest.clone())
            .unwrap_or_default();
        let name = |f: &Option<SurfaceFinish>| f.as_ref().map(|f| f.name.clone());
        if new.finish != self.old.finish || self.source.is_none() {
            let [top, bottom] = [name(&new.finish[0]), name(&new.finish[1])];
            if top != bottom {
                let text = "KiCad has one finish for both sides: the one on top was written.";
                self.diagnostics.push(Diagnostic::warning(CHANGED, text));
            }
            let finish = top.or(bottom).filter(|n| !n.is_empty());
            set(
                &mut rest,
                "copper_finish",
                Some(quote(finish.as_deref().unwrap_or("None"))),
            );
            let more = new.finish.iter().zip(&self.old.finish).any(|(new, old)| {
                let old = old.clone().unwrap_or_default();
                new.as_ref().is_some_and(|f| {
                    (f.thickness, &f.material, f.color) != (old.thickness, &old.material, old.color)
                })
            });
            if more {
                let text = "KiCad stores only the name of a finish.";
                self.diagnostics
                    .push(Diagnostic::warning(NOT_WRITTEN, text));
            }
        }
        if new.plating != self.old.plating {
            let text = "KiCad's board file has no thickness of plated copper.";
            self.diagnostics
                .push(Diagnostic::warning(NOT_WRITTEN, text));
        }
        let yes = |on: bool| if on { "yes" } else { "no" }.to_owned();
        let (a, b) = (&self.old.build, &new.build);
        if a.impedance_controlled != b.impedance_controlled || self.source.is_none() {
            let on = Some(yes(b.impedance_controlled));
            set(&mut rest, "dielectric_constraints", on);
        }
        if a.edge_connector != b.edge_connector {
            let kind = match b.edge_connector {
                EdgeConnector::None => None,
                EdgeConnector::Plain => Some("yes".to_owned()),
                EdgeConnector::Bevelled => Some("bevelled".to_owned()),
            };
            set(&mut rest, "edge_connector", kind);
        }
        if a.edge_plating != b.edge_plating {
            let on = b.edge_plating.then(|| yes(true));
            set(&mut rest, "edge_plating", on);
        }
        rest.into_iter().map(|(_, text)| text).collect()
    }
}

/// The new layer table. Rows of other layers stay as they are.
fn table(
    text: &str,
    range: &Range<usize>,
    new: &Stackup,
    old: &Stackup,
    version: u64,
) -> Result<String, StackupError> {
    let table = &text[range.clone()];
    let RootLists { lists, .. } = root_lists(table)?;
    let mut copper: BTreeMap<String, &Node> = BTreeMap::new();
    let mut edits = Edits::default();
    let mut at = None;
    for (range, node) in &lists {
        let Some(name) = node.arg_str(0) else {
            continue;
        };
        if name == "F.Cu" || name == "B.Cu" || is_plain_inner(name) {
            copper.insert(name.to_owned(), node);
            if name == "F.Cu" {
                at = Some(range.clone());
            } else {
                put(&mut edits, with_line(table, range), String::new())?;
            }
        }
    }
    let Some(at) = at else {
        return Err(refused("The layer table of the file has no F.Cu"));
    };
    // The place of the text before the row gives its indent.
    let lead = &table[with_line(table, &at).start..at.start];
    let bottom = copper.get("B.Cu").and_then(|n| n.head()).unwrap_or("2");
    let even = version >= EVEN_COPPER;
    let mut rows = Vec::new();
    for &i in &new.copper() {
        let layer = &new.layers[i];
        let place = layer.entry.layer.unwrap_or(Layer::TOP_COPPER);
        let name = copper_name(place);
        let before = layer.was.and_then(|w| old.layers.get(w));
        let node = before
            .and_then(|b| b.entry.layer)
            .and_then(|l| copper.get(&copper_name(l)));
        let number = match place {
            Layer::TOP_COPPER => "0".to_owned(),
            Layer::BOTTOM_COPPER => bottom.to_owned(),
            Layer::Copper(n) if even => (2 * u32::from(n) + 2).to_string(),
            Layer::Copper(n) => n.to_string(),
            _ => continue,
        };
        let kind = node.and_then(|n| n.arg_str(1)).unwrap_or("signal");
        // The user's own name, when it is not one that the layer has anyway.
        let wanted = &layer.entry.name;
        let kept = node.and_then(|n| n.arg_str(2)) == Some(wanted);
        let automatic = wanted.is_empty()
            || is_plain_inner(wanted)
            || wanted == "F.Cu"
            || wanted == "B.Cu"
            // Boards of other programs get it, but a user can have chosen it too.
            || (*wanted == place.key() && !kept);
        let user = if automatic {
            String::new()
        } else {
            format!(" {}", quote(wanted))
        };
        rows.push(format!("({number} {} {kind}{user})", quote(&name)));
    }
    let separator = if lead.is_empty() { " " } else { lead };
    put(&mut edits, at, rows.join(separator))?;
    Ok(edits.apply(table))
}

/// Gives a `.kicad_pcb` file the stack-up `new`, which is a changed [`Board::stack`] of the same file. Only the
/// stack-up, the thickness of the board and, when copper layers were added, removed or renamed, the names of layers change in the
/// text. Items on a layer that moves go with it.
///
/// ```
/// let path = "docs/samples/sensor-module.kicad_pcb";
/// let text = std::fs::read_to_string(path)?;
/// let board = kicad_tools::read_board(path, &text)?.board.ok_or("no board")?;
/// let mut stack = board.stack();
/// for l in &mut stack.layers {
///     if l.entry.name == "dielectric 1" {
///         l.entry.thickness = 710_000;
///     }
/// }
/// let changed = kicad_tools::pcb::change_stackup(path, &text, &stack)?;
/// let board = kicad_tools::read_board(path, &changed.text)?.board.ok_or("no board")?;
/// assert_eq!(board.thickness, 800_000);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Fails when the file is not a board, and when the stack-up cannot be built, does not fit KiCad, or leaves out a copper
/// layer that is in use. The text is then to stay as it is.
pub fn change_stackup(
    file_name: &str,
    text: &str,
    new: &Stackup,
) -> Result<StackupChanged, StackupError> {
    let design = read_board(file_name, text)?;
    let board = design.board.unwrap_or_default();
    let old = board.stack();
    let mut new = new.clone();
    new.renumber();
    new.check_change(&old)
        .map_err(|issues| StackupError::Refused(issues.into_iter().map(|i| i.text).collect()))?;
    check(&new)?;

    let root = crate::sexpr::parse(text)?;
    let version = file_version(&root);
    let (map, _) = layer_table(&root, version);
    let frequencies = version >= FREQUENCIES && version != u64::MAX;
    let lists = root_lists(text)?.lists;
    let find = |name: &str| {
        lists
            .iter()
            .find(|(_, n)| n.is(name))
            .map(|(r, _)| r.clone())
    };

    let mut edits = Edits::default();
    let setup = find("setup");
    let mut stack_range = None;
    let mut source = None;
    if let Some(setup) = &setup {
        let inner = root_lists(&text[setup.clone()])?.lists;
        if let Some((range, node)) = inner.iter().find(|(_, n)| n.is("stackup")) {
            let range = setup.start + range.start..setup.start + range.end;
            let own = &text[range.clone()];
            let (mut rows, mut rest) = (Vec::new(), Attributes::new());
            for (r, n) in root_lists(own)?.lists {
                if n.is("layer") {
                    rows.push(row(&own[r])?);
                } else {
                    let head = n.head().unwrap_or("").to_owned();
                    rest.push((head, own[r].to_owned()));
                }
            }
            // A stack-up without copper is not one that the board was built from.
            if !old.assumed {
                source = Some(Source {
                    rows,
                    read: entries(node, &|name| map.layer(name)),
                    rest,
                });
            }
            stack_range = Some(range);
        }
    }

    let mut writer = Writer {
        source,
        old: &old,
        frequencies,
        diagnostics: Vec::new(),
    };
    let mut lines = writer.rows(&new);
    lines.extend(writer.rest(&new));
    let mut diagnostics = writer.diagnostics;
    let end = line_end(text);
    let block = |indent: &str| {
        let lines = lines.join(&format!("\n{indent}\t"));
        with_line_ends(format!("(stackup\n{indent}\t{lines}\n{indent})"), end)
    };
    if let Some(range) = &stack_range {
        put(&mut edits, range.clone(), block("\t\t"))?;
    } else if let Some(setup) = &setup {
        let at = setup.start + "(setup".len();
        let new = format!("{end}\t\t{}", block("\t\t"));
        put(&mut edits, at..at, new)?;
    } else {
        let after = find("layers").or_else(|| find("general")).map(|r| r.end);
        let at = after.ok_or_else(|| refused("The file has no layer table"))?;
        let new = format!("{end}\t(setup{end}\t\t{}{end}\t)", block("\t\t"));
        put(&mut edits, at..at, new)?;
    }

    if let Some(general) = find("general") {
        let inner = root_lists(&text[general.clone()])?.lists;
        if let Some((r, n)) = inner.iter().find(|(_, n)| n.is("thickness")) {
            let thickness = mm(new.thickness());
            let same = n.arg_f64(0) == thickness.parse().ok();
            if !same {
                let range = general.start + r.start..general.start + r.end;
                put(&mut edits, range, format!("(thickness {thickness})"))?;
            }
        }
    }

    let copper = Copper::of(&new, &old);
    let names = |s: &Stackup| -> Vec<String> {
        let copper = s.copper().into_iter();
        copper.map(|i| s.layers[i].entry.name.clone()).collect()
    };
    let moves = copper.renamed.iter().any(|(a, b)| Some(a) != b.as_ref());
    if moves || new.copper().len() != old.copper().len() || names(&new) != names(&old) {
        let range = find("layers").ok_or_else(|| refused("The file has no layer table"))?;
        let inner = board.copper_layers();
        let plain = root_lists(&text[range.clone()])?
            .lists
            .iter()
            .all(|(_, n)| {
                let name = n.arg_str(0).unwrap_or("");
                let copper = matches!(map.layer(name), Some(Layer::Copper(_)));
                !copper || name == "F.Cu" || name == "B.Cu" || is_plain_inner(name)
            });
        if !plain {
            return Err(refused(
                "This file names its copper layers in the way of an old KiCad: save it with a current one first",
            ));
        }
        put(
            &mut edits,
            range.clone(),
            table(text, &range, &new, &old, version)?,
        )?;
        let mut skip = vec![range];
        skip.extend(stack_range);
        copper.rename(text, &skip, &mut edits)?;
        if inner.len() != new.copper().len() {
            diagnostics.push(Diagnostic::info(
                COPPER_CHANGED,
                "Copper layers were added or removed: look at custom rules and plot settings that name inner layers, and \
                 refill the zones.",
            ));
        }
    }
    let text = edits.apply(text);
    let stack = verify(file_name, &text, &new, &board)?;
    Ok(StackupChanged {
        text,
        lost: new.lost_in(&stack),
        stack,
        diagnostics,
    })
}

/// Reads the result again: the stack-up must be the new one and the board must hold what it did. Gives the
/// stack-up of the file.
fn verify(
    file_name: &str,
    text: &str,
    new: &Stackup,
    old: &Board,
) -> Result<Stackup, StackupError> {
    let written = read_board(file_name, text)?.board.unwrap_or_default();
    let got = written.stack();
    let same = got.layers.len() == new.layers.len()
        && got.layers.iter().zip(&new.layers).all(|(a, b)| {
            let (a, b) = (&a.entry, &b.entry);
            // The ink of a silkscreen has no thickness in the file.
            let ink = b.material == StackMaterial::Silkscreen;
            a.layer.filter(|_| b.layer.is_some()) == b.layer
                && a.material == b.material
                && (a.thickness == b.thickness || ink)
        });
    let count = |b: &Board| {
        let items = [b.tracks.len(), b.vias.len(), b.pads.len(), b.zones.len()];
        (items, b.graphics.len(), b.components.len())
    };
    if same && count(&written) == count(old) {
        Ok(got)
    } else {
        Err(refused(
            "The file could not be changed without losing something of it",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::layer_names;

    #[test]
    fn only_items_that_take_layers_name_layers() {
        let text = r#"(a (layer "In1.Cu") (net "In1.Cu") (layers F.Cu "B\"x" (x "In1.Cu")) (text "(layer \"In2.Cu\")"))"#;
        let names: Vec<&str> = layer_names(text).into_iter().map(|(_, n)| n).collect();
        assert_eq!(names, ["In1.Cu", "F.Cu", r#"B\"x"#]);
    }
}
