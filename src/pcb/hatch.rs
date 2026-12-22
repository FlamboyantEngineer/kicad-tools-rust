//! Hatched shape fills (`hatch`, `reverse_hatch`, `cross_hatch`), drawn as KiCad
//! draws them: 45° lines inside the shape, as wide as the shape's
//! stroke and ten widths apart.

use ecad_model::geometry::{Contour, Coord, Point, Shape};

/// The hatch slopes of a `(fill …)` token in the model's Y-up frame (KiCad's slopes are in
/// its Y-down frame: `hatch` is −1 there, +1 here). `None` when the fill is not a hatch.
pub(super) fn slopes(fill: &str) -> Option<&'static [f64]> {
    match fill {
        "hatch" => Some(&[1.0]),
        "reverse_hatch" => Some(&[-1.0]),
        "cross_hatch" => Some(&[-1.0, 1.0]),
        _ => None,
    }
}

/// The closed rings bounding a shape, flattened; holes are rings too (even-odd).
fn rings(shape: &Shape) -> Vec<Vec<Point>> {
    let tol = ecad_model::outline::DEFAULT_TOLERANCE as f64;
    match shape {
        Shape::Rect {
            min,
            max,
            corner_radius,
        } => vec![Contour::rounded_rect(*min, *max, *corner_radius).flatten(tol)],
        Shape::Circle { center, radius } => vec![Contour::circle(*center, *radius).flatten(tol)],
        Shape::Polygon(p) => std::iter::once(&p.outline)
            .chain(&p.holes)
            .map(|c| c.flatten(tol))
            .collect(),
        Shape::Polyline { points } => vec![points.clone()],
        Shape::Arc {
            center,
            radius,
            start_angle,
            sweep,
        } => {
            let mut pts =
                ecad_model::outline::arc_points(*center, *radius, *start_angle, *sweep, tol);
            pts.push(*center);
            vec![pts]
        }
        Shape::Bezier { points } => vec![ecad_model::outline::flatten_bezier(points, 32)],
        Shape::Ellipse {
            center,
            radius_x,
            radius_y,
            rotation,
        } => {
            let (a, b) = (*radius_x as f64, *radius_y as f64);
            let (s, c) = rotation.to_radians().sin_cos();
            vec![
                (0..180)
                    .map(|i| {
                        let t = (f64::from(i) * 2.0).to_radians();
                        let (x, y) = (a * t.cos(), b * t.sin());
                        *center + Point::from_f64(x * c - y * s, x * s + y * c)
                    })
                    .collect(),
            ]
        }
        Shape::Line { .. } => Vec::new(),
    }
}

/// The hatch segments of `shape` for the given slopes and line `width`; `None` when they are
/// more than `most`.
pub(super) fn lines(
    shape: &Shape,
    slopes: &[f64],
    width: Coord,
    most: usize,
) -> Option<Vec<(Point, Point)>> {
    let rings: Vec<Vec<Point>> = rings(shape).into_iter().filter(|r| r.len() >= 3).collect();
    let mut spacing = width as f64 * 10.0;
    if spacing <= 0.0 || rings.is_empty() {
        return Some(Vec::new());
    }
    let all = || rings.iter().flatten();
    let min_x = all().map(|p| p.x).min().unwrap_or_default() as f64;
    let max_x = all().map(|p| p.x).max().unwrap_or_default() as f64;
    let min_y = all().map(|p| p.y).min().unwrap_or_default() as f64;
    let max_y = all().map(|p| p.y).max().unwrap_or_default() as f64;
    // At most about 100 lines across the larger side.
    let major = (max_x - min_x).max(max_y - min_y);
    if major / spacing > 100.0 {
        spacing = major / 100.0;
    }
    let mut out = Vec::new();
    for &slope in slopes {
        // Lines y = slope·x + a.
        let (lo, hi) = if slope > 0.0 {
            (min_y - slope * max_x, max_y - slope * min_x)
        } else {
            (min_y - slope * min_x, max_y - slope * max_x)
        };
        let mut a = (lo / spacing).trunc() * spacing;
        while a < hi {
            // Crossings along the line, by x.
            let mut xs: Vec<f64> = Vec::new();
            for ring in &rings {
                for (i, p) in ring.iter().enumerate() {
                    let q = ring[(i + 1) % ring.len()];
                    let (px, py, qx, qy) = (p.x as f64, p.y as f64, q.x as f64, q.y as f64);
                    let fp = py - slope * px - a;
                    let fq = qy - slope * qx - a;
                    // Half-open rule so a vertex on the line counts once.
                    if (fp > 0.0) != (fq > 0.0) {
                        let t = fp / (fp - fq);
                        xs.push(px + (qx - px) * t);
                    }
                }
            }
            xs.sort_by(f64::total_cmp);
            for &[x0, x1] in xs.as_chunks::<2>().0 {
                let p = |x: f64| Point::from_f64(x, slope * x + a);
                if x1 > x0 {
                    if out.len() >= most {
                        return None;
                    }
                    out.push((p(x0), p(x1)));
                }
            }
            a += spacing;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square_gets_diagonal_lines_inside_it() {
        let shape = Shape::Rect {
            min: Point::from_mm(0.0, 0.0),
            max: Point::from_mm(10.0, 10.0),
            corner_radius: 0,
        };
        let segs = lines(&shape, &[1.0], 100_000, 100).unwrap();
        assert!(segs.len() >= 18, "{}", segs.len());
        assert_eq!(lines(&shape, &[1.0], 100_000, segs.len() - 1), None);
        for (a, b) in segs {
            for p in [a, b] {
                assert!((-2..=10_000_002).contains(&p.x) && (-2..=10_000_002).contains(&p.y));
            }
            assert!(((b.y - a.y) - (b.x - a.x)).abs() < 3);
        }
    }
}
