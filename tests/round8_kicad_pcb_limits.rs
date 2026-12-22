//! Small files that ask for much time or memory.

use std::time::{Duration, Instant};

use ecad_model::board::{Board, PadCopper, PadShape};
use ecad_model::layer::Layer;
use ecad_model::{Design, geometry::mm};
use kicad_tools::{read_board, read_footprints};

const LAYERS: &str =
    r#"(layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (31 "B.Cu" signal) (37 "F.SilkS" user))"#;

fn board(version: u64, items: &str) -> Design {
    let text = format!("(kicad_pcb (version {version}) {LAYERS} {items})");
    read_board("t.kicad_pcb", &text).unwrap()
}

/// FZ8-10: pads on one spot that remove their unused lands never keep each other's; each used to
/// ask every other one.
#[test]
fn unused_lands_of_many_pads_on_one_spot_take_linear_time() {
    let pads = |n: usize, mode: &str, drill: f64| -> String {
        // Sizes differ, so that no two pads are the same.
        (0..n)
            .map(|i| {
                let size = 300.0 + i as f64 * 1e-5;
                format!(
                    r#"(pad "{i}" thru_hole circle (at 0 0) (size {size} 1) (drill {drill}) (layers "*.Cu") {mode})"#
                )
            })
            .collect::<Vec<_>>()
            .concat()
    };
    let removing = "(remove_unused_layers yes)";
    let bare = |b: &Board, i: usize, drill| {
        let land = b.pads[i].copper_on(Layer::Copper(1));
        matches!(land, Some(PadCopper { size, .. }) if size.width == mm(drill))
    };
    // The large hole covers too many grid cells to go through them.
    for drill in [0.8, 200.0] {
        let kept = pads(1, "", drill);
        let items = format!(
            r#"(footprint "A" (layer "F.Cu") {} {})"#,
            pads(12_000, removing, drill),
            pads(3_000, "", drill)
        );
        let start = Instant::now();
        let design = board(20_241_229, &items);
        let time = start.elapsed();
        assert!(time < Duration::from_secs(8), "{time:?}");
        let b = design.board.unwrap();
        assert!(bare(&b, 0, drill) && bare(&b, 11_999, drill));
        // A pad of another footprint still keeps them.
        let items = format!(
            r#"(footprint "A" (layer "F.Cu") {}) (footprint "B" (layer "F.Cu") {kept})"#,
            pads(10, removing, drill)
        );
        let b = board(20_241_229, &items).board.unwrap();
        assert!((0..10).all(|i| !bare(&b, i, drill)));
    }
}

fn messages(design: &Design) -> Vec<&str> {
    let messages = design.diagnostics.iter().map(|d| d.message.as_str());
    messages.collect()
}

/// KP8-6: 34 KB gave 500 texts of a megabyte.
#[test]
fn expanded_texts_of_a_file_have_a_total() {
    let title = "${COMMENT1}".repeat(1000);
    let block = format!(
        r#"(title_block (title "{title}") (comment 1 "{}"))"#,
        "b".repeat(1000)
    );
    let texts = r#"(gr_text "${TITLE}" (at 0 0) (layer "F.SilkS"))"#.repeat(200);
    let last = r#"(gr_text "${COMPANY}" (at 0 0) (layer "F.SilkS"))"#;
    let design = board(20_240_108, &format!("{block} {texts} {last}"));
    let texts = &design.board.as_ref().unwrap().texts;
    let total: usize = texts.iter().map(|t| t.text.text.len()).sum();
    assert!((60 << 20..65 << 20).contains(&total), "{total}");
    assert_eq!(texts.len(), 201);
    assert_eq!(texts[0].text.text.len(), 1_000_000);
    assert_eq!(texts[199].text.text, "${TITLE}");
    assert_eq!(
        messages(&design),
        ["text variable expansion too large: 134 item(s)"]
    );

    // All footprints of a library share it.
    let value = "v".repeat(1000);
    let field = "${V}".repeat(1000);
    let footprint = format!(
        r#"(footprint "A" (property "V" "{value}") {})"#,
        format!(r#"(fp_text user "{field}" (at 0 0) (layer "F.SilkS"))"#).repeat(10)
    );
    let library = format!("(kicad_footprint_lib {})", footprint.repeat(10));
    let design = read_footprints("l.kicad_mod", &library).unwrap();
    let texts = design.footprints.iter().flat_map(|b| &b.texts);
    let total: usize = texts.map(|t| t.text.text.len()).sum();
    assert!(total < 65 << 20, "{total}");
}

/// KP8-6: arcs of 2 m radius become 720 points each, and each point a stroke.
#[test]
fn strokes_and_hatches_of_a_file_have_a_total() {
    let arcs = "(arc (start -2000 0) (mid 0 2000) (end 2000 0))".repeat(200);
    let zone = format!(
        r#"(zone (net 0) (layer "F.Cu") (min_thickness 0.2) (polygon (pts (xy 0 0) (xy 1 0) (xy 1 1)))
        (filled_polygon (layer "F.Cu") (pts {arcs})))"#
    );
    let pad = format!(
        r#"(pad 1 smd custom (at 0 0) (size 1 1) (layers "F.Cu") (primitives (gr_poly (pts {arcs}) (width 0.1))))"#
    );
    let inner = format!(
        r#"(pad 1 thru_hole circle (at 0 0) (size 1 1) (drill 0.5) (layers "*.Cu")
        (padstack (layer "In1.Cu" (shape custom) (size 1 1) (primitives (gr_poly (pts {arcs}) (width 0.1))))))"#
    );
    let hatch = r#"(gr_rect (start 0 0) (end 99 99) (stroke (width 0.1)) (fill cross_hatch) (layer "F.SilkS"))"#;
    let polygons = |b: &Board| -> usize {
        let fills = b.zones.iter().map(|z| z.fill.len());
        let shape = |s: &PadShape| match s {
            PadShape::Custom { polygons } => polygons.len(),
            _ => 0,
        };
        let pads = b.pads.iter().map(|p| {
            let layers = p
                .layer_overrides
                .iter()
                .map(|(_, copper)| shape(&copper.shape));
            shape(&p.shape) + layers.sum::<usize>()
        });
        fills.chain(pads).sum()
    };
    // A few of each are complete.
    let few = format!("{zone} (footprint \"A\" {pad} {inner}) {hatch}");
    let design = board(20_240_108, &few);
    let b = design.board.as_ref().unwrap();
    let one = polygons(b);
    assert!(one > 100_000 && b.graphics.len() > 100, "{one}");
    assert_eq!(messages(&design), [""; 0]);

    let many = format!(
        "{} (footprint \"A\" {} {}) {}",
        zone.repeat(7),
        pad.repeat(7),
        inner.repeat(7),
        hatch.repeat(20)
    );
    let design = board(20_240_108, &many);
    let b = design.board.as_ref().unwrap();
    let total = polygons(b) + b.graphics.len();
    assert!(total < (1 << 21) + 1000, "{total}");
    // The fills and pads themselves are all there.
    assert_eq!((b.zones.len(), b.pads.len()), (7, 14));
    assert!(b.zones.iter().all(|z| !z.fill.is_empty()));
    assert_eq!(messages(&design).len(), 1, "{:?}", messages(&design));
    assert!(messages(&design)[0].starts_with("stroke of a fill or pad shape left out"));
}

/// KP8-6: a polygon with thousands of teeth has hundreds of thousands of hatch lines.
#[test]
fn hatch_lines_past_the_limit_are_left_out() {
    let comb: String = (0..2000)
        .map(|i| format!("(xy {0} 0) (xy {0} 99)", f64::from(i) * 0.05))
        .collect::<Vec<_>>()
        .concat();
    let comb = format!(
        r#"(gr_poly (pts {comb}) (stroke (width 0.1)) (fill cross_hatch) (layer "F.SilkS"))"#
    );
    let design = board(20_240_108, &comb.repeat(8));
    let graphics = design.board.as_ref().unwrap().graphics.len();
    assert!(
        graphics > 300_000 && graphics < (1 << 21) + 10,
        "{graphics}"
    );
    assert_eq!(design.diagnostics.len(), 1);
    assert!(messages(&design)[0].starts_with("hatch lines left out (too many shapes)"));
}

/// KT-LIMIT-3: an arc of a zone has hundreds of points, and every layer gets a copy of them.
#[test]
fn arcs_of_zones_have_a_total() {
    let points = |design: &Design| -> usize {
        let zones = &design.board.as_ref().unwrap().zones;
        zones.iter().map(|z| z.outline.segments.len()).sum()
    };
    let zone = |arcs: usize| {
        let arc = "(arc (start 0 0) (mid 900 900) (end 1800 0))";
        let arcs = arc.repeat(arcs);
        format!(
            r#"(zone (net 0) (layers "F.Cu" "In1.Cu" "B.Cu") (polygon (pts {arcs} (xy 0 -9))))"#
        )
    };
    let one = board(20_241_229, &zone(1));
    assert!(points(&one) > 300, "{}", points(&one));
    assert!(messages(&one).is_empty(), "{:?}", messages(&one));
    let many = board(20_241_229, &zone(20_000));
    let total = points(&many);
    assert!((60_000..9_000_000).contains(&total), "{total}");
    assert!(
        messages(&many).iter().any(|m| m.contains("arcs of a zone")),
        "{:?}",
        messages(&many)
    );
}
