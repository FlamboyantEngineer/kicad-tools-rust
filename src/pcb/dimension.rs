//! Dimensions, alignment targets and tables, drawn as ordinary lines, circles and texts on
//! their layer. What a dimension draws is specified in KT-BOARD-8.

use ecad_model::board::{ComponentId, Graphic, TextRole};
use ecad_model::geometry::{Contour, Coord, Point, Polygon, Shape, Stroke, Text};
use ecad_model::layer::Layer;

use super::{BoardReader, DEFAULT_LINE_WIDTH, SKIPPED};
use crate::common::{self, Placement};
use crate::sexpr::Node;

/// The angle between an arrowhead's direction and each of its strokes, degrees.
const BARB_ANGLE: f64 = 27.5;
/// Line thickness where the style gives none, mm.
const DEFAULT_THICKNESS: f64 = 0.2;
/// Arrow length where the style gives none, 50 mil in mm.
const DEFAULT_ARROW_LENGTH: f64 = 1.27;
/// Length of an inward arrow's tail, in arrow lengths.
const TAIL_LENGTHS: f64 = 2.0;
/// Leader of a radial dimension that gives none, in arrow lengths.
const RADIAL_LEADER_LENGTHS: f64 = 3.0;
/// A point this close to the bar of its dimension lies on it: a tenth of the model's nanometre, mm.
const ON_BAR: f64 = 1e-7;

/// Edges of a table's cells closer than this are one line, nanometres: turning a cell and turning
/// it back rounds its corners.
const TABLE_TOLERANCE: Coord = 1000;

/// A point or a direction in the file's frame: millimetres, Y down.
#[derive(Debug, Clone, Copy, PartialEq)]
struct V {
    x: f64,
    y: f64,
}

impl std::ops::Neg for V {
    type Output = V;

    fn neg(self) -> V {
        V {
            x: -self.x,
            y: -self.y,
        }
    }
}

impl V {
    const RIGHT: V = V { x: 1.0, y: 0.0 };
    const DOWN: V = V { x: 0.0, y: 1.0 };

    /// The point `distance` away along `direction`.
    fn along(self, direction: V, distance: f64) -> V {
        V {
            x: self.x + direction.x * distance,
            y: self.y + direction.y * distance,
        }
    }

    /// The unit vector from here to `to`, if they differ.
    fn towards(self, to: V) -> Option<V> {
        let (x, y) = (to.x - self.x, to.y - self.y);
        let length = x.hypot(y);
        (length > 0.0).then(|| V {
            x: x / length,
            y: y / length,
        })
    }

    /// The vector turned from +X towards +Y by an angle in degrees.
    fn turned(self, degrees: f64) -> V {
        let (sin, cos) = degrees.to_radians().sin_cos();
        V {
            x: self.x * cos - self.y * sin,
            y: self.x * sin + self.y * cos,
        }
    }

    /// How far `to` is from here along the unit vector `axis`.
    fn distance_along(self, axis: V, to: V) -> f64 {
        (to.x - self.x) * axis.x + (to.y - self.y) * axis.y
    }

    fn model(self) -> Point {
        Point::new(common::board_mm(self.x), -common::board_mm(self.y))
    }

    fn from_model(p: Point) -> V {
        V {
            x: p.x as f64 / 1e6,
            y: -p.y as f64 / 1e6,
        }
    }
}

/// Reads `(xy x y)` number `i` of a `(pts …)` child.
fn pt(n: &Node, i: usize) -> Option<V> {
    let xy = n.child("pts")?.lists().filter(|c| c.is("xy")).nth(i)?;
    Some(V {
        x: xy.arg_f64(0)?,
        y: xy.arg_f64(1)?,
    })
}

/// A number in millimetres, if finite.
fn num(n: Option<&Node>, name: &str) -> Option<f64> {
    n?.number(name).filter(|v| v.is_finite())
}

/// The box around a dimension's text that its lines stay out of (KT-BOARD-8.10), in the
/// model frame: centre, half sizes along and across the text, and the text angle.
#[derive(Debug, Clone, Copy)]
struct TextBox {
    centre: (f64, f64),
    half: (f64, f64),
    angle: f64,
}

impl TextBox {
    /// Estimates the box: as long as the longest line's advances with one pen and one text
    /// width more, and 1.17 times the text height and pen across, with `grow_pen` pens more on
    /// both sides. The model's average stroke-font advance stands for the real ones.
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

    /// The pieces of segment `a`–`b` outside the box.
    fn outside(&self, a: Point, b: Point) -> Vec<(Point, Point)> {
        let Some((enter, leave)) = self.clip(a, b) else {
            return vec![(a, b)];
        };
        [(0.0, enter), (leave, 1.0)]
            .into_iter()
            .filter(|(from, to)| from < to)
            .map(|(from, to)| (lerp(a, b, from), lerp(a, b, to)))
            .collect()
    }

    /// Where segment `a`–`b` first meets the text's frame: the circle about the box when
    /// `round`, else the box, which must not hold `a`.
    fn entry(&self, a: Point, b: Point, round: bool) -> Option<Point> {
        if round {
            return circle_hit(a, b, self.centre, self.half.0);
        }
        let (enter, _) = self.clip(a, b)?;
        (enter > 0.0).then(|| lerp(a, b, enter))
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

fn line((start, end): (Point, Point)) -> Option<Shape> {
    (start != end).then_some(Shape::Line { start, end })
}

/// The `(style …)` of a dimension.
struct Style {
    arrow: f64,
    offset: f64,
    /// How far extension lines pass the bar.
    past: f64,
    inward: bool,
    frame: i64,
}

impl Style {
    fn read(n: Option<&Node>) -> Style {
        let arrow = num(n, "arrow_length").unwrap_or(DEFAULT_ARROW_LENGTH);
        Style {
            arrow,
            offset: num(n, "extension_offset").unwrap_or(0.0),
            past: num(n, "extension_height")
                .unwrap_or_else(|| arrow * BARB_ANGLE.to_radians().sin()),
            inward: n.and_then(|s| s.value("arrow_direction")) == Some("inward"),
            frame: num(n, "text_frame").unwrap_or(0.0) as i64,
        }
    }
}

/// What a dimension draws, before its text cuts into it.
#[derive(Default)]
struct Sketch {
    /// Lines drawn whole.
    whole: Vec<(V, V)>,
    /// Lines left out inside the text box.
    broken: Vec<(V, V)>,
    /// Tip and direction of the arrowheads.
    arrows: Vec<(V, V)>,
    /// Pens by which the text box is larger on both sides.
    box_pens: f64,
}

impl Sketch {
    /// `aligned` and `orthogonal`. `up` is the direction of positive heights, `rises` are the
    /// distances of the two measured points from the bar in it, and `level` is the side of the
    /// extension line of a point on the bar, if it has one.
    fn linear(points: [V; 2], up: V, rises: [f64; 2], level: Option<f64>, s: &Style) -> Sketch {
        let mut sketch = Sketch::default();
        let feet = [(points[0], rises[0]), (points[1], rises[1])];
        for (point, rise) in feet {
            let side = if rise.abs() < ON_BAR {
                level
            } else {
                Some(rise.signum())
            };
            if let Some(side) = side {
                sketch.whole.push((
                    point.along(up, side * s.offset),
                    point.along(up, rise + side * s.past),
                ));
            }
        }
        let [from, to] = feet.map(|(point, rise)| point.along(up, rise));
        let ahead = from.towards(to).unwrap_or(V::RIGHT);
        let opening = if s.inward { -ahead } else { ahead };
        sketch.broken.push((from, to));
        sketch.arrows.extend([(from, opening), (to, -opening)]);
        if s.inward {
            let tail = TAIL_LENGTHS * s.arrow;
            sketch.whole.extend([
                (from, from.along(opening, tail)),
                (to, to.along(-opening, tail)),
            ]);
        }
        sketch
    }

    /// The sketch of a dimension between `points`; a leader's line is not in it, because its
    /// text decides where that ends.
    fn new(n: &Node, kind: &str, points: [V; 2], s: &Style, text: Option<&Text>) -> Option<Sketch> {
        let [first, second] = points;
        let ahead = first.towards(second);
        let height = num(Some(n), "height").unwrap_or(0.0);
        Some(match kind {
            "aligned" => {
                let up = ahead.map_or(V { x: 0.0, y: 0.0 }, |a| V { x: -a.y, y: a.x });
                Sketch {
                    box_pens: -1.0,
                    ..Sketch::linear(points, up, [height; 2], Some(-1.0), s)
                }
            }
            "orthogonal" => {
                let along_x = n.number("orientation").unwrap_or(0.0) == 0.0;
                let up = if along_x { V::DOWN } else { V::RIGHT };
                let rises = [height, second.distance_along(up, first) + height];
                Sketch {
                    box_pens: 1.0,
                    ..Sketch::linear(points, up, rises, None, s)
                }
            }
            "leader" => Sketch {
                arrows: vec![(first, ahead.unwrap_or(V::RIGHT))],
                box_pens: 2.0,
                ..Sketch::default()
            },
            "center" => {
                let arm = V {
                    x: second.x - first.x,
                    y: second.y - first.y,
                };
                Sketch {
                    whole: cross(first, arm, 1.0).into(),
                    ..Sketch::default()
                }
            }
            "radial" => {
                let length =
                    num(Some(n), "leader_length").unwrap_or(RADIAL_LEADER_LENGTHS * s.arrow);
                let knee = ahead.map_or(second, |a| second.along(a, length));
                let text = text.map(|t| (knee, V::from_model(t.position)));
                Sketch {
                    whole: cross(first, V::RIGHT, s.arrow).into(),
                    broken: [(second, knee)].into_iter().chain(text).collect(),
                    arrows: vec![(second, second.towards(knee).unwrap_or(V::RIGHT))],
                    box_pens: 1.0,
                }
            }
            _ => return None,
        })
    }
}

/// Two crossing lines about `centre`, with arms of `length` times `arm` and at right angles.
fn cross(centre: V, arm: V, length: f64) -> [(V, V); 2] {
    [
        arm,
        V {
            x: -arm.y,
            y: arm.x,
        },
    ]
    .map(|arm| (centre.along(arm, -length), centre.along(arm, length)))
}

/// The line of a leader and the frame around its text.
fn leader_line([first, second]: [V; 2], s: &Style, text: Option<TextBox>) -> Vec<Shape> {
    let mut route = vec![first.model(), second.model()];
    let mut shapes = Vec::new();
    if let Some(text) = text {
        let round = s.frame == 2;
        let centre = Point::from_f64(text.centre.0, text.centre.1);
        route.push(centre);
        let stop = (1..)
            .zip(route.windows(2))
            .find_map(|(legs, leg)| match *leg {
                [a, b] => Some((legs, text.entry(a, b, round)?)),
                _ => None,
            });
        match stop {
            Some((legs, at)) => {
                route.truncate(legs);
                route.push(at);
            }
            None => route.truncate(2),
        }
        if round {
            shapes.push(Shape::Circle {
                center: centre,
                radius: text.half.0.round() as Coord,
            });
        } else if matches!(s.frame, 1 | 3) {
            let corners = text.corners();
            let next = corners.iter().cycle().skip(1);
            shapes.extend(corners.iter().zip(next).filter_map(|(&a, &b)| line((a, b))));
        }
    }
    if let (Some(start), Some(ahead)) = (route.first_mut(), first.towards(second)) {
        *start = first.along(ahead, s.offset).model();
    }
    shapes.extend(route.windows(2).filter_map(|leg| line((leg[0], leg[1]))));
    shapes
}

/// The lines of a dimension of version 6 and later (`(type …)`), with `text` its text in the
/// model frame. `None` without a known type and a point.
fn dimension_lines(n: &Node, text: Option<&Text>) -> Option<Vec<Shape>> {
    let kind = n.child("type").and_then(|t| t.arg_str(0))?;
    let style = Style::read(n.child("style"));
    let first = pt(n, 0)?;
    let points = [first, pt(n, 1).unwrap_or(first)];
    let sketch = Sketch::new(n, kind, points, &style, text)?;
    let text_box = text.and_then(|t| TextBox::of(t, sketch.box_pens));

    let barbs = sketch.arrows.iter().flat_map(|&(tip, direction)| {
        [BARB_ANGLE, -BARB_ANGLE].map(|a| (tip, tip.along(direction.turned(a), style.arrow)))
    });
    let model = |(a, b): (V, V)| (a.model(), b.model());
    let whole = sketch.whole.iter().copied().chain(barbs).map(model);
    let broken = sketch.broken.iter().copied().map(model);
    let pieces = broken.flat_map(|(a, b)| match &text_box {
        Some(text) => text.outside(a, b),
        None => vec![(a, b)],
    });
    let mut shapes: Vec<Shape> = whole.chain(pieces).filter_map(line).collect();
    if kind == "leader" {
        shapes.extend(leader_line(points, &style, text_box));
    }
    Some(shapes)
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
    /// angle) and its lines, in board coordinates also inside footprints. KiCad 5
    /// dimensions store every line; those of later ones follow from their points and style.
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
        self.push_lines(lines, layer, width, component);
    }

    /// A layer-alignment target: a cross (`plus`) or a turned cross (`x`) and a circle, sized
    /// as KiCad draws them.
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
    /// and column separators that the table enables (all by default). They are laid out in the
    /// table's own frame, which is turned by the angle of the first cell's text.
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
        let mut turn = None;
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
            if let Some((corners, angle)) = self.read_text_box(cell, component, place, Some(layer))
                && !corners.is_empty()
            {
                let turn = *turn.get_or_insert(angle);
                let corners: Vec<Point> = corners
                    .into_iter()
                    .map(|p| p.rotated(Point::ZERO, -turn))
                    .collect();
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
        let turn = turn.unwrap_or(0.0);
        let placed = |x: Coord, y: Coord| Point::new(x, y).rotated(Point::ZERO, turn);
        let line = |x0: Coord, y0: Coord, x1: Coord, y1: Coord| Shape::Line {
            start: placed(x0, y0),
            end: placed(x1, y1),
        };
        let mut separators = Vec::new();
        let mut borders = Vec::new();
        for &(min, max) in &cells {
            // Y up: a cell's top edge is `max.y`, the table's first row is at `top`.
            let first_row = max.y >= top - TABLE_TOLERANCE;
            if rows && !first_row {
                separators.push(line(min.x, max.y, max.x, max.y));
            } else if header && !rows && first_row && min.y > bottom + TABLE_TOLERANCE {
                borders.push(line(min.x, min.y, max.x, min.y));
            }
            if cols && min.x > left + TABLE_TOLERANCE {
                separators.push(line(min.x, min.y, min.x, max.y));
            }
        }
        if external && turn != 0.0 {
            let corners = [(left, bottom), (right, bottom), (right, top), (left, top)];
            let corners = corners.map(|(x, y)| placed(x, y));
            borders.push(Shape::Polygon(Polygon::simple(Contour::from_points(
                &corners,
            ))));
        } else if external {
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
