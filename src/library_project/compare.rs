//! Whether two footprints are the same, but for what differs from one saving to the next.

use std::collections::BTreeMap;

use crate::library::{ExtractOptions, LibraryError, Pick, extract_footprint};
use crate::sexpr::{Node, parse, root_keyword, root_lists};
use crate::write::quote;

/// What of two footprints differs, by what it is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct FootprintDifference {
    /// Lines, arcs, texts that are no field, and other drawing.
    pub drawing: bool,
    /// The 3D models and how they are placed.
    pub models: bool,
    /// The pads.
    pub pads: bool,
    /// Attributes, layer, clearances and all else.
    pub settings: bool,
    /// Fields, texts, the description and the keywords.
    pub texts: bool,
    /// Zones and rule areas.
    pub zones: bool,
}

impl FootprintDifference {
    /// The parts that differ by their names, such as `pads`, in the order of the alphabet.
    pub fn parts(self) -> Vec<&'static str> {
        let all = [
            ("drawing", self.drawing),
            ("models", self.models),
            ("pads", self.pads),
            ("settings", self.settings),
            ("texts", self.texts),
            ("zones", self.zones),
        ];
        let differ = all.into_iter().filter(|(_, differs)| *differs);
        differ.map(|(name, _)| name).collect()
    }

    /// Whether nothing differs.
    pub fn is_none(self) -> bool {
        self == Self::default()
    }
}

/// What differs from one saving to the next.
fn is_of_saving(node: &Node) -> bool {
    const SKIPPED: [&str; 6] = [
        "uuid",
        "tstamp",
        "tedit",
        "version",
        "generator",
        "generator_version",
    ];
    node.head().is_some_and(|h| SKIPPED.contains(&h))
}

/// A list in one spelling, without what differs from one saving to the next.
pub(super) fn write_plain(node: &Node, out: &mut String) {
    match node {
        Node::List(_) if is_of_saving(node) => {}
        Node::List(items) => {
            out.push('(');
            // A place without an angle has none of 0 degrees.
            let is_level = node.is("at") && items.len() == 4 && node.arg_f64(2) == Some(0.0);
            for item in items.iter().take(if is_level { 3 } else { items.len() }) {
                write_plain(item, out);
            }
            out.push(')');
        }
        Node::Atom(_) if node.as_f64().is_some() => {
            // The sum makes one zero of 0 and -0.
            *out += &((node.as_f64().unwrap_or_default() + 0.0).to_string() + " ");
        }
        Node::Atom(a) => out.extend([*a, " "]),
        Node::Str(s) => out.extend([&quote(s), " "]),
    }
}

/// Whether it is a field, which a board can change and move.
fn is_field(node: &Node) -> bool {
    let old = |n: &Node| matches!(n.arg_str(0), Some("reference" | "value"));
    node.is("property") || (node.is("fp_text") && old(node))
}

/// The content of a footprint by what it is about.
fn content(
    text: &str,
    with_fields: bool,
) -> Result<BTreeMap<&'static str, Vec<String>>, LibraryError> {
    let root = parse(text)?;
    let mut out: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let counts = |n: &&Node| !is_of_saving(n) && (with_fields || !is_field(n));
    for node in root.lists().filter(counts) {
        let about = match node.head().unwrap_or_default() {
            "pad" => "pads",
            "model" => "models",
            "property" | "fp_text" | "descr" | "tags" => "texts",
            head if head.starts_with("fp_") => "drawing",
            "zone" => "zones",
            _ => "settings",
        };
        let mut text = String::new();
        write_plain(node, &mut text);
        out.entry(about).or_default().push(text);
    }
    for list in out.values_mut() {
        list.sort();
    }
    Ok(out)
}

/// Compares two `.kicad_mod` files. Ids, the program's version, the order of items and the spelling of numbers do
/// not count, nor does the footprint's name.
///
/// ```
/// use kicad_tools::library_project::compare_footprints;
///
/// let library = r#"(footprint "A" (version 1) (pad "1" smd rect (at 1 0) (size 1 1)))"#;
/// let saved = r#"(footprint "A" (version 2) (pad "1" smd rect (at 1.0 0) (size 1 1) (uuid "x")))"#;
/// assert!(compare_footprints(library, saved)?.is_none());
/// let moved = compare_footprints(library, &library.replace("(at 1 0)", "(at 2 0)"))?;
/// assert_eq!(moved.parts(), ["pads"]);
/// # Ok::<(), kicad_tools::library::LibraryError>(())
/// ```
///
/// # Errors
/// When one of them is not well-formed.
pub fn compare_footprints(a: &str, b: &str) -> Result<FootprintDifference, LibraryError> {
    Ok(difference(&content(a, true)?, &content(b, true)?))
}

fn difference(
    a: &BTreeMap<&str, Vec<String>>,
    b: &BTreeMap<&str, Vec<String>>,
) -> FootprintDifference {
    let differs = |part: &str| a.get(part) != b.get(part);
    FootprintDifference {
        drawing: differs("drawing"),
        models: differs("models"),
        pads: differs("pads"),
        settings: differs("settings"),
        texts: differs("texts"),
        zones: differs("zones"),
    }
}

/// Compares a footprint on the `.kicad_pcb` board `text` with `library`, the `.kicad_mod` file it should come
/// from: whether the one on the board still is what the library has. Its place, side, nets and fields belong to the
/// board and do not count.
///
/// # Errors
/// When a text is not what it should be, the board has no such footprint, or it cannot be taken out of the board.
pub fn compare_placed_footprint(
    text: &str,
    footprint: Pick<'_>,
    library: &str,
) -> Result<FootprintDifference, LibraryError> {
    // The library's goes on a board too, so that both lose the same.
    let head = root_keyword(library);
    if head != "footprint" && head != "module" {
        return Err(LibraryError::WrongFile {
            expected: "footprint",
            found: head.to_owned(),
        });
    }
    let version = |text: &str| -> Result<String, LibraryError> {
        let lists = root_lists(text)?.lists.into_iter();
        let mut version = lists.filter(|(_, n)| n.is("version"));
        let version = version.next().and_then(|(range, _)| text.get(range));
        Ok(version.unwrap_or_default().to_owned())
    };
    let board = format!("(kicad_pcb {}\n{library}\n)", version(library)?);
    let options = ExtractOptions {
        name: Some("compared"),
        ..ExtractOptions::default()
    };
    let name = parse(library)?.arg_str(0).unwrap_or_default().to_owned();
    let ours = extract_footprint(text, footprint, &options)?;
    let theirs = extract_footprint(&board, Pick::Name(&name), &options)?;
    let (ours, theirs) = (content(&ours.text, false)?, content(&theirs.text, false)?);
    Ok(difference(&ours, &theirs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparing_ignores_ids_and_spelling() {
        let a = "(footprint \"A\" (version 1) (uuid \"1\") (pad \"1\" smd rect (at 1.0 0)) (pad \"2\" smd rect (at 2 0)) (fp_line (start 0 0)))";
        let same = "(footprint A (generator x) (pad \"2\" smd rect (at 2 0.00) (tstamp 3))\n(pad \"1\" smd rect (at 1 -0))(fp_line (start 0 0)))";
        assert!(compare_footprints(a, same).unwrap().is_none());
        let other = "(footprint A (pad \"1\" smd rect (at 1 0)) (fp_line (start 0 0)))";
        assert_eq!(compare_footprints(a, other).unwrap().parts(), ["pads"]);
        assert!(compare_footprints(a, "(footprint").is_err());
    }
}
