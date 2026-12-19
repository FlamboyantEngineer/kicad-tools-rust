//! KiCad dimensions, targets and tables, drawn as the ordinary lines, circles and texts KiCad
//! plots for them on their layer.

use ecad_model::board::{ComponentId, Graphic, TextRole};
use ecad_model::geometry::{Coord, Point, Shape, Stroke, Text};
use ecad_model::layer::Layer;

use super::{BoardReader, DEFAULT_LINE_WIDTH, SKIPPED};
use crate::common::{self, Placement};
use crate::sexpr::Node;

/// Half the opening of a dimension arrowhead (`s_arrowAngle`).
const ARROW_ANGLE: f64 = 27.5;
/// KiCad's default dimension line thickness, 0.2 mm.
const DEFAULT_THICKNESS: f64 = 0.2;
/// KiCad's default arrow length, 50 mil.
const DEFAULT_ARROW_LENGTH: f64 = 1.27;
/// Inward arrows have a tail this many times the arrow length.
const INWARD_TAIL_RATIO: f64 = 2.0;

/// A point or vector in the file's frame: millimetres, Y down.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct V(f64, f64);

impl V {
    fn add(self, o: V) -> V {
        V(self.0 + o.0, self.1 + o.1)
    }

    fn sub(self, o: V) -> V {
        V(self.0 - o.0, self.1 - o.1)
    }

    fn scale(self, k: f64) -> V {
        V(self.0 * k, self.1 * k)
    }

    fn norm(self) -> f64 {
        self.0.hypot(self.1)
    }

    /// The vector with length `len` (KiCad's `Resize`); a zero vector stays zero.
    fn resize(self, len: f64) -> V {
        let n = self.norm();
        if n > 0.0 {
            self.scale(len / n)
        } else {
            V(0.0, 0.0)
        }
    }

    /// The angle of the vector in the file frame, degrees (`EDA_ANGLE(vector)`).
    fn angle(self) -> f64 {
        self.1.atan2(self.0).to_degrees()
    }

    /// A vector of length `len` at file-frame angle `deg`.
    fn polar(len: f64, deg: f64) -> V {
        let (s, c) = deg.to_radians().sin_cos();
        V(len * c, len * s)
    }

    fn model(self) -> Point {
        Point::new(common::board_mm(self.0), -common::board_mm(self.1))
    }
}

/// Reads `(xy x y)` number `i` of a `(pts …)` child.
fn pt(n: &Node, i: usize) -> Option<V> {
    let xy = n.child("pts")?.lists().filter(|c| c.is("xy")).nth(i)?;
    Some(V(xy.arg_f64(0)?, xy.arg_f64(1)?))
}

/// A number in millimetres, if finite.
fn num(n: Option<&Node>, name: &str) -> Option<f64> {
    n?.number(name).filter(|v| v.is_finite())
}

/// The box KiCad knocks dimension lines out of around the text (`GetTextBox` inflated), in
/// the model frame: centre, half sizes along and across the text, and the text angle.
#[derive(Debug, Clone, Copy)]
struct TextBox {
    centre: (f64, f64),
    half: (f64, f64),
    angle: f64,
}

impl TextBox {
    /// Estimates the box of a centred stroke text: KiCad's string extent (advances, plus a
    /// 17 % fudge on the height), grown by half the text width along and by `grow_pen` times
    /// the pen across. The advances are the model's average stroke-font advance, so the box
    /// is an estimate.
    fn of(t: &Text, grow_pen: f64) -> Option<TextBox> {
        let chars = t.text.lines().map(|l| l.chars().count()).max()?;
        if chars == 0 {
            return None;
        }
        let w = t.style.width as f64;
        let h = t.style.height as f64;
        let pen = if t.style.thickness > 0 {
            t.style.thickness as f64
        } else {
            w.min(h) / 8.0
        };
        let advance = ecad_model::geometry::FontFamily::Stroke.advance_ratio();
        let extent_x = chars as f64 * w * advance + pen;
        let extent_y = (h + pen) * 1.17;
        Some(TextBox {
            centre: (t.position.x as f64, t.position.y as f64),
            half: (
                extent_x / 2.0 + w / 2.0,
                (extent_y / 2.0 + grow_pen * pen).max(0.0),
            ),
            angle: t.rotation,
        })
    }

    /// A model point in the box's own frame.
    fn local(&self, p: Point) -> (f64, f64) {
        let (s, c) = self.angle.to_radians().sin_cos();
        let (dx, dy) = (p.x as f64 - self.centre.0, p.y as f64 - self.centre.1);
        (dx * c + dy * s, -dx * s + dy * c)
    }

    /// The parameter range `[t0, t1]` of segment `a`–`b` inside the box, if any.
    fn clip(&self, a: Point, b: Point) -> Option<(f64, f64)> {
        let (ax, ay) = self.local(a);
        let (bx, by) = self.local(b);
        let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
        for (p, d, h) in [(ax, bx - ax, self.half.0), (ay, by - ay, self.half.1)] {
            if d.abs() < 1e-12 {
                if p.abs() > h {
                    return None;
                }
                continue;
            }
            let (mut e0, mut e1) = ((-h - p) / d, (h - p) / d);
            if e0 > e1 {
                std::mem::swap(&mut e0, &mut e1);
            }
            t0 = t0.max(e0);
            t1 = t1.min(e1);
            if t0 > t1 {
                return None;
            }
        }
        Some((t0, t1))
    }

    /// The four corners in the model frame.
    fn corners(&self) -> Vec<Point> {
        let (s, c) = self.angle.to_radians().sin_cos();
        let (hx, hy) = self.half;
        [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)]
            .into_iter()
            .map(|(x, y)| {
                Point::from_f64(self.centre.0 + x * c - y * s, self.centre.1 + x * s + y * c)
            })
            .collect()
    }
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point::from_f64(
        a.x as f64 + (b.x - a.x) as f64 * t,
        a.y as f64 + (b.y - a.y) as f64 * t,
    )
}

/// The lines of one dimension, as KiCad's `updateGeometry` builds them.
#[derive(Default)]
struct Lines {
    shapes: Vec<Shape>,
}

impl Lines {
    fn line(&mut self, a: Point, b: Point) {
        if a != b {
            self.shapes.push(Shape::Line { start: a, end: b });
        }
    }

    fn seg(&mut self, a: V, b: V) {
        self.line(a.model(), b.model());
    }

    /// A segment with the part inside `knockout` left out (`CollectKnockedOutSegments`).
    fn knocked_out(&mut self, a: V, b: V, knockout: Option<&TextBox>) {
        let (a, b) = (a.model(), b.model());
        match knockout.and_then(|k| k.clip(a, b)) {
            None => self.line(a, b),
            Some((t0, t1)) => {
                if t0 > 0.0 {
                    self.line(a, lerp(a, b, t0));
                }
                if t1 < 1.0 {
                    self.line(lerp(a, b, t1), b);
                }
            }
        }
    }

    /// An arrowhead at `at` opening towards file-frame angle `deg`, with a tail of `tail`
    /// (`drawAnArrow`).
    fn arrow(&mut self, at: V, deg: f64, length: f64, tail: f64) {
        if tail > 0.0 {
            self.seg(at, at.add(V::polar(tail, deg)));
        }
        self.seg(at, at.add(V::polar(length, deg + ARROW_ANGLE)));
        self.seg(at, at.add(V::polar(length, deg - ARROW_ANGLE)));
    }
}

/// The geometry of a KiCad 6+ dimension (`(type …)`), with `text` its text in the model frame.
fn dimension_lines(n: &Node, text: Option<&Text>) -> Option<Lines> {
    let kind = n.child("type").and_then(|t| t.arg_str(0))?;
    let style = n.child("style");
    let arrow_length = num(style, "arrow_length").unwrap_or(DEFAULT_ARROW_LENGTH);
    let extension_offset = num(style, "extension_offset").unwrap_or(0.0);
    let inward = style
        .and_then(|s| s.value("arrow_direction"))
        .is_some_and(|d| d == "inward");
    let start = pt(n, 0)?;
    let end = pt(n, 1).unwrap_or(start);
    let mut lines = Lines::default();
    let tail = if inward {
        arrow_length * INWARD_TAIL_RATIO
    } else {
        0.0
    };
    let box_with = |grow_pen: f64| text.and_then(|t| TextBox::of(t, grow_pen));
    match kind {
        "aligned" | "orthogonal" => {
            let height = n.number("height").filter(|h| h.is_finite()).unwrap_or(0.0);
            let extension_height = num(style, "extension_height")
                .unwrap_or(arrow_length * ARROW_ANGLE.to_radians().sin());
            let sign = if height > 0.0 {
                1.0
            } else if height < 0.0 {
                -1.0
            } else {
                0.0
            };
            let (bar_start, bar_end);
            if kind == "aligned" {
                let d = end.sub(start);
                let ext = if height > 0.0 {
                    V(-d.1, d.0)
                } else {
                    V(d.1, -d.0)
                };
                let ext_len = height.abs() - extension_offset + extension_height;
                for p in [start, end] {
                    let s = p.add(ext.resize(extension_offset));
                    lines.seg(s, s.add(ext.resize(ext_len)));
                }
                let bar = ext.resize(height).scale(sign);
                bar_start = start.add(bar);
                bar_end = end.add(bar);
            } else {
                let horizontal = n.number("orientation").unwrap_or(0.0) == 0.0;
                let ext = if horizontal {
                    V(0.0, height)
                } else {
                    V(height, 0.0)
                };
                let ext_len = height.abs() - extension_offset + extension_height;
                let s = start.add(ext.resize(extension_offset));
                lines.seg(s, s.add(ext.resize(ext_len)));
                bar_start = start.add(ext.resize(height).scale(sign));
                bar_end = if horizontal {
                    V(end.0, bar_start.1)
                } else {
                    V(bar_start.0, end.1)
                };
                let ext2 = if horizontal {
                    V(0.0, end.1 - bar_end.1)
                } else {
                    V(end.0 - bar_end.0, 0.0)
                };
                let ext2_len = ext2.norm() - extension_offset + extension_height;
                let s = bar_end.sub(ext2.resize(extension_height));
                lines.seg(s, s.add(ext2.resize(ext2_len)));
            }
            let grow = if kind == "aligned" { -1.0 } else { 1.0 };
            lines.knocked_out(bar_start, bar_end, box_with(grow).as_ref());
            let angle = bar_end.sub(bar_start).angle();
            if inward {
                lines.arrow(bar_start, angle + 180.0, arrow_length, tail);
                lines.arrow(bar_end, angle, arrow_length, tail);
            } else {
                lines.arrow(bar_start, angle, arrow_length, 0.0);
                lines.arrow(bar_end, angle + 180.0, arrow_length, 0.0);
            }
        }
        "leader" => {
            let frame = style.and_then(|s| s.number("text_frame")).unwrap_or(0.0) as i64;
            let tb = box_with(2.0);
            let first = end.sub(start);
            let from = start.add(first.resize(extension_offset));
            let (m_start, m_end) = (start.model(), end.model());
            let text_pos = text.map(|t| t.position);
            // Where a segment first meets the text frame, from its start.
            let meet = |a: Point, b: Point| -> Option<Point> {
                let tb = tb.as_ref()?;
                if frame == 2 {
                    circle_hit(a, b, tb.centre, tb.half.0)
                } else {
                    tb.clip(a, b).filter(|r| r.0 > 0.0).map(|r| lerp(a, b, r.0))
                }
            };
            let arrow_end = meet(m_start, m_end);
            lines.line(from.model(), arrow_end.unwrap_or(m_end));
            lines.arrow(start, first.angle(), arrow_length, 0.0);
            if let (Some(tb), Some(t)) = (tb.as_ref(), text)
                && !t.text.is_empty()
            {
                match frame {
                    1 | 3 => {
                        let c = tb.corners();
                        for i in 0..4 {
                            lines.line(c[i], c[(i + 1) % 4]);
                        }
                    }
                    2 => lines.shapes.push(Shape::Circle {
                        center: Point::from_f64(tb.centre.0, tb.centre.1),
                        radius: tb.half.0.round() as Coord,
                    }),
                    _ => {}
                }
            }
            if arrow_end.is_none()
                && let Some(tp) = text_pos
                && let Some(hit) = meet(m_end, tp)
            {
                lines.line(m_end, hit);
            }
        }
        "center" => {
            let arm = end.sub(start);
            let turned = V(arm.1, -arm.0);
            lines.seg(start.sub(arm), start.add(arm));
            lines.seg(start.sub(turned), start.add(turned));
        }
        "radial" => {
            let arm = V(0.0, arrow_length);
            lines.seg(start.sub(arm), start.add(arm));
            let arm = V(arrow_length, 0.0);
            lines.seg(start.sub(arm), start.add(arm));
            let leader = n
                .number("leader_length")
                .filter(|l| l.is_finite())
                .unwrap_or(arrow_length * 3.0);
            let radial = end.sub(start).resize(leader);
            let knee = end.add(radial);
            let tb = box_with(1.0);
            lines.knocked_out(end, knee, tb.as_ref());
            if let Some(t) = text {
                let tp = t.position;
                let (k, a) = (knee.model(), tp);
                match tb.as_ref().and_then(|b| b.clip(k, a)) {
                    None => lines.line(k, a),
                    Some((t0, _)) if t0 > 0.0 => lines.line(k, lerp(k, a, t0)),
                    Some(_) => {}
                }
            }
            lines.arrow(end, radial.angle(), arrow_length, 0.0);
        }
        _ => return None,
    }
    Some(lines)
}

/// Where segment `a`–`b` first crosses the circle of `radius` about `centre` (model frame).
fn circle_hit(a: Point, b: Point, centre: (f64, f64), radius: f64) -> Option<Point> {
    let (ax, ay) = (a.x as f64 - centre.0, a.y as f64 - centre.1);
    let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
    let qa = dx * dx + dy * dy;
    if qa == 0.0 {
        return None;
    }
    let qb = 2.0 * (ax * dx + ay * dy);
    let qc = ax * ax + ay * ay - radius * radius;
    let disc = qb * qb - 4.0 * qa * qc;
    if disc < 0.0 {
        return None;
    }
    let root = disc.sqrt();
    [(-qb - root) / (2.0 * qa), (-qb + root) / (2.0 * qa)]
        .into_iter()
        .find(|t| (0.0..=1.0).contains(t))
        .map(|t| lerp(a, b, t))
}

impl BoardReader<'_> {
    /// Pushes stroked lines and circles on `layer`.
    fn push_lines(
        &mut self,
        shapes: Vec<Shape>,
        layer: Layer,
        width: Coord,
        component: Option<ComponentId>,
    ) {
        for shape in shapes {
            self.board.graphics.push(Graphic {
                layer,
                shape,
                stroke: Stroke {
                    width,
                    ..Stroke::default()
                },
                filled: false,
                component,
                net: None,
                clear: false,
                keepout: None,
            });
        }
    }

    /// A dimension: its text as written (the file stores the computed value, position and
    /// angle) and its lines. KiCad keeps dimensions in board coordinates, also inside
    /// footprints. KiCad 5 dimensions store every line; later ones are rebuilt from their
    /// points and style as KiCad does. The knock-out around the text uses an estimate of the
    /// text's width.
    pub(super) fn read_dimension(&mut self, n: &Node, component: Option<ComponentId>) {
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        let text_node = n.child("gr_text");
        let text = text_node.map(|t| {
            let raw = self.overbars(t.arg_str(0).unwrap_or(""));
            common::text(t, &raw, self.version)
        });
        if let Some(t) = text_node {
            self.read_text(t, component, Placement::default(), TextRole::Plain, None);
        }
        if let Some(w) = n.child("width") {
            // KiCad 5: `(dimension value (width w) … (feature1 (pts …)) (crossbar (pts …))
            // (arrow1a (pts …)) …)`, every line stored.
            let width = common::board_mm(w.arg_f64(0).unwrap_or(DEFAULT_THICKNESS));
            let shapes: Vec<Shape> = [
                "feature1", "feature2", "crossbar", "arrow1a", "arrow1b", "arrow2a", "arrow2b",
            ]
            .into_iter()
            .filter_map(|name| {
                let c = n.child(name)?;
                let (a, b) = (pt(c, 0)?, pt(c, 1)?);
                (a != b).then(|| Shape::Line {
                    start: a.model(),
                    end: b.model(),
                })
            })
            .collect();
            self.push_lines(shapes, layer, width, component);
            return;
        }
        let Some(lines) = dimension_lines(n, text.as_ref()) else {
            self.note(SKIPPED, "dimension without type or points");
            return;
        };
        let width =
            common::board_mm(num(n.child("style"), "thickness").unwrap_or(DEFAULT_THICKNESS))
                .max(0);
        self.push_lines(lines.shapes, layer, width, component);
    }

    /// A layer-alignment target: a cross (`plus`) or a turned cross (`x`) and a circle, as
    /// `PCB_PAINTER::draw( PCB_TARGET )` draws them.
    pub(super) fn read_target(&mut self, n: &Node) {
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        let (centre, _) = common::at(n);
        let size = common::length(n, "size").unwrap_or(5_000_000).max(0) as f64;
        let width = common::length(n, "width")
            .unwrap_or(DEFAULT_LINE_WIDTH)
            .max(0);
        let x = n.arg_str(0) == Some("x");
        let (arm, radius, turn) = if x {
            (2.0 * size / 3.0, size / 2.0, 45.0)
        } else {
            (size / 2.0, size / 3.0, 0.0)
        };
        let p = |dx: f64, dy: f64| (centre + Point::from_f64(dx, dy)).rotated(centre, turn);
        let shapes = vec![
            Shape::Line {
                start: p(-arm, 0.0),
                end: p(arm, 0.0),
            },
            Shape::Line {
                start: p(0.0, -arm),
                end: p(0.0, arm),
            },
            Shape::Circle {
                center: centre,
                radius: radius.round() as Coord,
            },
        ];
        self.push_lines(shapes, layer, width, None);
    }

    /// A table: each cell as a text box, then the outer border, the header line and the row
    /// and column separators that the table enables (all by default).
    pub(super) fn read_table(
        &mut self,
        n: &Node,
        component: Option<ComponentId>,
        place: Placement,
    ) {
        let Some(layer) = self.layer_or_note(n) else {
            return;
        };
        let setting = |group: &str, key: &str| {
            n.child(group)
                .and_then(|g| g.child(key))
                .is_none_or(|c| !matches!(c.arg_str(0), Some("no" | "false")))
        };
        let (external, header) = (setting("border", "external"), setting("border", "header"));
        let (rows, cols) = (setting("separators", "rows"), setting("separators", "cols"));
        let width_of = |group: &str| {
            n.child(group)
                .map(common::stroke)
                .map(|s| s.width)
                .filter(|&w| w > 0)
                .unwrap_or(DEFAULT_LINE_WIDTH)
        };
        let (border, separator) = (width_of("border"), width_of("separators"));
        let mut cells: Vec<(Point, Point)> = Vec::new();
        let table_cells: Vec<&Node> = n
            .child("cells")
            .into_iter()
            .flat_map(|c| c.children("table_cell"))
            .collect();
        for cell in table_cells {
            // Cells covered by a neighbour's span are not drawn.
            if cell.child("span").is_some_and(|s| {
                s.arg_f64(0).is_some_and(|c| c < 1.0) || s.arg_f64(1).is_some_and(|r| r < 1.0)
            }) {
                continue;
            }
            if let Some(corners) = self.read_text_box(cell, component, place, Some(layer))
                && !corners.is_empty()
            {
                let min = Point::new(
                    corners.iter().map(|p| p.x).min().unwrap_or_default(),
                    corners.iter().map(|p| p.y).min().unwrap_or_default(),
                );
                let max = Point::new(
                    corners.iter().map(|p| p.x).max().unwrap_or_default(),
                    corners.iter().map(|p| p.y).max().unwrap_or_default(),
                );
                cells.push((min, max));
            }
        }
        let Some(left) = cells.iter().map(|c| c.0.x).min() else {
            return;
        };
        let top = cells.iter().map(|c| c.1.y).max().unwrap_or_default();
        let right = cells.iter().map(|c| c.1.x).max().unwrap_or_default();
        let bottom = cells.iter().map(|c| c.0.y).min().unwrap_or_default();
        let mut separators = Vec::new();
        let mut borders = Vec::new();
        for &(min, max) in &cells {
            // Y up: a cell's top edge is `max.y`, the table's first row is at `top`.
            if rows && max.y < top {
                separators.push(Shape::Line {
                    start: Point::new(min.x, max.y),
                    end: max,
                });
            } else if header && !rows && max.y == top && min.y > bottom {
                borders.push(Shape::Line {
                    start: min,
                    end: Point::new(max.x, min.y),
                });
            }
            if cols && min.x > left {
                separators.push(Shape::Line {
                    start: min,
                    end: Point::new(min.x, max.y),
                });
            }
        }
        if external {
            borders.push(Shape::Rect {
                min: Point::new(left, bottom),
                max: Point::new(right, top),
                corner_radius: 0,
            });
        }
        self.push_lines(separators, layer, separator, component);
        self.push_lines(borders, layer, border, component);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_box_knocks_out_the_middle_of_a_segment() {
        let b = TextBox {
            centre: (0.0, 0.0),
            half: (10.0, 2.0),
            angle: 0.0,
        };
        let (t0, t1) = b.clip(Point::new(-20, 0), Point::new(20, 0)).unwrap();
        assert!(
            (t0 - 0.25).abs() < 1e-9 && (t1 - 0.75).abs() < 1e-9,
            "{t0} {t1}"
        );
        assert!(b.clip(Point::new(-20, 5), Point::new(20, 5)).is_none());
    }
}
