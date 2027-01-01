//! Writes KiCad files from the format-neutral model.
//!
//! [`footprint`] writes a `.kicad_mod` footprint from a board holding one component at the
//! origin, the shape [`crate::read_footprint`] reads: the component's pads, graphics and texts,
//! its fields and its 3D models. Coordinates are flipped back to KiCad's Y-down frame; angles
//! stay counter-clockwise as seen.
//!
//! [`symbol`] writes a library symbol as [`crate::read_symbol_library`] reads it;
//! [`crate::library`] puts it into a library.
//!
//! Both return a [`Written`], which also tells as diagnostics what was given and has no form in the
//! file. Their codes and severities are in `specs/LIMITS.md`.
//!
//! ```
//! use kicad_tools::write::{FootprintOptions, footprint};
//!
//! let path = "docs/samples/parts.pretty/QFN-16-1EP_3x3mm_P0.5mm.kicad_mod";
//! let part = kicad_tools::read_footprint(path, &std::fs::read_to_string(path)?)?;
//! let board = &part.footprints[0];
//! let file = footprint(board, &FootprintOptions::default())?;
//! assert!(file.diagnostics.is_empty());
//! let again = kicad_tools::read_footprint(path, &file.text)?.footprints.remove(0);
//! assert_eq!(again.pads, board.pads);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod copper;
mod embed;
mod holes;
mod lost;
pub(crate) mod patch;
mod symbol;
mod unmodelled;

use std::collections::BTreeMap;
use std::fmt::Write as _;

pub use crate::common::layer_name;
pub(crate) use lost::{Kind, Losses};
#[cfg(feature = "edit")]
pub(crate) use symbol::CUSTOM_PIN_PROPERTIES;
#[cfg(feature = "edit")]
pub(crate) use symbol::hidden_field;
pub(crate) use symbol::{NEWEST, NewSymbol, base_name, not_finite as symbol_not_finite};
pub use symbol::{SYMBOL_VERSION, simulation_fields, symbol};
pub(crate) use unmodelled::Unmodelled;

use ecad_model::Diagnostic;
use ecad_model::board::{
    Board, BoardText, Component, Drill, Graphic, Hole, Model3d, ModelFormat, ModelSource, Pad,
    PadCopper, PadKind, PadShape, TextRole, Track, Via, ViaMask,
};
use ecad_model::geometry::{
    BBox, Color, Contour, Coord, Dash, HAlign, PathSegment, Point, Point3, Polygon, Shape, Size,
    Stroke, Text, TextStyle, VAlign, normalize_degrees, signed_area,
};
use ecad_model::layer::{Layer, LayerSpan, Side};

use crate::embedded::{ANALYSIS, EMBEDDED, PLACEMENT, analysis_name};
use crate::pcb;
use crate::sch::CUSTOM_PROPERTY;

/// The file format version written unless [`FootprintOptions::version`] says another: KiCad 9.
pub const FOOTPRINT_VERSION: u32 = 20_241_229;
/// The oldest file format version that can be written: KiCad 8.
pub const OLDEST_FOOTPRINT_VERSION: u32 = 20_240_108;
/// From this version on a footprint can hold files.
const EMBEDDED_FILES: u32 = FOOTPRINT_VERSION;

/// Why a footprint could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WriteError {
    /// The board holds no component.
    NoComponent,
    /// The board holds this many components, and a footprint is one: take it with [`Board::footprint_of`].
    SeveralComponents(usize),
    /// Footprints are not written in a version as old as this.
    Version(u32),
    /// KiCad has no form for a pad, and any other form would change its hole or copper.
    Pad {
        /// The pad's number.
        number: String,
        /// What cannot be written.
        why: &'static str,
    },
    /// The embedded 3D model of this name could not be compressed.
    Model(String),
    /// An angle, scale or ratio is not a finite number; holds what it belongs to.
    NotFinite(String),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::NoComponent => f.write_str("the board holds no component to write"),
            WriteError::SeveralComponents(count) => {
                write!(
                    f,
                    "the board holds {count} components, and a footprint is one"
                )
            }
            WriteError::Version(version) => write!(
                f,
                "footprints are written for version {OLDEST_FOOTPRINT_VERSION} (KiCad 8) and later, not for {version}"
            ),
            WriteError::Pad { number, why } => {
                write!(f, "pad \"{number}\" cannot be written for KiCad: {why}")
            }
            WriteError::Model(name) => write!(f, "the 3D model {name} could not be embedded"),
            WriteError::NotFinite(what) => {
                write!(
                    f,
                    "a number of {what} is not finite, so it cannot be written"
                )
            }
        }
    }
}

impl std::error::Error for WriteError {}

/// A length in KiCad millimetres, shortest exact form.
pub(crate) fn mm(v: Coord) -> String {
    num(v as f64 / 1e6)
}

fn num(v: f64) -> String {
    decimal(v, 6)
}

/// `v` with at most `places` decimals, without trailing zeros. What is not finite has no form in
/// a file and counts as zero.
pub(crate) fn decimal(v: f64, places: usize) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let s = format!("{v:.places$}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

pub(crate) fn xy(p: Point) -> String {
    format!("{} {}", mm(p.x), mm(-p.y))
}

pub(crate) fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The property that KiCad 11 keeps on an item without drawing it.
pub(crate) fn custom_property(key: &str, value: &str) -> String {
    format!("({CUSTOM_PROPERTY} {} {})", quote(key), quote(value))
}

/// Only fields and drawn text go through KiCad's brace decoding on read.
pub(crate) fn quote_text(s: &str) -> String {
    quote(&crate::common::protect_text(s))
}

/// Options of [`footprint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FootprintOptions {
    /// Keywords written to `(tags …)`; the component's `tags` property when empty.
    pub tags: Vec<String>,
    /// Paths written for the component's 3D models whose source is not a path (embedded or
    /// generated), in order; models without one are left out. Embedded ones take a path only
    /// when they are not stored in the file.
    pub model_paths: Vec<String>,
    /// Stores the data of embedded 3D models inside the footprint file, so it needs no model
    /// file beside it. On by default. Files before KiCad 9 cannot hold any.
    ///
    /// The models for analysis are stored in the file with or without this, since KiCad has no
    /// other place for a model it does not show.
    pub embed_models: bool,
    /// The file format version, [`FOOTPRINT_VERSION`] by default. A KiCad older than the version
    /// does not open the file. [`OLDEST_FOOTPRINT_VERSION`] is the least.
    pub version: u32,
    /// The name of the program that the file states as its author.
    pub generator: String,
    /// The version of that program.
    pub generator_version: String,
}

impl Default for FootprintOptions {
    fn default() -> Self {
        Self {
            tags: Vec::new(),
            model_paths: Vec::new(),
            embed_models: true,
            version: FOOTPRINT_VERSION,
            generator: "kicad-tools".to_owned(),
            generator_version: "0.1".to_owned(),
        }
    }
}

/// A written footprint or symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The text: a `.kicad_mod` file, or a symbol of a library.
    pub text: String,
    /// What was given and the text does not hold.
    pub diagnostics: Vec<Diagnostic>,
}

/// Writes the component of `board` as a `.kicad_mod` footprint.
///
/// Tracks and copper drawings with the net of a numbered pad become free-form pads with its number, other
/// tracks copper lines. Vias through the board become pads with the number of their net's pad or of the
/// pad they are in. A designator that is empty and has no text becomes `REF**`, and such a value the name of the
/// footprint. A field without a text goes above or below the pads and the courtyard.
///
/// Curves of polygons and ellipses are written as short straight edges. What
/// [`crate::read_footprint`] itself does not keep (the spelling of text variables other than
/// `${REFERENCE}`, embedded files that are not 3D models, pad functions, text boxes and
/// dimensions as such) is not listed.
///
/// A plain text that equals the designator is written as `${REFERENCE}`, because that is what the
/// reader made it from. A caller that gives the component another designator changes such a text
/// too; [`crate::library::update_footprint`] does it alone.
///
/// # Errors
/// When the board does not have one component, a pad has a hole or copper that KiCad cannot express,
/// an angle, scale or ratio is not finite, or the version is too old.
pub fn footprint(board: &Board, options: &FootprintOptions) -> Result<Written, WriteError> {
    if options.version < OLDEST_FOOTPRINT_VERSION {
        return Err(WriteError::Version(options.version));
    }
    let form = Form {
        version: options.version,
        in_place: false,
    };
    let (text, lost) = footprint_as(board, options, form, &[])?;
    Ok(Written {
        text,
        diagnostics: lost.into_diagnostics(),
    })
}

/// How a footprint is written.
#[derive(Clone, Copy)]
pub(crate) struct Form {
    /// The format whose rules for pens and margins hold.
    pub version: u32,
    /// The text is compared with a file and not kept: it states what only that file can say, and
    /// has no field the file lacks.
    pub in_place: bool,
}

impl Form {
    /// Up to this version a margin of zero stands for the board's setting.
    const ZERO_INHERITS_UNTIL: u32 = 20_240_201;

    /// Whether a margin of zero is written.
    fn zero_margins(self) -> bool {
        self.in_place && self.version > Self::ZERO_INHERITS_UNTIL
    }

    fn holds_files(self) -> bool {
        self.in_place || self.version >= EMBEDDED_FILES
    }
}

/// Whether a property has no token of its own in a footprint and no standard text, which are handled separately.
fn is_extra(key: &str) -> bool {
    !matches!(
        key,
        "Reference" | "Value" | "description" | "datasheet" | "tags"
    )
}

fn extra_fields(component: &Component) -> impl Iterator<Item = (&str, &String)> {
    let all = component.properties.iter();
    all.map(|(key, value)| (key.as_str(), value))
        .filter(|(key, _)| is_extra(key))
}

/// The text of each property that has one, by its place in the board. Several properties can have the same value, and
/// a text does not say which one it shows. `order` names those with a text in the order of the file, which is the
/// order of the texts too, so each of them takes its own.
fn field_texts(board: &Board, component: &Component, order: &[String]) -> BTreeMap<String, usize> {
    let mut used = vec![false; board.texts.len()];
    let first = order.iter().filter(|key| is_extra(key));
    let all = first
        .filter_map(|key| component.properties.get_key_value(key))
        .map(|(key, value)| (key.as_str(), value));
    let mut out = BTreeMap::new();
    for (key, value) in all.chain(extra_fields(component)) {
        if out.contains_key(key) {
            continue;
        }
        let text = board.texts.iter().enumerate().position(|(i, t)| {
            !used[i] && t.role == TextRole::Plain && t.component == Some(0) && t.text.text == *value
        });
        if let Some(i) = text {
            used[i] = true;
            out.insert(key.to_owned(), i);
        }
    }
    out
}

/// [`footprint`] in the given form. `order` is for [`field_texts`].
pub(crate) fn footprint_as(
    board: &Board,
    options: &FootprintOptions,
    form: Form,
    order: &[String],
) -> Result<(String, Losses), WriteError> {
    let comp = match board.components.as_slice() {
        [] => return Err(WriteError::NoComponent),
        [one] => one,
        more => return Err(WriteError::SeveralComponents(more.len())),
    };
    if let Some(what) = not_finite(board, comp) {
        return Err(WriteError::NotFinite(what));
    }
    let mut o = String::new();
    let mut lost = Losses::default();
    if comp.position != Point::ZERO || normalize_degrees(comp.rotation) != 0.0 {
        lost.add(
            Kind::Other,
            "the place of the component, which is not at the origin (its items stay where they \
             are)",
        );
    }
    if comp.side == Side::Bottom {
        lost.add(
            Kind::Other,
            "that the component is a top part of its library (its items stay on the bottom side, \
             mirrored)",
        );
    }
    let name = footprint_name(comp, &mut lost);
    let _ = writeln!(
        o,
        "(footprint {}\n\t(version {})\n\t(generator {})\n\t(generator_version {})",
        quote(&name),
        options.version,
        quote(&options.generator),
        quote(&options.generator_version)
    );
    let _ = writeln!(
        o,
        "\t(layer {})",
        quote(if comp.side == Side::Top {
            "F.Cu"
        } else {
            "B.Cu"
        })
    );
    if let Some(d) = comp.properties.get("description") {
        let _ = writeln!(o, "\t(descr {})", quote(d));
    }
    let tags = if options.tags.is_empty() {
        comp.properties.get("tags").cloned().unwrap_or_default()
    } else {
        options.tags.join(" ")
    };
    if !tags.is_empty() {
        let _ = writeln!(o, "\t(tags {})", quote(&tags));
    }
    // The `height` token came with KiCad 10, and KiCad 9 refuses a file with a token it does
    // not know.
    if comp.height.is_some() {
        lost.add(Kind::Height, "the component height");
    }
    let mut used = vec![false; board.texts.len()];
    let (above, below) = field_places(board);
    // Fields: Reference and Value from their texts, the rest hidden on the fab layer.
    for (key, role, value, instead, default_layer, place) in [
        (
            "Reference",
            TextRole::Designator,
            &comp.designator,
            "REF**",
            Layer::Silkscreen(Side::Top),
            above,
        ),
        (
            "Value",
            TextRole::Value,
            &comp.value,
            name.as_str(),
            Layer::Fabrication(Side::Top),
            below,
        ),
    ] {
        let of = |owner| {
            let mut texts = board.texts.iter();
            texts.position(|t| t.role == role && t.component == owner)
        };
        let mut default = unplaced(default_layer, true);
        let mut value = value.as_str();
        if !form.in_place {
            default.text.position = place;
        }
        let text = if let Some(i) = of(Some(0)).or_else(|| of(None)) {
            used[i] = true;
            &board.texts[i]
        } else {
            if !form.in_place && value.is_empty() {
                value = instead;
            }
            &default
        };
        write_property(&mut o, key, value, text, form, &mut lost);
    }
    // Other properties: one that the reader turned into a text (it had a place and a layer)
    // goes back with that text's place. KiCad has no property without a text since format
    // 20230620, so the rest are hidden texts, as KiCad writes them.
    let hidden = unplaced(Layer::Fabrication(comp.side), false);
    let placement = analysis_placement(comp, options, form);
    let place = placement.iter().map(|p| (PLACEMENT, p));
    let texts = field_texts(board, comp, order);
    for (key, value) in
        extra_fields(comp).chain(place.filter(|_| !comp.properties.contains_key(PLACEMENT)))
    {
        let text = texts.get(key).map(|&i| (i, &board.texts[i]));
        // The place of the models for analysis is a fact of the models: a property that was read
        // with others gives way to it.
        let value = if key == PLACEMENT && !comp.analysis_models.is_empty() {
            let Some(placement) = &placement else {
                if let Some((i, _)) = text {
                    used[i] = true;
                }
                continue;
            };
            placement
        } else {
            value
        };
        match text {
            Some((i, t)) => {
                used[i] = true;
                write_property(&mut o, key, value, t, form, &mut lost);
            }
            // Settings of the symbol, not fields: KiCad writes these without a place.
            None if key.starts_with("ki_") => {
                let _ = writeln!(o, "\t(property {} {})", quote(key), quote_text(value));
            }
            None => write_property(&mut o, key, value, &hidden, form, &mut lost),
        }
    }
    for key in ["Datasheet", "Description"] {
        // The footprint has its description in `descr` already.
        if form.in_place && key == "Description" {
            continue;
        }
        let lower = key.to_ascii_lowercase();
        if let (None, Some(v)) = (comp.properties.get(key), comp.properties.get(&lower)) {
            write_property(&mut o, key, v, &hidden, form, &mut lost);
        }
    }
    // Through-hole when a plated hole is a pin of its own; holes that share an SMD pad's
    // number (thermal vias) leave the footprint SMD.
    let smd_numbers: Vec<&str> = board
        .pads
        .iter()
        .filter(|p| p.kind == PadKind::Smd && p.copper.is_some())
        .map(|p| p.number.as_str())
        .collect();
    let th = board
        .pads
        .iter()
        .any(|p| p.kind == PadKind::ThroughHole && !smd_numbers.contains(&p.number.as_str()));
    let attr: Vec<&str> = [
        (th, "through_hole"),
        (!th && !smd_numbers.is_empty(), "smd"),
        (comp.board_only, "board_only"),
        (comp.exclude_from_position, "exclude_from_pos_files"),
        (comp.exclude_from_bom, "exclude_from_bom"),
        (comp.do_not_populate, "dnp"),
    ]
    .into_iter()
    .filter_map(|(on, word)| on.then_some(word))
    .collect();
    if !attr.is_empty() {
        let _ = writeln!(o, "\t(attr {})", attr.join(" "));
    }
    write_net_ties(&mut o, comp);
    let copper = if form.in_place {
        // The file is read again and compared, and copper that became pads is not what was asked for.
        copper::Copper::drawn(board)
    } else {
        copper::sort(board)
    };
    for g in &copper.drawings {
        write_graphic(&mut o, g, &mut lost);
    }
    write_edges(&mut o, board, &mut lost);
    for (_, t) in board.texts.iter().enumerate().filter(|(i, _)| !used[*i]) {
        let own = t.component.is_none_or(|c| c == 0);
        let text = match t.role {
            // The place of the field is taken by another text.
            TextRole::Designator if own => "${REFERENCE}",
            TextRole::Value if own => "${VALUE}",
            // The reader puts the designator in place of the variable; written as a variable it
            // follows the designator again.
            TextRole::Plain
                if t.component == Some(0)
                    && !comp.designator.is_empty()
                    && t.text.text == comp.designator =>
            {
                "${REFERENCE}"
            }
            _ => &t.text.text,
        };
        let _ = writeln!(
            o,
            "\t(fp_text user {} {})",
            quote_text(text),
            placed(t, form, &mut lost)
        );
    }
    for p in &board.pads {
        if p.copper.is_none() {
            for p in apertures(p, &mut lost) {
                write_pad(&mut o, &p, board, form, &mut lost)?;
            }
        } else {
            write_pad(&mut o, p, board, form, &mut lost)?;
        }
    }
    o.push_str(&copper.pads);
    let holes: Vec<Pad> = board.holes.iter().filter_map(Hole::bare_pad).collect();
    for p in &holes {
        write_pad(&mut o, p, board, form, &mut lost)?;
    }
    let mut buried = 0;
    for via in &board.vias {
        match via_pad(via, board, &mut lost) {
            Some(pad) => write_pad(&mut o, &pad, board, form, &mut lost)?,
            None => buried += 1,
        }
    }
    if !form.zero_margins() {
        let mask = |p: &Pad| p.mask != [false; 2] && p.mask_margin == Some(0);
        let paste = |p: &Pad| {
            p.paste != [false; 2]
                && (p.paste_margin == Some(0) || p.paste_margin_ratio == Some(0.0))
        };
        let count = |zero: &dyn Fn(&Pad) -> bool| {
            let pads = board.pads.iter().filter(|p| p.copper.is_some());
            pads.filter(|p| zero(p)).count()
        };
        lost.count(
            Kind::ZeroMargin,
            "that the solder mask margin of {} pads is zero whatever the board says",
            count(&mask),
        );
        lost.count(
            Kind::ZeroMargin,
            "that the solder paste margin of {} pads is zero whatever the board says",
            count(&paste),
        );
    }
    write_models(&mut o, comp, options, form, &mut lost)?;
    for (count, pattern) in [
        (
            copper.without_net,
            "the net of {} tracks and drawings on copper",
        ),
        (copper.unfilled, "the filling of {} lines on copper"),
        (buried, "{} vias that do not go through the board"),
        (board.zones.len(), "{} zones and keep-out areas"),
        (
            board.holes.len() - holes.len(),
            "{} holes without a pad that are plated or end inside the board",
        ),
    ] {
        lost.count(Kind::Copper, pattern, count);
    }
    o.push_str(")\n");
    Ok((o, lost))
}

/// The middle of a text above and of one below the pads, holes and courtyard; the drawings count
/// where there is nothing of these.
fn field_places(board: &Board) -> (Point, Point) {
    /// From the edge to the middle of a text of 1 mm.
    const AWAY: Coord = 1_000_000;
    let mut around = BBox::EMPTY;
    for pad in &board.pads {
        for polygon in pad.placed_polygons(&pad.surface_geometry(Side::Top), 0) {
            around.union(&polygon.outline.bbox());
        }
    }
    let round = board
        .vias
        .iter()
        .map(|v| (v.position, v.diameter.max(v.drill)));
    let holes = board.holes.iter();
    let round = round.chain(holes.map(|h| {
        let length = h.drill.slot_length.unwrap_or(0);
        (h.position, h.drill.diameter.max(length))
    }));
    for (at, size) in round {
        around.include_circle(at, size / 2);
    }
    let yards = |g: &&Graphic| matches!(g.layer, Layer::Courtyard(_));
    for g in board.graphics.iter().filter(yards) {
        around.union(&g.shape.bbox());
    }
    if around.is_empty() {
        for g in &board.graphics {
            around.union(&g.shape.bbox());
        }
    }
    if around.is_empty() {
        return (Point::new(0, AWAY), Point::new(0, -AWAY));
    }
    let x = around.center().x;
    (
        Point::new(x, around.max.y.saturating_add(AWAY)),
        Point::new(x, around.min.y.saturating_sub(AWAY)),
    )
}

/// Which pads the footprint's copper joins although each has a net of its own.
fn write_net_ties(o: &mut String, comp: &Component) {
    let groups = comp.net_ties.iter().filter(|group| !group.is_empty());
    let groups: Vec<String> = groups
        .map(|group| {
            // KiCad separates the numbers by commas.
            let numbers: Vec<String> = group.iter().map(|n| n.replace(',', "\\,")).collect();
            quote(&numbers.join(","))
        })
        .collect();
    if !groups.is_empty() {
        let _ = writeln!(o, "\t(net_tie_pad_groups {})", groups.join(" "));
    }
}

/// Draws the outlines and cut-outs of the board on its edge layer. A footprint that was read has the
/// drawings that they were made of, which are written as they are: only what these do not show is drawn.
fn write_edges(o: &mut String, board: &Board, lost: &mut Losses) {
    /// The pen of KiCad's own board edges.
    const PEN: Coord = 50_000;
    let edges = board.graphics.iter();
    let edges = edges.filter(|g| g.layer == Layer::BoardOutline && !g.clear);
    let edges: Vec<Shape> = edges.map(|g| g.shape.clone()).collect();
    let (drawn, open) = pcb::closed_edges(&edges);
    let is_drawn = |contour: &Contour| drawn.iter().any(|d| is_alike(d, contour));
    // Drawings that do not close stand for a board, the box around them, and no outline tells whether it is that.
    let outlines = board.outlines.iter().filter(|_| !open);
    let mut draw = |shape: Shape| {
        let stroke = Stroke {
            width: PEN,
            ..Stroke::default()
        };
        write_graphic(o, &Graphic::new(Layer::BoardOutline, shape, stroke), lost);
    };
    let contours = outlines.chain(&board.cutouts);
    for contour in contours.filter(|contour| !is_drawn(contour)) {
        if let Some((center, radius)) = as_circle(contour) {
            draw(Shape::Circle { center, radius });
            continue;
        }
        let mut start = contour.start;
        for segment in &contour.segments {
            let end = segment.end();
            draw(match segment {
                PathSegment::Line { .. } => Shape::Line { start, end },
                PathSegment::Arc { center, sweep, .. } => Shape::Arc {
                    center: *center,
                    radius: center.distance(start).round() as Coord,
                    start_angle: start.angle_from(*center),
                    sweep: *sweep,
                },
            });
            start = end;
        }
        if start != contour.start {
            draw(Shape::Line {
                start,
                end: contour.start,
            });
        }
    }
}

/// Whether two contours are the same but for rounding, whichever corner they begin at.
fn is_alike(a: &Contour, b: &Contour) -> bool {
    /// As far apart as the ends of drawings that count as joined.
    const NEAR: Coord = ecad_model::outline::DEFAULT_TOLERANCE;
    let near = |a: Point, b: Point| (a.x - b.x).abs() <= NEAR && (a.y - b.y).abs() <= NEAR;
    let (x, y) = (a.bbox(), b.bbox());
    let areas = [a, b].map(|c| signed_area(&contour_points(c)).abs());
    // What a shift of the edge by that much changes.
    let around = 2.0 * (x.width() as f64 + x.height() as f64);
    near(x.min, y.min) && near(x.max, y.max) && (areas[0] - areas[1]).abs() <= around * NEAR as f64
}

/// A track as the copper line that a footprint has instead.
fn drawn_track(t: &Track) -> Graphic {
    Graphic {
        id: t.id.clone(),
        layer: t.layer,
        shape: t.shape.clone(),
        stroke: Stroke {
            width: t.width,
            ..Stroke::default()
        },
        filled: false,
        component: Some(0),
        net: None,
        clear: false,
        keepout: None,
    }
}

/// The pad that a footprint has for a via, with the number of the copper it is in. `None` for one
/// that does not go through the board, since the hole of a pad always does.
fn via_pad(via: &Via, board: &Board, lost: &mut Losses) -> Option<Pad> {
    if !(via.span.contains(Layer::TOP_COPPER) && via.span.contains(Layer::BOTTOM_COPPER)) {
        return None;
    }
    let inside = |ring: &Contour| pcb::point_in_ring(&contour_points(ring), via.position);
    let holds = |p: &&Pad| {
        let sides = [Layer::TOP_COPPER, Layer::BOTTOM_COPPER].into_iter();
        let copper = sides.filter_map(|layer| p.copper_on(layer));
        let mut polygons = copper.flat_map(|c| p.placed_polygons(&c, 0));
        polygons.any(|p| inside(&p.outline) && !p.holes.iter().any(inside))
    };
    let around = board
        .pads
        .iter()
        .filter(|p| !p.number.is_empty())
        .filter(holds)
        // Of pads on each other, one with the net of the via counts first.
        .min_by_key(|p| p.net != via.net);
    if !via.protection.is_none() {
        lost.add(Kind::Other, "what fills or covers a via");
    }
    let open = via.mask.map(|mask| match mask {
        ViaMask::Open { diameter } => Some((diameter - via.diameter) / 2),
        ViaMask::Covered => None,
    });
    if let [Some(top), Some(bottom)] = open
        && top != bottom
    {
        lost.add(
            Kind::Other,
            "the size of the lower mask opening of a via, which is not that of the upper one",
        );
    }
    Some(Pad {
        component: Some(0),
        // Several pads can have the net of the via: it is part of the one that it is in.
        number: (around.filter(|p| via.net.is_none() || p.net == via.net))
            .map(|p| p.number.as_str())
            .or(copper::number_of(board, via.net))
            .or(around.map(|p| p.number.as_str()))
            .unwrap_or_default()
            .to_owned(),
        kind: PadKind::ThroughHole,
        position: via.position,
        shape: PadShape::Circle,
        size: Size::new(via.diameter, via.diameter),
        copper: Some(LayerSpan::THROUGH),
        mask: open.map(|o| o.is_some()),
        mask_margin: open.into_iter().flatten().next(),
        drill: Some(Drill {
            diameter: via.drill,
            plated: true,
            ..Drill::default()
        }),
        layer_overrides: via
            .layer_diameters
            .iter()
            .map(|&(layer, diameter)| {
                let copper = PadCopper {
                    shape: PadShape::Circle,
                    size: Size::new(diameter, diameter),
                    offset: Point::ZERO,
                };
                (layer, copper)
            })
            .collect(),
        ..Pad::default()
    })
}

/// The name of the footprint in its library. A colon ends the name of a library in KiCad.
fn footprint_name(comp: &Component, lost: &mut Losses) -> String {
    let name = &comp.footprint;
    let library = comp.library.as_ref();
    let own = library.and_then(|l| name.strip_prefix(l.as_str())?.strip_prefix(':'));
    let name = own.unwrap_or(name);
    if name.contains(':') {
        lost.about(Kind::Name, "the colon in the name {:?}", name);
    }
    name.replace(':', "_")
}

/// Whether every angle of a shape is a number.
fn is_finite(shape: &Shape) -> bool {
    let contour = |c: &Contour| {
        c.segments.iter().all(|s| match s {
            PathSegment::Line { .. } => true,
            PathSegment::Arc { sweep, .. } => sweep.is_finite(),
        })
    };
    match shape {
        Shape::Arc {
            start_angle, sweep, ..
        } => start_angle.is_finite() && sweep.is_finite(),
        Shape::Ellipse { rotation, .. } => rotation.is_finite(),
        Shape::Polygon(p) => contour(&p.outline) && p.holes.iter().all(contour),
        _ => true,
    }
}

/// The first item of the footprint with a number that is not finite.
fn not_finite(board: &Board, comp: &Component) -> Option<String> {
    if !comp.rotation.is_finite() {
        return Some("the component's rotation".to_owned());
    }
    let shape = |g: &&Graphic| g.component.is_none_or(|c| c == 0) && !is_finite(&g.shape);
    if let Some(g) = board.graphics.iter().find(shape) {
        return Some(format!("a shape on {}", layer_name(g.layer)));
    }
    if let Some(t) = board.texts.iter().find(|t| !t.text.rotation.is_finite()) {
        return Some(format!("the text {:?}", t.text.text));
    }
    let pad = |p: &&Pad| {
        let slot = p.drill.as_ref().map_or(0.0, |d| d.slot_rotation);
        let ratio = p.paste_margin_ratio.unwrap_or(0.0);
        let shape = match &p.shape {
            PadShape::Custom { polygons } => {
                let mut shapes = polygons.iter().map(|p| Shape::Polygon(p.clone()));
                shapes.all(|s| is_finite(&s))
            }
            _ => true,
        };
        !(p.rotation.is_finite() && slot.is_finite() && ratio.is_finite() && shape)
    };
    if let Some(p) = board.pads.iter().find(pad) {
        return Some(format!("pad {:?}", p.number));
    }
    if (board.holes.iter()).any(|h| !h.drill.slot_rotation.is_finite()) {
        return Some("a hole without a pad".to_owned());
    }
    let numbers = |m: &Model3d| {
        let [a, b, c] = m.rotation;
        let [x, y, z] = m.scale;
        [a, b, c, x, y, z, m.opacity]
    };
    let mut models = comp.all_models();
    models
        .any(|m| !numbers(m).iter().all(|v| v.is_finite()))
        .then(|| "a 3D model".to_owned())
}

/// Where a field without a text of its own goes: at the origin in KiCad's default size.
fn unplaced(layer: Layer, visible: bool) -> BoardText {
    BoardText {
        id: None,
        layer,
        text: Text {
            text: String::new(),
            position: Point::ZERO,
            rotation: 0.0,
            style: TextStyle {
                height: 1_000_000,
                width: 1_000_000,
                thickness: 150_000,
                h_align: HAlign::Center,
                v_align: VAlign::Middle,
                ..TextStyle::default()
            },
            visible,
        },
        role: TextRole::Plain,
        component: Some(0),
        knockout: false,
        frame: None,
    }
}

fn write_property(
    o: &mut String,
    key: &str,
    value: &str,
    t: &BoardText,
    form: Form,
    lost: &mut Losses,
) {
    let _ = writeln!(
        o,
        "\t(property {} {} {})",
        quote(key),
        quote_text(value),
        placed(t, form, lost)
    );
}

/// The place, layer and style of a text: `(at …) (layer …) (hide yes) (effects …)`.
fn placed(t: &BoardText, form: Form, lost: &mut Losses) -> String {
    let rotation = normalize_degrees(t.text.rotation);
    // KiCad turns a text upright unless it is `unlocked`.
    let unlocked = rotation > 90.0 && rotation <= 270.0;
    let mut style = TextStyle {
        thickness: crate::common::stored_pen(&t.text.style, form.version),
        ..t.text.style.clone()
    };
    if style.color.take().is_some() {
        lost.about(Kind::Look, "the color of the text {:?}", &t.text.text);
    }
    if t.frame.is_some() {
        lost.about(Kind::Look, "the frame of the text {:?}", &t.text.text);
    }
    format!(
        "(at {} {}){} (layer {}{}){} {}",
        xy(t.text.position),
        num(rotation),
        if unlocked { " (unlocked yes)" } else { "" },
        quote(&layer_name(t.layer)),
        if t.knockout { " knockout" } else { "" },
        if t.text.visible { "" } else { " (hide yes)" },
        effects(&style, 1_000_000, false, "")
    )
}

/// `(effects …)` with every setting of `s`; a size that is not set becomes `default`. Flags
/// are `(bold yes)`, or the bare words of KiCad 7 and older when `bare`; `tail` goes at the end
/// of the list.
fn effects(s: &TextStyle, default: Coord, bare: bool, tail: &str) -> String {
    let h = if s.height > 0 { s.height } else { default };
    let w = if s.width > 0 { s.width } else { h };
    let mut font = String::new();
    if let Some(face) = &s.font {
        let _ = write!(font, "(face {}) ", quote(face));
    }
    let _ = write!(font, "(size {} {})", mm(h), mm(w));
    let spacing = s.effective_line_spacing();
    if (spacing - 1.0).abs() > 1e-9 {
        let _ = write!(font, " (line_spacing {})", num(spacing));
    }
    // Without a thickness KiCad derives the pen from the size.
    if s.thickness > 0 {
        let _ = write!(font, " (thickness {})", mm(s.thickness));
    }
    for (on, word) in [(s.bold, "bold"), (s.italic, "italic")] {
        if on {
            font.push_str(&flag(word, bare));
        }
    }
    if let Some(c) = s.color {
        font.push_str(&color(c));
    }
    let mut j = Vec::new();
    match s.h_align {
        HAlign::Left => j.push("left"),
        HAlign::Right => j.push("right"),
        HAlign::Center => {}
    }
    match s.v_align {
        VAlign::Top => j.push("top"),
        VAlign::Bottom => j.push("bottom"),
        VAlign::Middle => {}
    }
    if s.mirrored {
        j.push("mirror");
    }
    let justify = if j.is_empty() {
        String::new()
    } else {
        format!(" (justify {})", j.join(" "))
    };
    format!("(effects (font {font}){justify}{tail})")
}

/// A flag that is set, with a space before it.
fn flag(word: &str, bare: bool) -> String {
    if bare {
        format!(" {word}")
    } else {
        format!(" ({word} yes)")
    }
}

fn color(c: Color) -> String {
    let alpha = num(f64::from(c.a) / 255.0);
    format!(" (color {} {} {} {alpha})", c.r, c.g, c.b)
}

fn stroke(s: &Stroke, width: Coord) -> String {
    let dash = match s.dash {
        Dash::Solid => "solid",
        Dash::Dash => "dash",
        Dash::Dot => "dot",
        Dash::DashDot => "dash_dot",
        Dash::DashDotDot => "dash_dot_dot",
    };
    let color = s.color.map_or(String::new(), color);
    format!("(stroke (width {}) (type {dash}){color})", mm(width))
}

/// The point of an arc at `angle` degrees.
fn on_circle(center: Point, radius: Coord, angle: f64) -> Point {
    let (s, c) = angle.to_radians().sin_cos();
    Point::from_f64(
        center.x as f64 + radius as f64 * c,
        center.y as f64 + radius as f64 * s,
    )
}

/// The arcs KiCad needs for one of `sweep` degrees, by start and sweep: one for up to `most`,
/// else two halves, because three points do not tell an arc whose ends nearly meet. `None` for a
/// full turn, which is a circle.
fn arc_parts(start: f64, sweep: f64, most: f64) -> Option<Vec<(f64, f64)>> {
    if sweep.abs() >= 360.0 {
        None
    } else if sweep.abs() > most {
        let half = sweep / 2.0;
        Some(vec![(start, half), (start + half, half)])
    } else {
        Some(vec![(start, sweep)])
    }
}

/// `(pts …)` of straight edges.
fn pts(points: &[Point]) -> String {
    let list: Vec<String> = points.iter().map(|p| format!("(xy {})", xy(*p))).collect();
    format!("(pts {})", list.join(" "))
}

fn write_graphic(o: &mut String, g: &Graphic, lost: &mut Losses) {
    let name = layer_name(g.layer);
    if g.clear {
        lost.on_layer(Kind::Other, "a shape that erases others on {}", &name);
        return;
    }
    if g.keepout.is_some() {
        if matches!(g.layer, Layer::Copper(_)) {
            lost.on_layer(Kind::Copper, "a keep-out shape on {}", &name);
            return;
        }
        lost.on_layer(
            Kind::Other,
            "the restrictions of a keep-out shape on {}",
            &name,
        );
    }
    let is_line = matches!(
        g.shape,
        Shape::Arc { .. } | Shape::Polyline { .. } | Shape::Bezier { .. }
    );
    if g.filled && is_line {
        lost.on_layer(Kind::Look, "the filling of a line on {}", &name);
    }
    if g.stroke.has_endings() {
        lost.on_layer(Kind::Look, "the line endings of a shape on {}", &name);
    }
    let layer = quote(&name);
    let stroke = stroke(&g.stroke, g.stroke.width.max(0));
    let fill = if g.filled { "yes" } else { "no" };
    let _ = match &g.shape {
        Shape::Line { start, end } => writeln!(
            o,
            "\t(fp_line (start {}) (end {}) {stroke} (layer {layer}))",
            xy(*start),
            xy(*end)
        ),
        Shape::Circle { center, radius } => writeln!(
            o,
            "\t(fp_circle (center {}) (end {}) {stroke} (fill {fill}) (layer {layer}))",
            xy(*center),
            xy(Point::new(center.x + radius, center.y))
        ),
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            let at = |a: f64| xy(on_circle(*center, *radius, a));
            if let Some(parts) = arc_parts(*start_angle, *sweep, 359.0) {
                for (start, sweep) in parts {
                    let _ = writeln!(
                        o,
                        "\t(fp_arc (start {}) (mid {}) (end {}) {stroke} (layer {layer}))",
                        at(start),
                        at(start + sweep / 2.0),
                        at(start + sweep)
                    );
                }
                Ok(())
            } else {
                // An arc is not filled, also when it closes.
                writeln!(
                    o,
                    "\t(fp_circle (center {}) (end {}) {stroke} (fill no) (layer {layer}))",
                    xy(*center),
                    xy(Point::new(center.x.saturating_add(*radius), center.y))
                )
            }
        }
        Shape::Rect {
            min,
            max,
            corner_radius,
        } if *corner_radius <= 0 => writeln!(
            o,
            "\t(fp_rect (start {}) (end {}) {stroke} (fill {fill}) (layer {layer}))",
            xy(*min),
            xy(*max)
        ),
        Shape::Polyline { points } => {
            for w in points.windows(2) {
                let _ = writeln!(
                    o,
                    "\t(fp_line (start {}) (end {}) {stroke} (layer {layer}))",
                    xy(w[0]),
                    xy(w[1])
                );
            }
            Ok(())
        }
        Shape::Bezier { points } => {
            writeln!(o, "\t(fp_curve {} {stroke} (layer {layer}))", pts(points))
        }
        // KiCad 9 has none of these; a polygon looks the same.
        Shape::Rect { .. } | Shape::Polygon(_) | Shape::Ellipse { .. } => {
            let points = match &g.shape {
                Shape::Rect {
                    min,
                    max,
                    corner_radius,
                } => contour_points(&Contour::rounded_rect(*min, *max, *corner_radius)),
                Shape::Polygon(poly) if g.filled => copper::without_holes(poly),
                Shape::Polygon(poly) => {
                    for hole in &poly.holes {
                        let _ = writeln!(
                            o,
                            "\t(fp_poly {} {stroke} (fill no) (layer {layer}))",
                            pts(&contour_points(hole))
                        );
                    }
                    contour_points(&poly.outline)
                }
                Shape::Ellipse {
                    center,
                    radius_x,
                    radius_y,
                    rotation,
                } => {
                    let mut points = crate::common::ellipse_arc_points(
                        *center,
                        (*radius_x, *radius_y),
                        *rotation,
                        (0.0, 360.0),
                        1.0,
                    );
                    points.pop();
                    points
                }
                _ => Vec::new(),
            };
            writeln!(
                o,
                "\t(fp_poly {} {stroke} (fill {fill}) (layer {layer}))",
                pts(&points)
            )
        }
    };
}

/// The vertices of a contour, arcs flattened to 10-degree steps.
fn contour_points(c: &Contour) -> Vec<Point> {
    let mut out = vec![c.start];
    let mut last = c.start;
    for s in &c.segments {
        match s {
            PathSegment::Line { to } => out.push(*to),
            PathSegment::Arc { center, to, sweep } => {
                let r = ((last.x - center.x) as f64).hypot((last.y - center.y) as f64);
                let a0 = ((last.y - center.y) as f64).atan2((last.x - center.x) as f64);
                let n = (sweep.abs() / 10.0).ceil().max(1.0) as usize;
                for k in 1..n {
                    let a = a0 + sweep.to_radians() * k as f64 / n as f64;
                    out.push(Point::from_f64(
                        center.x as f64 + r * a.cos(),
                        center.y as f64 + r * a.sin(),
                    ));
                }
                out.push(*to);
            }
        }
        last = *out.last().unwrap_or(&last);
    }
    if out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    out
}

/// A contour that is a circle, as [`Contour::circle`] makes it.
fn as_circle(c: &Contour) -> Option<(Point, Coord)> {
    let Some(PathSegment::Arc { center, .. }) = c.segments.first() else {
        return None;
    };
    let radius = c.start.x - center.x;
    (radius > 0 && *c == Contour::circle(*center, radius)).then_some((*center, radius))
}

/// How a free-form pad is written.
struct CustomPad {
    anchor: &'static str,
    /// Size of the anchor.
    size: Size,
    primitives: String,
}

/// The copper of a KiCad custom pad is its primitives and an anchor, a circle or rectangle
/// around the pad's origin. The anchor is the first polygon when that is what the reader makes
/// of one, and otherwise the largest circle that stays inside the other copper.
fn custom_pad(size: Size, polygons: &[Polygon]) -> Result<CustomPad, &'static str> {
    let (hw, hh) = (size.width / 2, size.height / 2);
    let own = polygons.split_first().and_then(|(first, rest)| {
        let is = |c: Contour| first.holes.is_empty() && first.outline == c;
        if is(Contour::rect(Point::new(-hw, -hh), Point::new(hw, hh))) {
            Some(("rect", rest))
        } else if is(Contour::circle(Point::ZERO, hw)) {
            Some(("circle", rest))
        } else {
            None
        }
    });
    let (anchor, size, rest) = if let Some((anchor, rest)) = own {
        (anchor, size, rest)
    } else {
        let reach = polygons.iter().map(reach).max().unwrap_or(0);
        if reach <= 0 {
            return Err("its free-form copper does not cover the pad's origin");
        }
        ("circle", Size::new(2 * reach, 2 * reach), polygons)
    };
    let mut primitives = String::new();
    for poly in rest {
        match (as_circle(&poly.outline), poly.holes.as_slice()) {
            (Some((center, radius)), []) => {
                circle_primitive(&mut primitives, center, radius, 0, "yes");
            }
            (Some((center, outer)), [hole])
                if as_circle(hole).is_some_and(|(c, r)| c == center && r < outer) =>
            {
                let inner = as_circle(hole).map_or(0, |(_, r)| r);
                let middle = inner + (outer - inner) / 2;
                circle_primitive(&mut primitives, center, middle, outer - inner, "no");
            }
            _ => {
                let _ = write!(
                    primitives,
                    " (gr_poly {} (width 0) (fill yes))",
                    pts(&copper::without_holes(poly))
                );
            }
        }
    }
    Ok(CustomPad {
        anchor,
        size,
        primitives,
    })
}

fn circle_primitive(o: &mut String, center: Point, radius: Coord, width: Coord, fill: &str) {
    let _ = write!(
        o,
        " (gr_circle (center {}) (end {}) (width {}) (fill {fill}))",
        xy(center),
        xy(Point::new(center.x + radius, center.y)),
        mm(width)
    );
}

/// Radius of the largest circle around the origin inside `poly`; zero when the origin is not
/// inside.
fn reach(poly: &Polygon) -> Coord {
    let outline = contour_points(&poly.outline);
    let holes: Vec<Vec<Point>> = poly.holes.iter().map(contour_points).collect();
    if !pcb::point_in_ring(&outline, Point::ZERO)
        || holes.iter().any(|h| pcb::point_in_ring(h, Point::ZERO))
    {
        return 0;
    }
    let mut nearest = f64::MAX;
    for ring in std::iter::once(&outline).chain(&holes) {
        for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            let (ax, ay) = (a.x as f64, a.y as f64);
            let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 {
                (-(ax * dx + ay * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            nearest = nearest.min((ax + t * dx).hypot(ay + t * dy));
        }
    }
    nearest as Coord
}

/// The copper layers of a pad with copper from one layer of `span` to the other.
fn copper_layers(p: &Pad, span: LayerSpan, board: &Board, lost: &mut Losses) -> Vec<String> {
    let through = matches!(p.kind, PadKind::ThroughHole | PadKind::NonPlated);
    if !through && span.from == span.to {
        return vec![layer_name(span.from)];
    }
    let mut all = board.copper_layers();
    let whole = span.contains(Layer::TOP_COPPER) && span.contains(Layer::BOTTOM_COPPER);
    if !whole {
        // The board need not list the inner layers.
        if let (Layer::Copper(a), Layer::Copper(b)) = (span.from, span.to) {
            let (low, high) = (a.min(b), a.max(b));
            let last = if high == u8::MAX { low } else { high };
            all.extend((low..=last).map(Layer::Copper));
            all.sort_unstable();
            all.dedup();
        }
        all.retain(|l| span.contains(*l));
        if p.drill.is_some() {
            lost.about(
                Kind::Copper,
                "that the hole of pad {:?} does not go through the board",
                &p.number,
            );
        }
    }
    let bare = pcb::bare_land(p.drill.as_ref());
    let is_bare = |l: &Layer| p.layer_overrides.iter().any(|(o, c)| o == l && *c == bare);
    let count = all.len();
    all.retain(|l| !is_bare(l));
    if all.is_empty() && p.drill.is_some() {
        lost.about(
            Kind::Copper,
            "the copper of pad {:?}, which is only as wide as its hole",
            &p.number,
        );
    }
    if whole && count > 0 && all.len() == count {
        vec!["*.Cu".to_owned()]
    } else {
        all.into_iter().map(layer_name).collect()
    }
}

/// The layers of a pad, as KiCad names them.
fn pad_layers(p: &Pad, board: &Board, lost: &mut Losses) -> Vec<String> {
    let through = matches!(p.kind, PadKind::ThroughHole | PadKind::NonPlated);
    let mut layers = p
        .copper
        .map_or_else(Vec::new, |span| copper_layers(p, span, board, lost));
    if through && p.mask == [true, true] {
        layers.push("*.Mask".to_owned());
    } else {
        for side in [Side::Top, Side::Bottom] {
            if p.mask[side as usize] {
                layers.push(layer_name(Layer::SolderMask(side)));
            }
        }
    }
    for side in [Side::Top, Side::Bottom] {
        if p.paste[side as usize] {
            layers.push(layer_name(Layer::SolderPaste(side)));
        }
    }
    layers
}

/// Whether a slot lies along the axis of its pad at `axis` degrees.
fn slot_along(d: &Drill, axis: f64) -> bool {
    (normalize_degrees(d.slot_rotation - axis) + 1e-6) % 180.0 < 2e-6
}

/// The size of a pad's hole: `d`, or `oval x y` for a slot along one of the pad's axes, which
/// [`along_slot`] sees to.
fn hole_size(d: &Drill) -> String {
    match d.slot_length.filter(|&l| l > d.diameter) {
        None => mm(d.diameter),
        Some(length) if slot_along(d, 90.0) => {
            format!("oval {} {}", mm(d.diameter), mm(length))
        }
        Some(length) => format!("oval {} {}", mm(length), mm(d.diameter)),
    }
}

/// The same pad turned like its slot when that is not parallel to a side of the pad, which KiCad
/// has no entry for. The copper stays where it is: a circle is one at every angle, and any other
/// shape becomes a free-form one.
fn along_slot(p: &Pad) -> Option<Pad> {
    let drill = p.drill.as_ref()?;
    drill.slot_length.filter(|&l| l > drill.diameter)?;
    if slot_along(drill, 0.0) || slot_along(drill, 90.0) {
        return None;
    }
    let angle = drill.slot_rotation;
    let back = |q: Point| q.rotated(Point::ZERO, -angle);
    let turned = Drill {
        slot_rotation: 0.0,
        offset: back(drill.offset),
        ..*drill
    };
    let shape = if p.shape == PadShape::Circle {
        PadShape::Circle
    } else {
        let upright = Pad {
            position: Point::ZERO,
            rotation: 0.0,
            ..p.clone()
        };
        let copper = PadCopper {
            shape: p.shape.clone(),
            size: p.size,
            offset: Point::ZERO,
        };
        let mut polygons = upright.placed_polygons(&copper, 0);
        for polygon in &mut polygons {
            for ring in std::iter::once(&mut polygon.outline).chain(&mut polygon.holes) {
                *ring = ring.mapped(back, false);
            }
        }
        PadShape::Custom { polygons }
    };
    let bare = [drill, &turned].map(|d| pcb::bare_land(Some(d)));
    let mut layer_overrides = p.layer_overrides.clone();
    for (_, copper) in &mut layer_overrides {
        if *copper == bare[0] {
            copper.clone_from(&bare[1]);
        }
    }
    Some(Pad {
        rotation: normalize_degrees(p.rotation + angle),
        shape,
        drill: Some(turned),
        layer_overrides,
        ..p.clone()
    })
}

/// A free-form pad without a hole whose origin is not on its copper, which KiCad has no form for, with
/// its origin moved onto the copper. The copper stays where it is.
fn on_copper(p: &Pad) -> Option<Pad> {
    let PadShape::Custom { polygons } = &p.shape else {
        return None;
    };
    if p.drill.is_some() || custom_pad(p.size, polygons).is_ok() {
        return None;
    }
    let inner = polygons.iter().filter_map(copper::inner_point);
    let (to, _) = inner.max_by_key(|(_, reach)| *reach)?;
    let mut polygons = polygons.clone();
    for polygon in &mut polygons {
        for ring in std::iter::once(&mut polygon.outline).chain(&mut polygon.holes) {
            ring.translate(Point::ZERO - to);
        }
    }
    Some(Pad {
        position: p.position + to.rotated(Point::ZERO, p.rotation),
        shape: PadShape::Custom { polygons },
        ..p.clone()
    })
}

/// A pad without copper with its mask and paste margins taken into its size, because KiCad opens
/// exactly the size of such a pad. Where the mask and the paste differ they are a pad each.
fn apertures(p: &Pad, lost: &mut Losses) -> Vec<Pad> {
    let copper = PadCopper {
        shape: p.shape.clone(),
        size: p.size,
        offset: Point::ZERO,
    };
    let any = |sides: [bool; 2]| sides != [false; 2];
    let mask = p.mask_margin.filter(|_| any(p.mask)).unwrap_or(0);
    let paste = if any(p.paste) {
        p.paste_margins(&copper)
    } else {
        (0, 0)
    };
    if mask == 0 && paste == (0, 0) {
        return vec![p.clone()];
    }
    let opening = |open: bool, margins: (Coord, Coord)| open.then(|| grown(p, &copper, margins));
    let (Ok(mask), Ok(paste)) = (
        opening(any(p.mask), (mask, mask)).transpose(),
        opening(any(p.paste), paste).transpose(),
    ) else {
        lost.about(Kind::Other, "the margins of pad {:?}", &p.number);
        return vec![p.clone()];
    };
    let (mask, paste) = (mask.flatten(), paste.flatten());
    let of = |(shape, size): (PadShape, Size), mask: bool, paste: bool| Pad {
        shape,
        size,
        mask: if mask { p.mask } else { [false; 2] },
        paste: if paste { p.paste } else { [false; 2] },
        ..p.clone()
    };
    match (mask, paste) {
        (Some(mask), Some(paste)) if mask == paste => vec![of(mask, true, true)],
        // Two pads would be two holes.
        (Some(mask), Some(_)) if p.drill.is_some() => {
            lost.about(Kind::Other, "the paste margin of pad {:?}", &p.number);
            vec![of(mask, true, true)]
        }
        (Some(mask), Some(paste)) => vec![of(mask, true, false), of(paste, false, true)],
        (Some(mask), None) => vec![of(mask, true, false)],
        (None, Some(paste)) => vec![of(paste, false, true)],
        (None, None) if p.drill.is_some() => {
            vec![of((p.shape.clone(), p.size), false, false)]
        }
        (None, None) => {
            lost.about(
                Kind::Other,
                "pad {:?}, whose margins leave no opening",
                &p.number,
            );
            Vec::new()
        }
    }
}

/// The shape and size of an opening of the size of `copper` with `margins` along its axes;
/// `None` when they close it.
fn grown(
    p: &Pad,
    copper: &PadCopper,
    margins: (Coord, Coord),
) -> Result<Option<(PadShape, Size)>, &'static str> {
    let (x, y) = margins;
    if (x, y) == (0, 0) {
        return Ok(Some((p.shape.clone(), p.size)));
    }
    let wider = |v: Coord, m: Coord| v.saturating_add(m.saturating_mul(2));
    let size = Size::new(wider(p.size.width, x), wider(p.size.height, y));
    let shape = match &p.shape {
        PadShape::Circle | PadShape::Rect | PadShape::Oval => p.shape.clone(),
        PadShape::RoundRect { corner_radius } => PadShape::RoundRect {
            corner_radius: corner_radius.saturating_add(x.min(y)).max(0),
        },
        _ => {
            let upright = Pad {
                position: Point::ZERO,
                rotation: 0.0,
                ..p.clone()
            };
            let polygons = upright.placed_polygons_per_axis(copper, x, y);
            if polygons.is_empty() {
                return Ok(None);
            }
            custom_pad(size, &polygons)?;
            return Ok(Some((PadShape::Custom { polygons }, size)));
        }
    };
    if size.width <= 0 || size.height <= 0 {
        return Ok(None);
    }
    let size = if shape == PadShape::Circle {
        let diameter = size.width.max(size.height);
        Size::new(diameter, diameter)
    } else {
        size
    };
    Ok(Some((shape, size)))
}

fn write_pad(
    o: &mut String,
    p: &Pad,
    board: &Board,
    form: Form,
    lost: &mut Losses,
) -> Result<(), WriteError> {
    let turned = along_slot(p).or_else(|| on_copper(p));
    let p = turned.as_ref().unwrap_or(p);
    let fail = |why| WriteError::Pad {
        number: p.number.clone(),
        why,
    };
    let kind = match p.kind {
        PadKind::Smd => "smd",
        PadKind::ThroughHole => "thru_hole",
        PadKind::NonPlated => "np_thru_hole",
        PadKind::Connector => "connect",
    };
    let mut size = p.size;
    let mut extra = String::new();
    // Ratios need more digits than lengths to give the same nanometre back.
    let ratio = |v: Coord| {
        let side = size.width.min(size.height).max(1) as f64;
        decimal((v as f64 / side).clamp(0.0, 0.5), 9)
    };
    let shape = match &p.shape {
        PadShape::Circle => "circle",
        PadShape::Rect => "rect",
        PadShape::Oval => "oval",
        PadShape::RoundRect { corner_radius } => {
            let _ = write!(extra, " (roundrect_rratio {})", ratio(*corner_radius));
            "roundrect"
        }
        PadShape::Chamfered {
            chamfer,
            corners,
            corner_radius,
        } => {
            let names = ["top_left", "top_right", "bottom_left", "bottom_right"];
            let which: Vec<&str> = names
                .iter()
                .zip(corners)
                .filter(|(_, c)| **c)
                .map(|(n, _)| *n)
                .collect();
            let _ = write!(
                extra,
                " (roundrect_rratio {}) (chamfer_ratio {}) (chamfer {})",
                ratio(*corner_radius),
                ratio(*chamfer),
                which.join(" ")
            );
            "roundrect"
        }
        PadShape::Octagon => {
            // The model's octagon cuts a quarter of the shorter side.
            extra.push_str(
                " (roundrect_rratio 0) (chamfer_ratio 0.25) \
                 (chamfer top_left top_right bottom_left bottom_right)",
            );
            "roundrect"
        }
        PadShape::Trapezoid { delta } => {
            let _ = write!(
                extra,
                " (rect_delta {} {})",
                mm(delta.width),
                mm(delta.height)
            );
            "trapezoid"
        }
        PadShape::Custom { polygons } => {
            let custom = custom_pad(p.size, polygons).map_err(fail)?;
            size = custom.size;
            let _ = write!(
                extra,
                " (options (clearance outline) (anchor {})) (primitives{})",
                custom.anchor, custom.primitives
            );
            "custom"
        }
    };
    let bare = pcb::bare_land(p.drill.as_ref());
    if p.layer_overrides.iter().any(|(_, c)| *c != bare) {
        lost.about(
            Kind::Copper,
            "the shapes pad {:?} has on single layers",
            &p.number,
        );
    }
    let layers: Vec<String> = pad_layers(p, board, lost)
        .iter()
        .map(|l| quote(l))
        .collect();
    let rot = if p.rotation == 0.0 {
        String::new()
    } else {
        format!(" {}", num(p.rotation))
    };
    let mut drill = String::new();
    // KiCad's `at` is the hole; the copper sits at `offset` from it.
    let mut at = p.position;
    if let Some(d) = &p.drill {
        at = d.center(p.position, p.rotation);
        let offset = if d.offset == Point::ZERO {
            String::new()
        } else {
            format!(" (offset {} {})", mm(-d.offset.x), mm(d.offset.y))
        };
        drill = format!(" (drill {}{offset})", hole_size(d));
    }
    let mut margins = String::new();
    if p.copper.is_some() {
        let zero = form.zero_margins();
        if let Some(m) = p.mask_margin.filter(|&m| zero || m != 0) {
            let _ = write!(margins, " (solder_mask_margin {})", mm(m));
        }
        if let Some(m) = p.paste_margin.filter(|&m| zero || m != 0) {
            let _ = write!(margins, " (solder_paste_margin {})", mm(m));
        }
        if let Some(r) = p.paste_margin_ratio.filter(|&r| zero || r != 0.0) {
            let _ = write!(margins, " (solder_paste_margin_ratio {})", num(r));
        }
    }
    if let Some(die) = &p.die {
        if die.length != 0 {
            let _ = write!(margins, " (die_length {})", mm(die.length));
        }
        if die.delay_ps.is_some() {
            lost.about(Kind::Other, "the pad-to-die delay of pad {:?}", &p.number);
        }
    }
    let _ = writeln!(
        o,
        "\t(pad {} {kind} {shape} (at {}{rot}) (size {} {}){drill} (layers {}){extra}{margins})",
        quote(&p.number),
        xy(at),
        mm(size.width),
        mm(size.height),
        layers.join(" ")
    );
    Ok(())
}

/// An attachment and its source, or the reason the file cannot hold it.
enum Attachment<'a> {
    Path(&'a str),
    Embed(&'a str, &'a [u8]),
    Missing(&'static str, &'a str),
    Generated,
}

fn attachments<'a>(
    comp: &'a Component,
    options: &'a FootprintOptions,
    form: Form,
) -> impl Iterator<Item = (&'a Model3d, Attachment<'a>)> {
    use Attachment::{Embed, Generated, Missing, Path};
    let embed = options.embed_models && form.holds_files();
    let mut paths = options.model_paths.iter().map(String::as_str);
    comp.models.iter().map(move |m| {
        let link = match &m.source {
            ModelSource::Path { path } if path.starts_with(EMBEDDED) => {
                Missing("the 3D model {} (its data was not read)", path)
            }
            ModelSource::Path { path } => Path(path),
            ModelSource::Embedded { name, data } if embed => {
                if data.is_empty() {
                    Missing("the embedded 3D model {} (it holds no data)", name)
                } else {
                    Embed(name, data)
                }
            }
            ModelSource::Embedded { name, .. } => paths
                .next()
                .map_or(Missing("the embedded 3D model {}", name), Path),
            ModelSource::Extruded { .. } => paths.next().map_or(Generated, Path),
        };
        (m, link)
    })
}

/// Writes the 3D models and the table of those stored in the file.
fn write_models(
    o: &mut String,
    comp: &Component,
    options: &FootprintOptions,
    form: Form,
    lost: &mut Losses,
) -> Result<(), WriteError> {
    let mut embedded: Vec<(String, &[u8])> = Vec::new();
    for (m, link) in attachments(comp, options, form) {
        let path = match link {
            Attachment::Path(path) => quote(path),
            Attachment::Embed(name, data) => {
                let name = with_extension(name, m.format, data);
                quote(&format!(
                    "{EMBEDDED}{}",
                    embed_as(&mut embedded, &name, data, 0)
                ))
            }
            Attachment::Missing(reason, name) => {
                lost.about(Kind::Model, reason, name);
                continue;
            }
            Attachment::Generated => {
                lost.add(Kind::Model, "a generated 3D body");
                continue;
            }
        };
        let mut look = String::new();
        if !m.visible {
            look.push_str("\n\t\t(hide yes)");
        }
        if m.opacity < 1.0 {
            let _ = write!(look, "\n\t\t(opacity {})", num(m.opacity));
        }
        let _ = writeln!(
            o,
            "\t(model {path}{look}\n\t\t(offset (xyz {} {} {}))\n\t\t(scale (xyz {} {} {}))\n\t\t(rotate (xyz {} {} {}))\n\t)",
            mm(m.offset.x),
            mm(m.offset.y),
            mm(m.offset.z),
            num(m.scale[0]),
            num(m.scale[1]),
            num(m.scale[2]),
            num(-m.rotation[0]),
            num(-m.rotation[1]),
            num(-m.rotation[2])
        );
    }
    let attached = embedded.len();
    let primary = first_analysis(comp);
    for m in &comp.analysis_models {
        let (name, data) = match &m.source {
            ModelSource::Embedded { name, data } if !data.is_empty() => (name, data),
            ModelSource::Embedded { name: path, .. } | ModelSource::Path { path } => {
                lost.about(
                    Kind::Model,
                    "the 3D model for analysis {} (it holds no data)",
                    path,
                );
                continue;
            }
            ModelSource::Extruded { .. } => {
                lost.add(Kind::Model, "a generated 3D body for analysis");
                continue;
            }
        };
        if !form.holds_files() {
            lost.about(Kind::Model, "the 3D model for analysis {}", name);
            continue;
        }
        // KiCad has no place for a model that it does not show, so the name tells it.
        let mut name = with_extension(name, m.format, data);
        if analysis_name(&name).is_none() {
            let (stem, extension) = ModelFormat::split_name(&name).unwrap_or((&name, "step"));
            name = format!("{stem}{ANALYSIS}.{extension}");
        }
        if primary.is_some_and(|first| place_of(first) != place_of(m)) {
            lost.about(
                Kind::Model,
                "the place of {}, which is not that of the first model for analysis",
                &name,
            );
        }
        embed_as(&mut embedded, &name, data, attached);
    }
    embed::write_models(o, &embedded)
}

/// The offset, turn and scale of a model.
fn place_of(m: &Model3d) -> (Point3, [f64; 3], [f64; 3]) {
    (m.offset, m.rotation, m.scale)
}

fn first_analysis(comp: &Component) -> Option<&Model3d> {
    comp.analysis_models
        .iter()
        .find(|m| matches!(&m.source, ModelSource::Embedded { data, .. } if !data.is_empty()))
}

/// The value of the property [`PLACEMENT`], when the reader would not find the models for analysis
/// where they are without it.
fn analysis_placement(comp: &Component, options: &FootprintOptions, form: Form) -> Option<String> {
    if !form.holds_files() {
        return None;
    }
    let first = first_analysis(comp)?;
    // An in-place patch keeps original links, even hidden embedded models
    // whose data was not read. A new file inherits only from a saved link.
    let shown = if form.in_place {
        comp.models.first()
    } else {
        attachments(comp, options, form)
            .find(|(_, link)| matches!(link, Attachment::Path(_) | Attachment::Embed(..)))
            .map(|(model, _)| model)
    };
    let inherited = shown.map_or_else(|| place_of(&Model3d::from_path("")), place_of);
    if place_of(first) == inherited {
        return None;
    }
    let (offset, rotate, scale) = place_of(first);
    let three = |v: [String; 3]| v.join(" ");
    Some(format!(
        "offset {} rotate {} scale {}",
        three([offset.x, offset.y, offset.z].map(mm)),
        three(rotate.map(|angle| num(-angle))),
        three(scale.map(num))
    ))
}

/// `name`, with the extension of `format` when its own does not stand for that: KiCad and the
/// reader tell the format of a stored model by its name.
fn with_extension(name: &str, format: ModelFormat, data: &[u8]) -> String {
    let is_packed = data.starts_with(b"\x1f\x8b") || data.starts_with(b"PK\x03\x04");
    let extension = match format {
        ModelFormat::Step if is_packed => "stpz",
        ModelFormat::Step => "step",
        ModelFormat::Iges => "igs",
        ModelFormat::Wrl => "wrl",
        ModelFormat::Gltf if data.starts_with(b"glTF") => "glb",
        ModelFormat::Gltf => "gltf",
        ModelFormat::Stl => "stl",
        ModelFormat::Obj => "obj",
        ModelFormat::Extruded | ModelFormat::Unknown => return name.to_owned(),
    };
    // KiCad unpacks STEP by name. A plain STEP suffix would also cause the
    // writer to pad the compressed bytes with line ends.
    let is_known = ModelFormat::split_name(name).is_some_and(|(_, end)| {
        if format != ModelFormat::Step {
            return ModelFormat::from_path(name) == format;
        }
        let is = |ext: &str| end.eq_ignore_ascii_case(ext);
        is("stpz") || is("step.gz") || is("stp.gz") || !is_packed && (is("step") || is("stp"))
    });
    if is_known {
        name.to_owned()
    } else {
        format!("{name}.{extension}")
    }
}

/// A file that a rendering model names cannot also be a model for analysis,
/// even when the bytes match.
fn embed_as<'a>(
    table: &mut Vec<(String, &'a [u8])>,
    name: &str,
    data: &'a [u8],
    reserved: usize,
) -> String {
    let unique = crate::embedded::available_name(name, |candidate| {
        table
            .iter()
            .enumerate()
            .any(|(i, (existing, other))| existing == candidate && (i < reserved || *other != data))
    });
    if table.iter().any(|(existing, _)| existing == &unique) {
        return unique;
    }
    table.push((unique.clone(), data));
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embeds_models_the_reader_finds() {
        let data: std::sync::Arc<[u8]> = b"ISO-10303-21;\nEND-ISO-10303-21;\n".to_vec().into();
        let mut b = Board::default();
        b.components.push(Component {
            footprint: "TEST".into(),
            models: vec![Model3d {
                source: ModelSource::Embedded {
                    name: "TEST.step".into(),
                    data: data.clone(),
                },
                format: ModelFormat::Step,
                ..Model3d::from_path("")
            }],
            ..Component::default()
        });
        let options = FootprintOptions {
            embed_models: true,
            ..FootprintOptions::default()
        };
        let text = footprint(&b, &options).unwrap().text;
        assert!(text.contains("(model \"kicad-embed://TEST.step\""));
        let d = crate::read_footprint("t.kicad_mod", &text).unwrap();
        let ModelSource::Embedded { name, data: read } =
            &d.footprints[0].components[0].models[0].source
        else {
            panic!("{text}");
        };
        assert_eq!(name, "TEST.step");
        assert!(read.starts_with(&data));
    }

    #[test]
    fn writes_what_the_reader_reads_back() {
        let mut b = Board::default();
        b.components.push(Component {
            designator: "REF**".into(),
            value: "TEST".into(),
            footprint: "TEST".into(),
            height: Some(1_500_000),
            ..Component::default()
        });
        b.pads.push(Pad {
            component: Some(0),
            number: "1".into(),
            position: Point::from_mm(-1.5, 0.635),
            shape: PadShape::RoundRect {
                corner_radius: 150_000,
            },
            size: Size {
                width: 1_950_000,
                height: 600_000,
            },
            copper: Some(LayerSpan {
                from: Layer::TOP_COPPER,
                to: Layer::TOP_COPPER,
            }),
            mask: [true, false],
            paste: [true, false],
            ..Pad::default()
        });
        b.pads.push(Pad {
            component: Some(0),
            number: "2".into(),
            kind: PadKind::ThroughHole,
            position: Point::from_mm(1.0, -2.0),
            shape: PadShape::Circle,
            size: Size {
                width: 600_000,
                height: 600_000,
            },
            drill: Some(Drill {
                diameter: 300_000,
                plated: true,
                ..Default::default()
            }),
            mask: [true, true],
            ..Pad::default()
        });
        let text = footprint(&b, &FootprintOptions::default()).unwrap().text;
        assert!(!text.contains("(height"), "KiCad 9 refuses the token");
        let d = crate::read_footprint("t.kicad_mod", &text).unwrap();
        let fp = &d.footprints[0];
        assert_eq!(fp.components[0].footprint, "TEST");
        assert_eq!(fp.pads.len(), 2);
        assert_eq!(fp.pads[0].position, b.pads[0].position);
        assert_eq!(fp.pads[0].size, b.pads[0].size);
        assert_eq!(fp.pads[0].shape, b.pads[0].shape);
        assert_eq!(fp.pads[0].paste, [true, false]);
        assert_eq!(fp.pads[1].position, b.pads[1].position);
        assert_eq!(fp.pads[1].drill.map(|d| d.diameter), Some(300_000));
    }
}
