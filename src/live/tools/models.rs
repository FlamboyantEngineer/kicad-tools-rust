//! A tool that measures the 3D models of a footprint, in what KiCad exports.

use serde_json::{Value as Json, json};

use super::super::ApiError;
use super::board::{parts, reference};
use super::pictures::{Stage, io, picture};
use super::{Args, Effect, Entry, Toolbox, invalid};

pub(super) const TOOLS: &[Entry] = &[Entry {
    name: "measure_3d_models",
    description: "The size of a footprint's 3D models and how they sit: heights are in mm from where KiCad seats parts on the footprint's side, away from the board; below 0 is into the board. x and y are the footprint's own, before it is turned, Y down. Regions, such as pads, give the lowest and highest point over them.",
    effect: Effect::Reads,
    properties: r#"
            "footprint": {"type": "string", "description": "A reference on the board, or a library's such as Resistor_SMD:R_0603_1608Metric."},
            "regions": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "Each [left, top, right, bottom] in mm in the footprint."}"#,
    required: &["footprint"],
    run: measure,
}];

type Point = [f64; 3];

/// The triangles of each mesh of a GLB file by the node that places it: its name, its place, and the
/// points in the file's frame.
struct Part {
    name: String,
    place: Point,
    triangles: Vec<[Point; 3]>,
}

fn models(glb: &[u8]) -> Option<Vec<Part>> {
    let word = |at: usize| Some(u32::from_le_bytes(glb.get(at..at + 4)?.try_into().ok()?) as usize);
    if glb.get(..4)? != b"glTF" {
        return None;
    }
    let length = word(12)?;
    let json: Json = serde_json::from_slice(glb.get(20..20 + length)?).ok()?;
    let data = glb.get(20 + length + 8..).unwrap_or_default();
    let mut out = Vec::new();
    let scene = json["scenes"][index(&json["scene"]).unwrap_or(0)]["nodes"].as_array()?;
    for root in scene {
        let identity = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        walk(&json, data, index(root)?, &identity, None, &mut out)?;
    }
    Some(out)
}

fn index(value: &Json) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

/// The upper three rows of a 4 by 4 matrix.
type Matrix = [[f64; 4]; 3];

fn times(a: &Matrix, b: &Matrix) -> Matrix {
    let mut out = [[0.0; 4]; 3];
    for (row, a) in out.iter_mut().zip(a) {
        for (k, cell) in row.iter_mut().enumerate() {
            let own = if k == 3 { a[3] } else { 0.0 };
            *cell = own + (0..3).map(|i| a[i] * b[i][k]).sum::<f64>();
        }
    }
    out
}

fn apply(m: &Matrix, [x, y, z]: Point) -> Point {
    m.map(|r| r[0] * x + r[1] * y + r[2] * z + r[3])
}

fn matrix(node: &Json) -> Matrix {
    let list = |key: &str| -> Vec<f64> {
        let list = node[key].as_array().into_iter().flatten();
        list.filter_map(Json::as_f64).collect()
    };
    if let [a, b, c, _, d, e, f, _, g, h, i, _, x, y, z, _] = list("matrix")[..] {
        return [[a, d, g, x], [b, e, h, y], [c, f, i, z]];
    }
    let [x, y, z] = list("translation").try_into().unwrap_or([0.0; 3]);
    let [sx, sy, sz] = list("scale").try_into().unwrap_or([1.0; 3]);
    let [i, j, k, w] = list("rotation").try_into().unwrap_or([0.0, 0.0, 0.0, 1.0]);
    [
        [
            (1.0 - 2.0 * (j * j + k * k)) * sx,
            2.0 * (i * j - k * w) * sy,
            2.0 * (i * k + j * w) * sz,
            x,
        ],
        [
            2.0 * (i * j + k * w) * sx,
            (1.0 - 2.0 * (i * i + k * k)) * sy,
            2.0 * (j * k - i * w) * sz,
            y,
        ],
        [
            2.0 * (i * k - j * w) * sx,
            2.0 * (j * k + i * w) * sy,
            (1.0 - 2.0 * (i * i + j * j)) * sz,
            z,
        ],
    ]
}

/// Collects the meshes below a node. `part` is the node with a name of a footprint they belong to.
fn walk(
    json: &Json,
    data: &[u8],
    node: usize,
    above: &Matrix,
    part: Option<usize>,
    out: &mut Vec<Part>,
) -> Option<()> {
    let node = json["nodes"].get(node)?;
    let here = times(above, &matrix(node));
    let name = node["name"].as_str().unwrap_or_default();
    // KiCad's shapes without a name are called after their place in its document: `=>[0:1:1:2]`.
    let part = if part.is_none() && !name.is_empty() && !name.starts_with("=>") {
        out.push(Part {
            name: name.to_owned(),
            place: here.map(|r| r[3]),
            triangles: Vec::new(),
        });
        Some(out.len() - 1)
    } else {
        part
    };
    if let (Some(mesh), Some(part)) = (index(&node["mesh"]), part) {
        for primitive in json["meshes"][mesh]["primitives"].as_array()? {
            if !matches!(primitive["mode"].as_u64(), None | Some(4)) {
                continue;
            }
            let positions = numbers_of(json, data, index(&primitive["attributes"]["POSITION"])?)?;
            let points: Vec<Point> = positions
                .as_chunks::<3>()
                .0
                .iter()
                .map(|p| apply(&here, *p))
                .collect();
            let order: Vec<usize> = match index(&primitive["indices"]) {
                Some(indices) => {
                    let list = numbers_of(json, data, indices)?;
                    list.into_iter().map(|i| i as usize).collect()
                }
                None => (0..points.len()).collect(),
            };
            for corner in order.as_chunks::<3>().0 {
                let corner = corner.map(|i| points.get(i).copied());
                out[part]
                    .triangles
                    .push([corner[0]?, corner[1]?, corner[2]?]);
            }
        }
    }
    for child in node["children"].as_array().into_iter().flatten() {
        walk(json, data, index(child)?, &here, part, out)?;
    }
    Some(())
}

/// The numbers of an accessor.
fn numbers_of(json: &Json, data: &[u8], accessor: usize) -> Option<Vec<f64>> {
    let accessor = json["accessors"].get(accessor)?;
    let view = json["bufferViews"].get(index(&accessor["bufferView"])?)?;
    let size = match accessor["componentType"].as_u64()? {
        5121 => 1,
        5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    };
    let is_float = accessor["componentType"] == 5126;
    let each = match accessor["type"].as_str()? {
        "SCALAR" => 1,
        "VEC3" => 3,
        _ => return None,
    };
    let start =
        index(&view["byteOffset"]).unwrap_or(0) + index(&accessor["byteOffset"]).unwrap_or(0);
    let stride = index(&view["byteStride"]).unwrap_or(size * each);
    let mut out = Vec::new();
    for i in 0..index(&accessor["count"])? {
        for k in 0..each {
            let at = start + i * stride + k * size;
            let bytes = data.get(at..at + size)?;
            out.push(if is_float {
                f64::from(f32::from_le_bytes(bytes.try_into().ok()?))
            } else {
                let mut whole = [0; 4];
                whole[..size].copy_from_slice(bytes);
                f64::from(u32::from_le_bytes(whole))
            });
        }
    }
    Some(out)
}

/// The lowest and highest point of the triangles over a region of x and y.
fn over(triangles: &[[Point; 3]], [left, top, right, bottom]: [f64; 4]) -> Option<[f64; 2]> {
    let mut found: Option<[f64; 2]> = None;
    for triangle in triangles {
        let mut shape = triangle.to_vec();
        for (axis, edge, sign) in [
            (0, left, 1.0),
            (0, right, -1.0),
            (1, top, 1.0),
            (1, bottom, -1.0),
        ] {
            let inside = |p: &Point| (p[axis] - edge) * sign;
            let mut kept = Vec::new();
            for (i, b) in shape.iter().enumerate() {
                let a = &shape[(i + shape.len() - 1) % shape.len()];
                let (from, to) = (inside(a), inside(b));
                if (from < 0.0) != (to < 0.0) {
                    let part = from / (from - to);
                    kept.push([0, 1, 2].map(|k| a[k] + (b[k] - a[k]) * part));
                }
                if to >= 0.0 {
                    kept.push(*b);
                }
            }
            shape = kept;
        }
        for [_, _, z] in shape {
            let [low, high] = found.unwrap_or([z, z]);
            found = Some([low.min(z), high.max(z)]);
        }
    }
    found
}

fn round(mm: f64) -> f64 {
    (mm * 1e4).round() / 1e4
}

fn measure(kicad: &Toolbox, args: &Args) -> Result<Json, ApiError> {
    let name = args.needs_text("footprint")?;
    let regions = args.typed("regions", "a list of [left, top, right, bottom]", |v| {
        let one = |r: &Json| {
            let list: Option<Vec<_>> = r.as_array()?.iter().map(Json::as_f64).collect();
            <[f64; 4]>::try_from(list?).ok()
        };
        v.as_array()?.iter().map(one).collect::<Option<Vec<_>>>()
    })?;
    let regions = regions.unwrap_or_default();
    let stage = Stage::new(kicad, args, name)?;
    let listed: Vec<_> = parts(&stage.footprint, "Footprint3DModel").collect();
    let file = stage.file("models.glb");
    let options = json!({ "exportBoardBody": false, "includeDnp": true });
    picture(&stage.board, "glb", &options, &file)?;
    let glb = std::fs::read(&file).map_err(io(&file))?;
    let found = models(&glb).ok_or_else(|| invalid("KiCad's 3D file cannot be read"))?;

    let back = stage.is_back();
    let [x, y] = stage.origin();
    let angle = stage
        .footprint
        .number("orientation.value_degrees")
        .to_radians();
    let (sin, cos) = angle.sin_cos();
    // From the file's metres, with Y up, into the footprint: turned back, in millimetres. The third
    // is the height away from the board, from its lower face for now.
    let local = |[px, py, pz]: Point| {
        let (dx, dy) = (px * 1e3 - x, pz * 1e3 - y);
        let height = if back { -py * 1e3 } else { py * 1e3 };
        [dx * cos - dy * sin, dx * sin + dy * cos, height]
    };
    let mut left: Vec<usize> = (0..listed.len()).collect();
    let mut rows = Vec::new();
    for part in found
        .iter()
        .filter(|p| p.name == reference(&stage.footprint))
    {
        // A model stands at its offset; KiCad leaves out files it does not find.
        let place = local(part.place);
        let offset =
            |i: usize| ["x_nm", "y_nm", "z_nm"].map(|k| listed[i].number(&format!("offset.{k}")));
        let near = |i: &usize| {
            let [ox, oy, _] = offset(*i);
            // Models have Y up; on the back the footprint is seen from below.
            let oy = if back { -oy } else { oy };
            (place[0] - ox).hypot(place[1] + oy)
        };
        let best = left
            .iter()
            .enumerate()
            .min_by(|a, b| near(a.1).total_cmp(&near(b.1)));
        let Some((at, &model)) = best else { continue };
        left.remove(at);
        let seat = place[2] - offset(model)[2];
        let shape = part.triangles.iter();
        let shape: Vec<_> = shape
            .map(|t| {
                t.map(|p| {
                    let [x, y, z] = local(p);
                    [x, y, z - seat]
                })
            })
            .collect();
        let points = shape.iter().flatten();
        let ends = points.fold([[f64::MAX; 3], [f64::MIN; 3]], |[low, high], p| {
            [
                [0, 1, 2].map(|k| low[k].min(p[k])),
                [0, 1, 2].map(|k| high[k].max(p[k])),
            ]
        });
        if shape.is_empty() {
            continue;
        }
        let [low, high] = ends.map(|p| p.map(round));
        let regions = regions.iter().map(|r| match over(&shape, *r) {
            Some([low, high]) => {
                json!({ "region": r, "lowest": round(low), "highest": round(high) })
            }
            None => json!({ "region": r, "empty": true }),
        });
        let regions: Vec<_> = regions.collect();
        let size = [0, 1, 2].map(|k| round(high[k] - low[k]));
        let mut row = json!({
            "file": listed[model].text("filename"),
            "size": size,
            "area": [low[0], low[1], high[0], high[1]],
            "lowest": low[2],
            "highest": high[2],
        });
        if !regions.is_empty() {
            row["regions"] = json!(regions);
        }
        rows.push(row);
    }
    let missing: Vec<_> = left.iter().map(|i| listed[*i].text("filename")).collect();
    let mut out =
        json!({ "footprint": name, "side": if back { "back" } else { "front" }, "models": rows });
    if !missing.is_empty() {
        out["not_measured"] = json!(missing);
        out["note"] =
            json!("KiCad did not find these files, or they are hidden or hold no solid shape.");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One triangle in a part `U1` that is turned a quarter about Y and moved.
    fn file() -> Vec<u8> {
        let mut data = Vec::new();
        for n in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 2.0, 0.0] {
            data.extend(n.to_le_bytes());
        }
        for i in [0_u16, 1, 2, 0] {
            data.extend(i.to_le_bytes());
        }
        let half = 0.5_f64.sqrt();
        let json = json!({
            "scene": 0, "scenes": [{"nodes": [0]}],
            "nodes": [{"children": [1, 3]},
                {"name": "U1", "children": [2], "translation": [10, 0, 5], "rotation": [0, half, 0, half]},
                {"name": "=>[0:1:1:2]", "mesh": 0}, {"name": "=>[0:1:1:3]", "mesh": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1, "mode": 4}]}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}, {"buffer": 0, "byteOffset": 36, "byteLength": 8}],
        });
        let mut json = json.to_string().into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut out = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
        out.extend((json.len() as u32).to_le_bytes());
        out.extend(b"JSON");
        out.extend(json);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(b"BIN\0");
        out.extend(data);
        out
    }

    #[test]
    fn reads_the_parts_of_a_file_where_they_stand() {
        let parts = models(&file()).unwrap();
        // The mesh outside a named part is the board.
        assert_eq!(parts.len(), 1);
        assert_eq!(
            (parts[0].name.as_str(), parts[0].place),
            ("U1", [10.0, 0.0, 5.0])
        );
        let corners = parts[0].triangles[0].map(|p| p.map(round));
        assert_eq!(
            corners,
            [[10.0, 0.0, 5.0], [10.0, 0.0, 4.0], [10.0, 2.0, 5.0]]
        );
        assert!(models(b"glTF").is_none() && models(b"solid").is_none());
        let whole = file();
        assert!(models(&whole[..whole.len() - 12]).is_none());
    }

    #[test]
    fn heights_over_a_region_come_from_the_cut_shape() {
        // A slope from height 0 at x = 0 to 10 at x = 10.
        let slope = [
            [[0.0, 0.0, 0.0], [10.0, 0.0, 10.0], [10.0, 5.0, 10.0]],
            [[0.0, 0.0, 0.0], [10.0, 5.0, 10.0], [0.0, 5.0, 0.0]],
        ];
        let found = over(&slope, [2.0, 1.0, 3.0, 2.0]).unwrap();
        assert_eq!(json!(found.map(round)), json!([2.0, 3.0]));
        assert_eq!(
            json!(over(&slope, [-5.0, -5.0, 50.0, 50.0])),
            json!([0.0, 10.0])
        );
        assert!(over(&slope, [11.0, 0.0, 12.0, 1.0]).is_none());
    }
}
