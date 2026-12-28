//! Moves a footprint of a board with everything in it, in its text.
//!
//! What is in a footprint has places relative to it, but for a few things that a file states for the whole board: the
//! angles of pads and texts, and the points of zones and dimensions.

use std::ops::Range;

use ecad_model::geometry::{Point, normalize_degrees};

use super::editor::{in_range, inside};
use crate::common;
use crate::pcb::{FIRST_FP_AFFINE_TRANSFORM, FOOTPRINT_SETTINGS, footprint_placement};
use crate::sexpr::{Node, RootLists};
use crate::write::patch::{Edits, with_line};
use crate::write::{decimal, xy};

/// Items with places and angles relative to the footprint.
const RELATIVE: [&str; 12] = [
    "fp_line",
    "fp_arc",
    "fp_circle",
    "fp_rect",
    "fp_poly",
    "fp_curve",
    "fp_ellipse",
    "fp_ellipse_arc",
    "fp_text_box",
    "table",
    "image",
    "point",
];

/// The turn and the shift of a footprint on the board.
struct Motion {
    from: Point,
    to: Point,
    /// Degrees counterclockwise, at least 0 and less than 360.
    turn: f64,
}

impl Motion {
    fn apply(&self, p: Point) -> Point {
        (p - self.from).rotated(Point::ZERO, self.turn) + self.to
    }
}

/// The edits of one footprint.
struct Mover<'a, 't> {
    text: &'t str,
    motion: Motion,
    edits: &'a mut Edits,
}

/// Puts the footprint at `range` to a place and an angle. Gives why it cannot be moved.
pub(super) fn place(
    text: &str,
    range: &Range<usize>,
    version: u64,
    (position, rotation): (Point, f64),
    edits: &mut Edits,
) -> Result<(), String> {
    let node = crate::sexpr::parse(&text[range.clone()]).map_err(|e| e.to_string())?;
    let has_at = node.child("at").is_some();
    if !has_at && node.child("transform").is_none() {
        return Err("the footprint lacks a placement (at or transform)".to_owned());
    }
    let old = footprint_placement(&node);
    let mut mover = Mover {
        text,
        motion: Motion {
            from: old.origin,
            to: position,
            turn: normalize_degrees(rotation - old.rotation),
        },
        edits,
    };
    mover.footprint(range, version, has_at)
}

impl<'t> Mover<'_, 't> {
    fn footprint(
        &mut self,
        range: &Range<usize>,
        version: u64,
        has_at: bool,
    ) -> Result<(), String> {
        for (range, node) in self.inside(range)?.lists {
            let head = node.head().unwrap_or("");
            match head {
                "at" => self.origin(&range)?,
                "transform" if !has_at => self.transform(&range)?,
                "pad" if self.motion.turn != 0.0 && node.child("at").is_none() => {
                    return Err("a pad lacks the placement (at) that holds its angle".to_owned());
                }
                "pad" => self.turn_child(&range)?,
                "property" | "fp_text" => {
                    self.turn_child(&range)?;
                    self.drop_drawn_text(&range)?;
                }
                "fp_text_box" | "table" => self.drop_drawn_text(&range)?,
                "zone" => self.zone(&range, version)?,
                "dimension" => self.dimension(&range, &node)?,
                _ if RELATIVE.contains(&head) || FOOTPRINT_SETTINGS.contains(&head) => {}
                _ if self.motion.turn == 0.0 && head == "barcode" => {}
                _ => return Err(format!("it holds a {head}, which may not move along")),
            }
        }
        Ok(())
    }

    fn inside(&self, range: &Range<usize>) -> Result<RootLists<'t>, String> {
        inside(self.text, range).map_err(|e| e.to_string())
    }

    fn put(&mut self, range: &Range<usize>, new: String) -> Result<(), String> {
        self.edits.put(range, new).map_err(|e| e.to_string())
    }

    /// Writes the place of the footprint itself.
    fn origin(&mut self, at: &Range<usize>) -> Result<(), String> {
        let to = self.motion.to;
        self.set_place(at, to)?;
        self.turn_angle(at)
    }

    /// The form of KiCad 10.99: `(transform (translate x y) (rotate r) …)`.
    fn transform(&mut self, range: &Range<usize>) -> Result<(), String> {
        let contents = self.inside(range)?;
        let (head, _) = contents.atoms.first().ok_or("missing transform keyword")?;
        let lists = contents.lists;
        let find = |head: &str| lists.iter().find(|(_, n)| n.is(head)).map(|(r, _)| r);
        let to = self.motion.to;
        let start = head.end;
        let end = if let Some(range) = find("translate") {
            self.set_place(range, to)?;
            range.end
        } else {
            self.put(&(start..start), format!(" (translate {})", xy(to)))?;
            start
        };
        if self.motion.turn == 0.0 {
            return Ok(());
        }
        let Some(rotate) = find("rotate") else {
            let turn = degrees(self.motion.turn);
            return self.put(&(end..end), format!(" (rotate {turn})"));
        };
        let atoms = self.inside(rotate)?.atoms;
        let old = atoms.get(1).and_then(|(r, n)| Some((r, n.as_f64()?)));
        let (range, old) = old.ok_or("its angle cannot be read")?;
        self.put(range, degrees(old + self.motion.turn))
    }

    /// Writes the two coordinates of `(at x y …)` and lists like it.
    fn set_place(&mut self, range: &Range<usize>, to: Point) -> Result<(), String> {
        in_range(&[to])?;
        let atoms = self.inside(range)?.atoms;
        let [_, (x, _), (y, _), ..] = &atoms[..] else {
            return Err("its place cannot be read".to_owned());
        };
        let new = xy(to);
        let (new_x, new_y) = new.split_once(' ').unwrap_or((&new, "0"));
        for (range, new) in [(x, new_x), (y, new_y)] {
            if self.text[range.clone()] != *new {
                self.put(range, new.to_owned())?;
            }
        }
        Ok(())
    }

    /// Turns the angle of `(at x y [angle] [unlocked])`.
    fn turn_angle(&mut self, at: &Range<usize>) -> Result<(), String> {
        if self.motion.turn == 0.0 {
            return Ok(());
        }
        let atoms = self.inside(at)?.atoms;
        if let Some((range, old)) = atoms.get(3).and_then(|(r, n)| Some((r, n.as_f64()?))) {
            return self.put(range, degrees(old + self.motion.turn));
        }
        let (y, _) = atoms.get(2).ok_or("its place cannot be read")?;
        self.put(&(y.end..y.end), format!(" {}", degrees(self.motion.turn)))
    }

    /// Turns a pad or a text, which has its place in the footprint and its angle on the board.
    fn turn_child(&mut self, range: &Range<usize>) -> Result<(), String> {
        let lists = self.inside(range)?.lists;
        let at = lists.iter().find(|(_, n)| n.is("at"));
        at.map_or(Ok(()), |(at, _)| self.turn_angle(at))
    }

    /// Drops the outlines that KiCad stores of a text in an outline font. They are for the old place, and it makes
    /// them again.
    fn drop_drawn_text(&mut self, range: &Range<usize>) -> Result<(), String> {
        for (range, node) in self.inside(range)?.lists {
            match node.head() {
                Some("render_cache") => {
                    self.put(&with_line(self.text, &range), String::new())?;
                }
                Some("cells" | "table_cell" | "gr_text") => self.drop_drawn_text(&range)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Moves the points of a zone. Its outline is in the frame of the footprint in new files, its fill never is.
    fn zone(&mut self, range: &Range<usize>, version: u64) -> Result<(), String> {
        for (range, node) in self.inside(range)?.lists {
            match node.head() {
                Some("polygon") if version < FIRST_FP_AFFINE_TRANSFORM => self.points(&range)?,
                Some("filled_polygon" | "fill_segments") => self.points(&range)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Moves every point in a list.
    fn points(&mut self, range: &Range<usize>) -> Result<(), String> {
        for (range, node) in self.inside(range)?.lists {
            match node.head() {
                Some("xy" | "start" | "mid" | "end") => {
                    let to = self.motion.apply(common::xy_at(&node, 0));
                    self.set_place(&range, to)?;
                }
                _ => self.points(&range)?,
            }
        }
        Ok(())
    }

    fn dimension(&mut self, range: &Range<usize>, node: &Node<'_>) -> Result<(), String> {
        if self.motion.turn != 0.0 && node.value("type") == Some("orthogonal") {
            return Err("it holds a dimension along an axis, which cannot be turned".to_owned());
        }
        for (range, node) in self.inside(range)?.lists {
            match node.head() {
                Some("gr_text") => {
                    self.drop_drawn_text(&range)?;
                    let lists = self.inside(&range)?.lists;
                    if let Some((at, node)) = lists.iter().find(|(_, n)| n.is("at")) {
                        let to = self.motion.apply(common::xy_at(node, 0));
                        self.set_place(at, to)?;
                        self.turn_angle(at)?;
                    }
                }
                Some("format" | "style") => {}
                // KiCad 5 has a list of points for each of its lines.
                _ => self.points(&range)?,
            }
        }
        Ok(())
    }
}

/// An angle as KiCad writes it, more than -180 and at most 180.
fn degrees(angle: f64) -> String {
    let angle = normalize_degrees(angle);
    decimal(if angle > 180.0 { angle - 360.0 } else { angle }, 6)
}
