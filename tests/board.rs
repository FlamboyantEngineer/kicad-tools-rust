//! Board placement and layer settings across KiCad file generations.

use ecad_model::Owner;
use ecad_model::board::{KeepOut, ViaProtection};
use ecad_model::fabrication::LandFunction;
use ecad_model::geometry::{Contour, PathSegment, Point, Shape, mm};
use ecad_model::layer::Side;
use kicad_tools::{read_any, read_board, read_footprint};

#[test]
fn zone_names_recover_stale_codes_only_on_copper() {
    let source = r#"(kicad_pcb (version 20241229)
        (net 1 "VCC") (net 2 "GND")
        (zone (net 1) (net_name "GND") (layer "F.Cu"))
        (zone (net 7) (net_name "A{slash}B") (layer "B.Cu"))
        (zone (net 2) (net_name "") (layer "B.Cu"))
        (zone (net 1) (layer "F.Cu") (keepout (tracks not_allowed)))
        (zone (net 2) (layer "B.Cu") (placement (enabled yes)))
        (zone (net_name "NONE") (layer "F.Mask"))
        (zone (net "007") (layers "F.Cu" "F.Mask")))"#;
    let board = read_board("nets.kicad_pcb", source).unwrap().board.unwrap();
    let names: Vec<_> = board
        .zones
        .iter()
        .map(|z| z.net.map(|id| board.nets[id].name.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            Some("GND"),
            Some("A/B"),
            Some("GND"),
            None,
            None,
            None,
            Some("007"),
            None
        ]
    );
    assert_eq!(board.net_by_name("NONE"), None);
}

#[test]
fn conflicting_pad_net_ids_do_not_short_rails() {
    let source = r#"(kicad_pcb (version 20171130)
        (module P (layer F.Cu) (fp_text reference J1)
          (pad 1 smd rect (size 1 2) (layers F.Cu) (net 1 GND))
          (pad 2 smd rect (size 1 2) (layers F.Cu) (net 2 "A/B"))
          (pad 3 smd rect (size 1 2) (layers F.Cu) (net 3 "~CS~"))
          (pad 4 smd rect (size 1 2) (layers F.Cu) (net 1)))
        (net 1 VCC) (net 2 "A{slash}B") (net 3 "~{CS}"))"#;
    let design = read_board("pads.kicad_pcb", source).unwrap();
    let board = design.board.unwrap();
    assert_eq!(board.pads[0].net, None);
    assert_eq!(board.pads[1].net, Some(1));
    assert_eq!(board.pads[2].net, Some(2));
    assert_eq!(board.pads[3].net, Some(0));
    assert_eq!(board.nets.len(), 3);
    let warning = design
        .diagnostics
        .iter()
        .find(|d| d.code == "kicad.pcb.unknown-value")
        .unwrap();
    assert_eq!(warning.items, ["J1.1"]);
}

#[test]
fn footprint_text_and_boxes_expand_fields_in_any_order_with_a_size_limit() {
    let source = format!(
        r#"(footprint "R" (layer "F.Cu")
            (property "Reference" "R1")
            (property "A" "value")
            (property "B" "${{A}}")
            (property "Bulk" "{bulk}")
            (property "Huge" "{huge}")
            (fp_text user "\${{REFERENCE}} ${{B}}" (layer "F.SilkS"))
            (fp_text_box "${{REFERENCE}} ${{B}}" (layer "F.SilkS") (start 0 0) (end 10 5))
            (fp_text user "${{Huge}}!" (layer "F.SilkS")))"#,
        bulk = "x".repeat(1024),
        huge = "${Bulk}".repeat(1024),
    );
    let design = read_footprint("R.kicad_mod", &source).unwrap();
    let texts = &design.footprints[0].texts;
    assert_eq!(texts[0].text.text, r"\${REFERENCE} value");
    assert_eq!(texts[1].text.text, "R1 value");
    // Expanding Huge would fit exactly, but the trailing '!' would not.
    assert_eq!(texts[2].text.text, "${Huge}!");
    assert!(
        design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("text variable expansion too large"))
    );
}

#[test]
fn footprint_transforms_place_components_and_local_geometry_once() {
    let source = r#"(kicad_pcb (version 20261031)
      (footprint "Test:Device" (layer "F.Cu")
        (transform (translate 20 30) (rotate 90) (scale 1 1))
        (property "Reference" "R1" (at 0 -1 90) (layer "F.SilkS"))
        (pad "1" smd rect (at 2 0 90) (size 1 2) (layers "F.Cu") (net "007"))
        (fp_line (start 0 0) (end 0 2) (layer "F.SilkS"))
        (model "device.step" (offset (xyz 1 0 0))))
      (footprint "Test:Device" (layer "B.Cu")
        (transform (translate -4.25 12) (rotate -90))
        (property "Reference" "R2")
        (pad "1" smd rect (at 2 0 -90) (size 1 2) (layers "B.Cu"))
        (model "device.step"))
      (footprint "Test:Hole" (transform (translate 31 32)))
      (module "Legacy" (at 7 8 45) (transform (translate 99 99)))
    )"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let top = &board.components[0];
    assert_eq!(top.position, Point::from_mm(20.0, -30.0));
    assert!((top.rotation - 90.0).abs() < 1e-9);
    assert_eq!(top.models[0].offset.x, mm(1.0));
    assert_eq!(board.pads[0].position, Point::from_mm(20.0, -28.0));
    // KiCad stores pad angles in the board frame, even for nested pads.
    assert!((board.pads[0].rotation - 90.0).abs() < 1e-9);
    assert_eq!(board.nets[board.pads[0].net.unwrap()].name, "007");
    assert_eq!(board.texts[0].text.position, Point::from_mm(19.0, -30.0));
    assert_eq!(
        board.graphics[0].shape,
        Shape::Line {
            start: top.position,
            end: Point::from_mm(22.0, -30.0),
        }
    );
    assert_eq!(board.components[1].side, Side::Bottom);
    assert_eq!(board.components[1].position, Point::from_mm(-4.25, -12.0));
    assert_eq!(board.pads[1].position, Point::from_mm(-4.25, -14.0));
    assert_eq!(board.components[2].position, Point::from_mm(31.0, -32.0));
    assert_eq!(board.components[3].position, Point::from_mm(7.0, -8.0));
    let legacy = source
        .replace(
            "(transform (translate 20 30) (rotate 90) (scale 1 1))",
            "(at 20 30 90)",
        )
        .replace(
            "(transform (translate -4.25 12) (rotate -90))",
            "(at -4.25 12 -90)",
        )
        .replace("(transform (translate 31 32))", "(at 31 32)")
        .replace("(transform (translate 99 99))", "");
    assert_eq!(
        board,
        read_board("test.kicad_pcb", &legacy)
            .unwrap()
            .board
            .unwrap()
    );
}

#[test]
fn rounded_board_and_rotated_footprint_cutouts_keep_their_arcs() {
    let source = r#"(kicad_pcb
      (gr_rect (start 40 50) (end 10 20) (radius 3) (layer "Edge.Cuts"))
      (footprint "Test:Slot" (transform (translate 25 35) (rotate 45))
        (fp_rect (start -2 -1) (end 2 1) (radius 0.5) (layer "Edge.Cuts"))))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let arcs = |c: &Contour| {
        c.segments
            .iter()
            .filter(|s| matches!(s, PathSegment::Arc { .. }))
            .count()
    };
    assert_eq!(arcs(&board.outlines[0]), 4);
    assert_eq!(arcs(&board.cutouts[0]), 4);
    assert!(
        board.cutouts[0]
            .flatten(1000.0)
            .iter()
            .all(|p| p.distance(Point::from_mm(25.0, -35.0)) < 2_300_000.0)
    );
}

#[test]
fn wrapped_footprint_libraries_contain_exactly_one_definition() {
    let body =
        r#"(footprint "Test:Device" (pad "1" smd rect (at 1 2) (size 1 1) (layers "F.Cu")))"#;
    let wrapped = format!("(kicad_footprint_lib (version 20261031) {body})");
    let file = "device.kicad_mod";
    let design = read_any(file, &wrapped).unwrap();
    assert_eq!(design.source.version.as_deref(), Some("20261031"));
    assert_eq!(
        design.footprints,
        read_footprint(file, body).unwrap().footprints
    );
    assert!(read_any(file, "(kicad_footprint_lib)").is_err());
    assert!(read_footprint(file, &format!("(kicad_footprint_lib {body} {body})")).is_err());
}

/// KT-SEXPR-1.7: the rest of the board was lost at the first pad with such teardrops.
#[test]
fn a_board_with_the_teardrops_of_kicad_9_is_read_to_its_end() {
    let footprint = |name: &str| {
        format!(
            "(footprint \"L:{name}\" (layer \"F.Cu\") (at 1 2)
              (property \"Reference\" \"{name}\" (at 0 0) (layer \"F.SilkS\"))
              (pad \"1\" smd rect (at 0 0) (size 1 1) (layers \"F.Cu\")
                (teardrops (best_length_ratio 0.5) (max_length 1) (best_width_ratio 1) (max_width 2)
                  (curved_edges no)filter_ratio 0.9)
                  (enabled yes) (allow_two_segments yes) (prefer_zone_connections yes))
                (uuid \"b6a1c1f0-0000-4000-8000-000000000001\")))\n"
        )
    };
    let text = format!(
        "(kicad_pcb (version 20241229) (generator \"pcbnew\") (generator_version \"9.0\")\n{}{}\
         (segment (start 0 0) (end 5 0) (width 0.2) (layer \"F.Cu\")))",
        footprint("R1"),
        footprint("R2")
    );
    let design = read_any("a.kicad_pcb", &text).unwrap();
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let board = design.board.unwrap();
    assert_eq!((board.components.len(), board.pads.len()), (2, 2));
    assert_eq!(board.tracks.len(), 1);
}

#[test]
fn via_tenting_inherits_defaults_independently_on_each_side() {
    let source = r"(kicad_pcb (setup (tenting (front no) (back yes)))
      (via (at 1 1) (size 0.6)) (via (at 2 2) (size 0.6) (tenting (front yes)))
      (via (at 3 3) (size 0.6) (tenting (back no))) (via (at 4 4) (size 0.6) (tenting front))
      (via (at 5 5) (size 0.6) (tenting none)))";
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let sides: Vec<_> = board.vias.iter().map(tented_sides).collect();
    assert_eq!(
        sides,
        [
            [false, true],
            [true, true],
            [false, false],
            [true, false],
            [false, false]
        ]
    );
}

#[test]
fn copperless_apertures_keep_only_their_explicit_layers() {
    use ecad_model::layer::Layer;
    let board = read_board(
        "apertures.kicad_pcb",
        r#"(kicad_pcb
      (footprint "Test:Stencil" (layer "B.Cu")
        (pad "" smd rect (at 0 0) (size 1 1) (layers "B.Paste"))
        (pad "" smd rect (at 2 0) (size 1 1) (layers "B.Mask"))
        (pad "1" smd rect (at 4 0) (size 1 1) (layers "B.Cu" "B.Paste"))
        (pad "2" smd rect (at 6 0) (size 1 1))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let pads = &board.pads;
    assert_eq!(pads[0].copper, None);
    assert_eq!(pads[0].paste, [false, true]);
    assert_eq!(pads[0].mask, [false, false]);
    assert_eq!(pads[1].copper, None);
    assert_eq!(pads[1].mask, [false, true]);
    assert_eq!(pads[1].paste, [false, false]);
    assert!(
        pads[2]
            .copper
            .is_some_and(|c| c.contains(Layer::BOTTOM_COPPER))
    );
    assert!(
        !pads[2]
            .copper
            .is_some_and(|c| c.contains(Layer::TOP_COPPER))
    );
    assert!(
        pads[3]
            .copper
            .is_some_and(|c| c.contains(Layer::TOP_COPPER))
    );
}

#[test]
fn stackup_preserves_side_specific_coatings_and_finish_without_type_labels() {
    use ecad_model::geometry::Color;
    use ecad_model::layer::{Layer, StackMaterial};
    let board = read_board(
        "coatings.kicad_pcb",
        r##"(kicad_pcb (setup (stackup
        (layer "B.SilkS" (color "#000000"))
        (layer "B.Mask" (color "#10203080"))
        (layer "F.Mask" (color "Blue") (thickness 0.01))
        (layer "F.Paste")
        (layer "F.SilkS" (color "White"))
        (copper_finish "ENIG"))))"##,
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(board.finish.as_deref(), Some("ENIG"));
    assert_eq!(board.stackup.len(), 4);
    assert_eq!(
        board.stackup[0].layer,
        Some(Layer::Silkscreen(Side::Bottom))
    );
    assert_eq!(board.stackup[0].material, StackMaterial::Silkscreen);
    assert_eq!(board.stackup[0].color, Some(Color::rgb(0, 0, 0)));
    assert_eq!(
        board.stackup[1].layer,
        Some(Layer::SolderMask(Side::Bottom))
    );
    assert_eq!(board.stackup[1].color, Some(Color::rgba(16, 32, 48, 128)));
    assert_eq!(board.stackup[2].thickness, mm(0.01));
    assert_eq!(board.mask_color, Some(Color::rgb(26, 68, 148)));
    assert_eq!(board.silkscreen_color, Some(Color::rgb(240, 240, 236)));
}

#[test]
fn pad_margins_inherit_per_field_and_pad_tenting_leaves_mask_openings_alone() {
    let board = read_board(
        "pad-settings.kicad_pcb",
        r#"(kicad_pcb
        (setup (tenting front back) (pad_to_mask_clearance 0.12) (pad_to_paste_clearance -0.05))
        (footprint "chip" (solder_mask_margin 0.04)
          (pad "1" smd rect (size 1 2) (layers "F.Cu" "F.Mask" "F.Paste"))
          (pad "2" smd rect (size 1 2) (layers "F.Cu" "F.Mask" "F.Paste")
            (solder_mask_margin 0) (solder_paste_margin -0.1)))
        (footprint "pin"
          (pad "3" thru_hole circle (size 2 2) (layers "*.Cu" "*.Mask")
            (padstack (layer "F.Cu" (tenting (front yes))) (layer "B.Cu" (tenting (back yes))))
            (tenting (front no)))
          (pad "4" thru_hole circle (size 2 2) (layers "*.Cu" "*.Mask") (tenting front))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let pads = &board.pads;
    assert_eq!(pads[0].mask, [true, false]);
    assert_eq!(pads[0].mask_margin, Some(mm(0.04)));
    assert_eq!(pads[0].paste_margin, Some(mm(-0.05)));
    assert_eq!(pads[1].mask_margin, Some(0));
    assert_eq!(pads[1].paste_margin, Some(mm(-0.1)));
    assert_eq!(pads[2].mask_margin, Some(mm(0.12)));
    // KiCad uses a pad's `tenting` for nothing: the opening comes from `(layers …)` (KP1).
    assert_eq!(pads[2].mask, [true, true]);
    assert_eq!(pads[3].mask, [true, true]);
}

#[test]
fn pad_mask_openings_come_from_the_layer_set_only() {
    let board = read_board(
        "pad-tenting.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "chip" (layer "F.Cu")
          (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask" "F.Paste")
            (tenting (front none) (back none)))
          (pad "2" smd rect (at 2 0) (size 1 1) (layers "F.Cu" "F.Mask" "F.Paste")
            (tenting (front yes) (back yes)))
          (pad "3" smd rect (at 4 0) (size 1 1) (layers "F.Cu" "F.Paste")
            (tenting (front no) (back no)))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let masks: Vec<_> = board.pads.iter().map(|p| p.mask).collect();
    assert_eq!(masks, [[true, false], [true, false], [false, false]]);
}

#[test]
fn via_tenting_none_uses_the_board_default() {
    let source = r#"(kicad_pcb (setup (tenting (front no) (back no)))
      (via (at 1 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (tenting (front none) (back none)))
      (via (at 2 2) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (tenting (front yes) (back none))))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let sides: Vec<_> = board.vias.iter().map(tented_sides).collect();
    assert_eq!(sides, [[false, false], [true, false]]);
    // A side the board setting leaves out is not tented.
    let source = r"(kicad_pcb (setup (tenting (front yes))) (via (at 1 1) (size 0.6)))";
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    assert_eq!(tented_sides(&board.vias[0]), [true, false]);
}

/// KT-BOARD-3.6
#[test]
fn vias_are_filled_capped_plugged_and_covered_as_they_or_the_board_say() {
    let read = |version: u32| {
        let source = format!(
            r"(kicad_pcb (version {version})
          (setup (covering (front no) (back yes)) (plugging (front no) (back no)) (capping no) (filling yes))
          (via (at 1 1) (size 0.6))
          (via (at 2 2) (size 0.6) (covering (front none) (back none)) (plugging (front none) (back none))
            (capping none) (filling none))
          (via (at 3 3) (size 0.6) (covering (front yes) (back no)) (plugging (front yes) (back none))
            (capping yes) (filling no)))"
        );
        let board = read_board("test.kicad_pcb", &source)
            .unwrap()
            .board
            .unwrap();
        board.vias.iter().map(|v| v.protection).collect::<Vec<_>>()
    };
    let default = ViaProtection {
        filled: true,
        covered: [false, true],
        ..ViaProtection::default()
    };
    let own = ViaProtection {
        filled: false,
        capped: true,
        plugged: [true, false],
        covered: [true, false],
    };
    assert_eq!(read(20_250_228), [default, default, own]);
    // KiCad turns them off in files that are older than the settings.
    assert_eq!(read(20_250_227), [ViaProtection::default(); 3]);
}

#[test]
fn legacy_vias_on_mask_leave_vias_untented() {
    let tented = |plot: &str| {
        let source = format!(
            "(kicad_pcb (version 20171130) (setup (pcbplotparams {plot})) (via (at 1 1) (size 0.6)))"
        );
        tented_sides(
            &read_board("test.kicad_pcb", &source)
                .unwrap()
                .board
                .unwrap()
                .vias[0],
        )
    };
    assert_eq!(tented("(viasonmask true)"), [false, false]);
    assert_eq!(tented("(viasonmask false)"), [true, true]);
    assert_eq!(tented("(layerselection 0x010fc_ffffffff)"), [true, true]);
}

#[test]
fn copper_items_with_solder_mask_keep_their_copper_and_open_the_mask() {
    use ecad_model::layer::Layer;
    let board = read_board(
        "mask-items.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (setup (pad_to_mask_clearance 0.05))
        (segment (start 0 0) (end 1 0) (width 0.2) (layers "F.Cu" "F.Mask") (net 1 "A"))
        (arc (start 0 0) (mid 1 1) (end 2 0) (width 0.2) (layers "B.Cu" "B.Mask")
          (solder_mask_margin 0.1))
        (gr_rect (start 0 0) (end 1 1) (stroke (width 0.1) (type solid)) (fill no)
          (layers "F.Cu" "F.Mask"))
        (footprint "X" (layer "B.Cu")
          (fp_circle (center 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (fill no)
            (layers "B.Cu" "B.Mask"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(board.tracks.len(), 2);
    assert_eq!(board.tracks[0].layer, Layer::TOP_COPPER);
    assert_eq!(board.tracks[1].layer, Layer::BOTTOM_COPPER);
    let on = |layer| board.graphics.iter().filter(move |g| g.layer == layer);
    assert_eq!(on(Layer::TOP_COPPER).count(), 1);
    assert_eq!(on(Layer::BOTTOM_COPPER).count(), 1);
    let top_mask: Vec<_> = on(Layer::SolderMask(Side::Top))
        .map(|g| g.stroke.width)
        .collect();
    // Track 0.2 + 2 × 0.05 board margin; rectangle 0.1 + 2 × 0.05.
    assert_eq!(top_mask, [mm(0.3), mm(0.2)]);
    let bottom_mask: Vec<_> = on(Layer::SolderMask(Side::Bottom))
        .map(|g| g.stroke.width)
        .collect();
    assert_eq!(bottom_mask, [mm(0.4), mm(0.2)]);
}

#[test]
fn pad_shape_offset_moves_the_copper_and_leaves_the_hole_at_the_pad_origin() {
    use ecad_model::board::Pad;
    let board = read_board(
        "offset.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "Q" (layer "F.Cu") (at 10 10 90)
          (pad "1" thru_hole rect (at 1 0 90) (size 1.1 1.8) (drill 0.75 (offset 0 0.4))
            (layers "*.Cu" "*.Mask"))
          (pad "2" smd rect (at 3 0 90) (size 1 1) (drill (offset 0.5 0)) (layers "F.Cu"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let hole = |p: &Pad| p.position + p.drill.unwrap().offset.rotated(Point::ZERO, p.rotation);
    let pad = &board.pads[0];
    // The placed `at`: footprint (10, -10) Y-up, local (1, 0) turned 90° → (10, -9).
    let at = Point::from_mm(10.0, -9.0);
    assert_eq!(hole(pad), at);
    // The file offset (0, 0.4) is (0, -0.4) Y-up; turned by the pad's 90° it is (0.4, 0).
    assert_eq!(pad.position, Point::from_mm(10.4, -9.0));
    assert_eq!(pad.drill.unwrap().offset, Point::from_mm(0.0, 0.4));
    let smd = &board.pads[1];
    assert!(smd.drill.is_none());
    // Local (3, 0) turned 90° → (10, -7); offset (0.5, 0) turned 90° → (0, 0.5).
    assert_eq!(smd.position, Point::from_mm(10.0, -6.5));
}

#[test]
fn trapezoid_pads_keep_kicads_long_side() {
    use ecad_model::layer::Layer;
    let board = read_board(
        "trapezoid.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "T" (layer "F.Cu") (at 0 0)
          (pad "1" smd trapezoid (at 0 0) (size 3 2) (rect_delta 0.6 0) (layers "F.Cu"))
          (pad "2" smd trapezoid (at 5 0) (size 1.6 0.9) (rect_delta 0 0.4) (layers "F.Cu"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    // Length of the polygon side at the extreme of one axis, in the pad frame (Y up).
    let side = |pad: usize, along_x: bool, at_min: bool| {
        let copper = board.pads[pad].copper_on(Layer::TOP_COPPER).unwrap();
        let pts = copper.polygons()[0].outline.flatten(1000.0);
        let key = |p: &Point| if along_x { p.x } else { p.y };
        let other = |p: &Point| if along_x { p.y } else { p.x };
        let edge = if at_min {
            pts.iter().map(key).min().unwrap()
        } else {
            pts.iter().map(key).max().unwrap()
        };
        let on: Vec<_> = pts.iter().filter(|p| key(p) == edge).map(other).collect();
        on.iter().max().unwrap() - on.iter().min().unwrap()
    };
    // KiCad: pad 1 is 2.6 mm tall on its left (−X) side and 1.4 mm on its right.
    assert_eq!(side(0, true, true), mm(2.6));
    assert_eq!(side(0, true, false), mm(1.4));
    // Pad 2 is 2 mm wide at the bottom of the screen (−Y up) and 1.2 mm at the top.
    assert_eq!(side(1, false, true), mm(2.0));
    assert_eq!(side(1, false, false), mm(1.2));
}

#[test]
fn later_padstack_entries_replace_only_copper_within_the_span() {
    use ecad_model::board::PadShape;
    use ecad_model::layer::Layer;
    let pcb = r#"(kicad_pcb
        (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
        (setup (tenting front) (pcbplotparams (viasonmask true)))
        (footprint "P"
          (pad "1" thru_hole circle (size 2 2) (drill 0.8) (layers "*.Cu")
            (padstack (layer "Inner" (shape oval) (size 1.2 1.2))
                      (layer "In2.Cu" (shape rect) (size 1.6 1.6))
                      (layer "F.Mask" (shape oval) (size 4 4)))))
        (via blind (at 5 5) (size 2) (drill 0.8) (layers "F.Cu" "In1.Cu")
             (padstack (layer "Inner" (size 1.2)) (layer "In1.Cu" (size 1.6)))))"#;
    let board = read_board("stack.kicad_pcb", pcb).unwrap().board.unwrap();
    let pad = &board.pads[0];
    assert_eq!(pad.layer_overrides.len(), 2);
    assert_eq!(
        pad.copper_on(Layer::Copper(1)).unwrap().shape,
        PadShape::Oval
    );
    assert_eq!(
        pad.copper_on(Layer::Copper(2)).unwrap().shape,
        PadShape::Rect
    );
    let via = &board.vias[0];
    assert_eq!(via.layer_diameters, [(Layer::Copper(1), mm(1.6))]);
    assert_eq!(tented_sides(via), [true, true]);
}

#[test]
fn inner_padstack_entry_applies_to_every_inner_layer() {
    use ecad_model::board::PadShape;
    use ecad_model::layer::Layer;
    let design = read_board(
        "padstack.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
        (footprint "P" (layer "F.Cu")
          (pad "1" thru_hole rect (at 0 0) (size 3.048 1.524) (drill 0.8) (layers "*.Cu")
            (padstack (mode front_inner_back)
              (layer "Inner" (shape oval) (size 1.27 1.27))
              (layer "B.Cu" (shape rect) (size 2 2)))))
        (via (at 1 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu")
          (padstack (mode front_inner_back) (layer "Inner" (size 0.5)))))"#,
    )
    .unwrap();
    let board = design.board.unwrap();
    let pad = &board.pads[0];
    for inner in [Layer::Copper(1), Layer::Copper(2)] {
        let c = pad.copper_on(inner).unwrap();
        assert_eq!(c.shape, PadShape::Oval);
        assert_eq!(c.size.width, mm(1.27));
    }
    assert_eq!(
        pad.copper_on(Layer::TOP_COPPER).unwrap().shape,
        PadShape::Rect
    );
    assert_eq!(
        pad.copper_on(Layer::TOP_COPPER).unwrap().size.width,
        mm(3.048)
    );
    // The via's inner layers get their own land; the outer ones keep the via size.
    let via = &board.vias[0];
    for inner in [Layer::Copper(1), Layer::Copper(2)] {
        assert_eq!(via.diameter_on(inner), Some(mm(0.5)));
    }
    assert_eq!(via.diameter_on(Layer::TOP_COPPER), Some(mm(0.6)));
    assert_eq!(via.diameter_on(Layer::BOTTOM_COPPER), Some(mm(0.6)));
    assert!(
        !design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("via padstack")),
        "{:?}",
        design.diagnostics
    );
}

fn polygon_area(poly: &ecad_model::geometry::Polygon) -> f64 {
    use ecad_model::geometry::signed_area;
    signed_area(&poly.outline.flatten(1000.0)).abs()
        - poly
            .holes
            .iter()
            .map(|h| signed_area(&h.flatten(1000.0)).abs())
            .sum::<f64>()
}

#[test]
fn custom_pad_primitives_keep_arcs_rings_and_stroked_outlines() {
    use ecad_model::board::PadShape;
    let board = read_board(
        "custom.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "C" (layer "F.Cu")
          (pad "1" smd custom (at 0 0) (size 0.1 0.1) (layers "F.Cu")
            (options (clearance outline) (anchor circle))
            (primitives (gr_arc (start 1 0) (mid 0 -1) (end -1 0) (width 0.4))))
          (pad "2" smd custom (at 5 0) (size 0.1 0.1) (layers "F.Cu")
            (options (clearance outline) (anchor circle))
            (primitives
              (gr_circle (center 0 0) (end 1 0) (width 0.2) (fill no))
              (gr_bbox (start -1 -1) (end 1 1))
              (gr_poly (pts (xy 2 0) (xy 3 0) (xy 3 1)) (width 0.2))))))"#,
    )
    .unwrap();
    assert!(design_has_no_skips(&board));
    let board = board.board.unwrap();
    let PadShape::Custom { polygons } = &board.pads[0].shape else {
        panic!("custom pad")
    };
    // Anchor plus one band: half circle of radius 1 (length π) × 0.4 plus two half caps.
    assert_eq!(polygons.len(), 2);
    let band = polygon_area(&polygons[1]);
    let expected = std::f64::consts::PI * 1e6 * 0.4e6 + std::f64::consts::PI * 0.2e6 * 0.2e6;
    assert!(
        (band - expected).abs() / expected < 0.01,
        "{band} vs {expected}"
    );
    let PadShape::Custom { polygons } = &board.pads[1].shape else {
        panic!("custom pad")
    };
    // The unfilled circle is a ring: its centre is not copper.
    let ring = &polygons[1];
    assert_eq!(ring.holes.len(), 1);
    let ring_area = polygon_area(ring);
    let expected = std::f64::consts::PI * (1.1e6f64.powi(2) - 0.9e6f64.powi(2));
    assert!((ring_area - expected).abs() / expected < 0.01);
    // Anchor, ring, three edge strokes of the polygon and its fill; nothing for the number box.
    assert_eq!(polygons.len(), 6);
}

fn design_has_no_skips(design: &ecad_model::Design) -> bool {
    design
        .diagnostics
        .iter()
        .all(|d| !d.message.contains("primitive"))
}

#[test]
fn wide_and_nearly_closed_custom_pad_arcs_keep_their_copper() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20171130)
      (module "P" (layer F.Cu)
        (pad "1" smd custom (at 0 0) (size 0.2 0.2) (layers F.Cu)
          (primitives
            (gr_arc (start 10 0) (end 11 0) (angle 90) (width 4))
            (gr_arc (start 20 0) (end 22 0) (angle 360) (width 1))
            (gr_arc (start 30 0) (end 32 0) (angle 350) (width 1)))))
      (via (at 11 -1.5) (size 0.6) (drill 0.3) (remove_unused_layers yes))
      (via (at 22 0) (size 0.6) (drill 0.3) (remove_unused_layers yes))
      (via (at 20 0) (size 0.6) (drill 0.3) (remove_unused_layers yes))
      (via (at 32 -0.2) (size 0.6) (drill 0.3) (remove_unused_layers yes))
      (via (at 30 0) (size 0.6) (drill 0.3) (remove_unused_layers yes)))"#;
    let board = read_board("bands.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    // The wide start cap extends past the centre. The full and near-full turns
    // keep the copper where their ends meet, but both centres remain empty.
    let widths: Vec<_> = board
        .vias
        .iter()
        .map(|v| v.diameter_on(Layer::TOP_COPPER).unwrap())
        .collect();
    assert_eq!(widths, [mm(0.6), mm(0.6), mm(0.3), mm(0.6), mm(0.3)]);
}

#[test]
fn rounded_rectangles_keep_the_rectangular_fill_default_when_rotated() {
    let source = r#"(kicad_pcb (version 20250101)
      (gr_rect (start 0 0) (end 4 2) (radius 0.5) (layer "F.Cu") (width 0.2))
      (footprint "R" (at 10 20 35)
        (fp_rect (start 0 0) (end 4 2) (radius 0.5) (layer "F.Cu") (width 0.2))
        (fp_rect (start 0 0) (end 4 2) (radius 0.5) (layer "F.Cu") (width 0))
        (fp_rect (start 0 0) (end 4 2) (radius 0.5) (layer "F.Cu") (width 0.2) (fill yes))))"#;
    let board = read_board("round.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let fills: Vec<_> = board.graphics.iter().map(|g| g.filled).collect();
    assert_eq!(fills, [false, false, true, true]);
}

#[test]
fn legacy_graphics_get_kicads_fill_and_width_defaults() {
    let board = read_board(
        "legacy.kicad_pcb",
        r"(kicad_pcb (version 20171130)
        (gr_poly (pts (xy 0 0) (xy 1 0) (xy 1 1)) (layer F.SilkS) (width 0.1))
        (gr_poly (pts (xy 0 0) (xy 1 0) (xy 1 1)) (layer Edge.Cuts) (width 0.1))
        (gr_circle (center 0 0) (end 1 0) (layer F.SilkS) (width 0))
        (gr_line (start 0 0) (end 1 0) (layer F.SilkS) (width 0))
        (gr_rect (start 0 0) (end 1 1) (layer F.SilkS) (width 0.1) (fill hatch)))",
    )
    .unwrap()
    .board
    .unwrap();
    let filled: Vec<_> = board.graphics.iter().map(|g| g.filled).collect();
    // K5-9: a hatched rectangle is its outline plus hatch lines (pushed before it).
    assert_eq!(filled[..4], [true, false, true, false]);
    assert!(!filled[4..].iter().any(|f| *f), "{filled:?}");
    assert!(filled.len() > 5, "{}", filled.len());
    assert!(matches!(
        board.graphics.last().unwrap().shape,
        Shape::Rect { .. }
    ));
    assert_eq!(board.graphics[2].stroke.width, 0);
    assert_eq!(board.graphics[3].stroke.width, mm(0.1));
}

#[test]
fn non_plated_pads_keep_a_land_larger_than_the_hole() {
    use ecad_model::board::PadKind;
    use ecad_model::layer::Layer;
    let board = read_board(
        "npth.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "MountingHole" (layer "F.Cu")
          (pad "" np_thru_hole circle (at 0 0) (size 6 6) (drill 3) (layers "*.Cu" "*.Mask"))
          (pad "" np_thru_hole circle (at 10 0) (size 3 3) (drill 3) (layers "*.Cu" "*.Mask"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let land = &board.pads[0];
    assert_eq!(land.kind, PadKind::NonPlated);
    assert!(!land.drill.unwrap().plated);
    assert_eq!(land.size.width, mm(6.0));
    let copper = land.copper_on(Layer::TOP_COPPER).unwrap();
    assert_eq!(copper.size.width, mm(6.0));
    assert!(land.copper_on(Layer::BOTTOM_COPPER).is_some());
    assert!(board.pads[1].copper_on(Layer::TOP_COPPER).is_none());
}

#[test]
fn copperless_apertures_have_no_inherited_margins() {
    let board = read_board(
        "apertures.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
      (setup (pad_to_mask_clearance 0.1) (pad_to_paste_clearance -0.05))
      (footprint "Test:Stencil" (layer "F.Cu") (solder_mask_margin 0.2)
        (pad "" smd rect (at 0 0) (size 1 1) (layers "F.Paste"))
        (pad "" smd rect (at 2 0) (size 1 1) (layers "F.Mask"))
        (pad "1" smd rect (at 4 0) (size 1 1) (layers "F.Cu" "F.Paste" "F.Mask"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    for pad in &board.pads[..2] {
        assert_eq!((pad.mask_margin, pad.paste_margin), (Some(0), Some(0)));
    }
    assert_eq!(board.pads[2].mask_margin, Some(mm(0.2)));
    assert_eq!(board.pads[2].paste_margin, Some(mm(-0.05)));
}

#[test]
fn paste_ratio_inherits_and_grows_each_axis_by_its_own_size() {
    let board = read_board(
        "ratio.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
      (setup (pad_to_paste_clearance_ratio -0.1))
      (footprint "A" (layer "F.Cu")
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Paste"))
        (pad "2" smd rect (at 2 0) (size 1 2) (layers "F.Cu" "F.Paste")
          (solder_paste_margin 0.05) (solder_paste_margin_ratio -0.2))
        (pad "3" smd rect (at 4 0) (size 1 1) (layers "F.Cu" "F.Paste")
          (solder_paste_margin_ratio -0.5)))
      (footprint "B" (layer "F.Cu") (solder_paste_ratio -1)
        (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Paste"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let pads = &board.pads;
    let margins = |i: usize| {
        let pad = &pads[i];
        pad.paste_margins(&pad.copper_on(ecad_model::layer::Layer::TOP_COPPER).unwrap())
    };
    // The ratio is kept apart from the margin and applies to each axis' own size.
    assert_eq!(pads[0].paste_margin, None);
    assert_eq!(pads[0].paste_margin_ratio, Some(-0.1));
    assert_eq!(margins(0), (mm(-0.1), mm(-0.1)));
    assert_eq!(pads[0].paste, [true, false]);
    // 0.05 + round(1 mm × -0.2) across, 0.05 + round(2 mm × -0.2) along.
    assert_eq!(pads[1].paste_margin, Some(mm(0.05)));
    assert_eq!(margins(1), (mm(-0.15), mm(-0.35)));
    assert_eq!(pads[1].paste, [true, false]);
    // An aperture that closes up on an axis leaves no paste.
    assert_eq!(pads[2].paste, [false, false]);
    assert_eq!(pads[2].paste_margin_ratio, Some(-0.5));
    assert_eq!(pads[3].paste, [false, false]);
}

#[test]
fn padstack_apertures_follow_the_land_on_each_face() {
    let source = r#"(kicad_pcb (version 20250101)
      (setup (pad_to_paste_clearance -0.3) (pad_to_mask_clearance -0.3))
      (footprint "P"
        (pad "1" connect rect (size 0.5 1) (layers "F&B.Cu" "*.Paste" "*.Mask")
          (padstack (layer "B.Cu" (shape rect) (size 1 2))))
        (pad "2" connect rect (size 1 2) (layers "F&B.Cu" "*.Paste" "*.Mask")
          (padstack (layer "B.Cu" (shape rect) (size 1 0.5))))))"#;
    let board = read_board("paste.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let first = &board.pads[0];
    assert_eq!(first.paste, [false, true]);
    assert_eq!(first.mask_margin, Some(mm(-0.3)));
    assert_eq!(first.paste_polygons(Side::Top).len(), 0);
    let bounds = first.paste_polygons(Side::Bottom)[0].outline.bbox();
    assert_eq!(bounds.max - bounds.min, Point::from_mm(0.4, 1.4));
    assert_eq!(board.pads[1].paste, [true, false]);
}

#[test]
fn zero_margins_inherit_in_files_older_than_kicad_9() {
    let source = |version: &str| {
        format!(
            r#"(kicad_pcb (version {version}) (setup (pad_to_mask_clearance 0.05))
          (footprint "A" (layer "F.Cu")
            (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Mask") (solder_mask_margin 0))))"#
        )
    };
    let margin = |version| {
        read_board("m.kicad_pcb", &source(version))
            .unwrap()
            .board
            .unwrap()
            .pads[0]
            .mask_margin
    };
    assert_eq!(margin("20171130"), Some(mm(0.05)));
    assert_eq!(margin("20241229"), Some(0));
}

#[test]
fn footprint_zones_follow_the_file_frame_of_their_version() {
    let zone = r#"(zone (net 0) (net_name "") (layer "F.Cu") (keepout (tracks not_allowed))
            (polygon (pts (xy -1 -1) (xy 1 -1) (xy 1 1) (xy -1 1))))"#;
    let source = |version: &str, placement: &str| {
        format!(
            r#"(kicad_pcb (version {version})
          (footprint "Z" (layer "F.Cu") {placement} {zone}))"#
        )
    };
    let start = |text: &str| {
        let board = read_board("z.kicad_pcb", text).unwrap().board.unwrap();
        board.zones[0].outline.start
    };
    // New files store footprint zones in the footprint frame.
    assert_eq!(
        start(&source(
            "20261031",
            "(transform (translate 10 20) (rotate 90))"
        )),
        Point::from_mm(9.0, -21.0)
    );
    // Older files store them in board coordinates already.
    assert_eq!(
        start(&source("20241229", "(at 10 20 90)")),
        Point::from_mm(-1.0, 1.0)
    );
}

#[test]
fn zone_rule_areas_holes_and_legacy_stroked_fills() {
    let design = read_board(
        "zones.kicad_pcb",
        r#"(kicad_pcb (version 20171130)
        (zone (net 0) (net_name "") (layer "F.Cu") (placement (enabled yes) (sheetname "/"))
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10))))
        (zone (net 1) (net_name "GND") (layer "F.Cu") (min_thickness 0.3)
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10) (xy 0 10)))
          (polygon (pts (xy 2 2) (xy 3 2) (xy 3 3)))
          (filled_polygon (pts (xy 1 1) (xy 9 1) (xy 9 9) (xy 1 9))))
        (zone (net 1) (net_name "GND") (layer "B.Cu") (min_thickness 0.3)
          (filled_areas_thickness no)
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10) (xy 0 10)))
          (filled_polygon (pts (xy 1 1) (xy 9 1) (xy 9 9) (xy 1 9)))))"#,
    )
    .unwrap();
    let board = design.board.as_ref().unwrap();
    assert_eq!(board.zones[0].keepout, Some(KeepOut::NONE));
    assert_eq!(board.zones[1].keepout, None);
    // The stroked legacy fill reaches min_thickness / 2 beyond its stored points.
    let bbox = |zone: usize| {
        let mut b = ecad_model::geometry::BBox::default();
        for poly in &board.zones[zone].fill {
            for p in poly.outline.flatten(1000.0) {
                b.include(p);
            }
        }
        b
    };
    assert_eq!(bbox(1).width(), mm(8.3));
    assert_eq!(bbox(2).width(), mm(8.0));
    // The second `polygon` is a hole in the outline.
    assert_eq!(board.zones[1].holes.len(), 1);
    assert_eq!(
        board.zones[1].holes[0].bbox().min,
        Point::from_mm(2.0, -3.0)
    );
    assert!(
        board.zones[2].holes.is_empty(),
        "{:?}",
        board.zones[2].holes
    );
    assert!(
        !design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("zone outline hole")),
        "{:?}",
        design.diagnostics
    );
}

#[test]
fn renamed_copper_layers_resolve_through_the_layer_table() {
    use ecad_model::layer::Layer;
    let board = read_board(
        "v5.kicad_pcb",
        r"(kicad_pcb (version 20171130)
        (layers (0 Top signal) (1 GND power) (2 PWR power) (31 Bottom signal)
          (36 B.SilkS user) (37 F.SilkS user hide) (44 Edge.Cuts user))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer Top) (net 0))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer GND) (net 0))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer Bottom) (net 0))
        (module X (layer Top) (at 0 0)
          (pad 1 smd rect (at 0 0) (size 1 1) (layers Top F.Paste F.Mask))))",
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(board.copper_layer_count, 4);
    let layers: Vec<_> = board.tracks.iter().map(|t| t.layer).collect();
    assert_eq!(
        layers,
        [Layer::TOP_COPPER, Layer::Copper(1), Layer::BOTTOM_COPPER]
    );
    assert!(
        board.pads[0]
            .copper
            .is_some_and(|c| c.contains(Layer::TOP_COPPER))
    );
    // `hide` is a keyword, not a layer name.
    let silk = board
        .layers
        .iter()
        .find(|l| l.layer == Layer::Silkscreen(Side::Top))
        .unwrap();
    assert_eq!(silk.name, "F.SilkS");
    let gnd = board
        .layers
        .iter()
        .find(|l| l.layer == Layer::Copper(1))
        .unwrap();
    assert_eq!(gnd.name, "GND");
}

#[test]
fn footprint_files_accept_inner_copper_and_report_unknown_layers() {
    use ecad_model::layer::Layer;
    let design = read_footprint(
        "inner.kicad_mod",
        r#"(footprint "M" (version 20241229)
        (fp_line (start 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "In5.Cu"))
        (fp_line (start 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "Rescue"))
        (pad "1" thru_hole circle (at 0 0) (size 1 1) (drill 0.5) (layers "*In.Cu")))"#,
    )
    .unwrap();
    let board = &design.footprints[0];
    assert_eq!(board.graphics.len(), 1);
    assert_eq!(board.graphics[0].layer, Layer::Copper(5));
    assert_eq!(board.copper_layer_count, 7);
    assert!(
        design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("Rescue"))
    );
}

#[test]
fn library_layer_inference_ignores_field_values_and_recognizes_old_inner_names() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_footprint_lib (version 20260101)
        (footprint "In28.Cu" (property "Value" "In30.Cu")
          (fp_text user "In27.Cu" (layer "F.SilkS"))
          (pad "1" smd rect (size 2 2) (layers "In2.Cu")))
        (footprint "Old" (pad "1" smd rect (size 2 2) (layers "Inner14.Cu"))
          (fp_line (start 0 0) (end 1 1) (layer "Inner14.Cu") (width 0.1))))"#;
    let design = read_any("test.kicad_mod", source).unwrap();
    assert_eq!(design.footprints[0].copper_layer_count, 4);
    let old = &design.footprints[1];
    assert_eq!(old.copper_layer_count, 3);
    assert_eq!(old.pads[0].copper.unwrap().from, Layer::Copper(1));
    assert_eq!(old.graphics[0].layer, Layer::Copper(1));
}

#[test]
fn legacy_footprint_metadata_and_substitution_agree_with_drawn_fields() {
    let source = r#"(kicad_pcb (version 20171130)
        (module "Part" (layer F.Cu)
          (fp_text reference "J{slash}1" (layer F.SilkS))
          (fp_text value "~EN~" (layer F.Fab))
          (fp_text user "%R %V" (layer F.SilkS))))"#;
    let board = read_board("legacy.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    assert_eq!(board.components[0].designator, "J/1");
    assert_eq!(board.components[0].value, "~{EN}");
    assert_eq!(board.texts[2].text.text, "J/1 ~{EN}");
}

#[test]
fn board_edges_chain_within_ten_microns_and_open_edges_fall_back_to_their_bounding_box() {
    let source = |gap: f64| {
        format!(
            r#"(kicad_pcb (version 20241229)
        (gr_line (start 0 0) (end 10 0) (layer "Edge.Cuts") (width 0.1))
        (gr_line (start 10 0) (end 10 10) (layer "Edge.Cuts") (width 0.1))
        (gr_line (start 10 10) (end 0 10) (layer "Edge.Cuts") (width 0.1))
        (gr_line (start 0 10) (end 0 {gap}) (layer "Edge.Cuts") (width 0.1))
        (gr_circle (center 5 5) (end 6 5) (layer "Edge.Cuts") (width 0.1)))"#
        )
    };
    let read = |gap| read_board("edge.kicad_pcb", &source(gap)).unwrap();
    let closed = read(0.008);
    let board = closed.board.as_ref().unwrap();
    assert_eq!((board.outlines.len(), board.cutouts.len()), (1, 1));
    assert!(
        closed
            .diagnostics
            .iter()
            .all(|d| d.code != "kicad.pcb.open-outline")
    );
    let open = read(0.05);
    let board = open.board.as_ref().unwrap();
    assert_eq!((board.outlines.len(), board.cutouts.len()), (1, 1));
    let bbox = board.outlines[0].bbox();
    assert_eq!(bbox.min, Point::from_mm(0.0, -10.0));
    assert_eq!(bbox.max, Point::from_mm(10.0, 0.0));
    let warning: Vec<_> = open
        .diagnostics
        .iter()
        .filter(|d| d.code == "kicad.pcb.open-outline")
        .collect();
    assert_eq!(warning.len(), 1);
    assert!(warning[0].message.contains("1 open chain"));
}

#[test]
fn footprint_text_keeps_upright_unless_unlocked_and_board_text_keeps_its_angle() {
    use ecad_model::geometry::{HAlign, VAlign};
    let board = read_board(
        "texts.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (gr_text "G" (at 0 0 270) (layer "F.SilkS") (hide yes) (effects (font (size 1 1))))
        (gr_text "B" (at 0 0 180) (layer "B.SilkS") (effects (font (size 1 1)) (justify left bottom)))
        (footprint "F" (layer "F.Cu") (at 0 0)
          (fp_text user "U" (at 0 0 180) (layer "F.SilkS") (effects (font (size 1 1)) (justify left bottom)))
          (fp_text user "L" (at 0 0 180) (unlocked yes) (layer "F.SilkS") (effects (font (size 1 1))))
          (fp_text user "O" (at 0 0 225 unlocked) (layer "F.SilkS") (effects (font (size 1 1))))
          (fp_text user "R %R" (at 0 0 -90) (layer "F.SilkS") (effects (font (size 1 1)) (justify mirror)))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let t = &board.texts;
    let angles: Vec<_> = t.iter().map(|t| t.text.rotation).collect();
    assert_eq!(angles, [270.0, 180.0, 0.0, 180.0, 225.0, 90.0]);
    // Board text is always shown; the stored mirror flag is kept as is.
    assert!(t[0].text.visible);
    assert!(!t[1].text.style.mirrored);
    assert!(t[5].text.style.mirrored);
    // Keep-upright changes the drawn angle only, never the justification.
    assert_eq!(t[2].text.style.h_align, HAlign::Left);
    assert_eq!(t[2].text.style.v_align, VAlign::Bottom);
    // The KiCad 5 `%R` is the reference variable.
    assert_eq!(t[5].text.text, "R ");
}

#[test]
fn net_zero_and_empty_names_are_no_net() {
    let board = read_board(
        "nets.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (net 0 "") (net 1 "GND") (net 2 "/A{slash}B")
        (segment (start 0 0) (end 1 0) (width 0.2) (layer "F.Cu") (net 0))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer "F.Cu") (net 2))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer "F.Cu") (net ""))
        (segment (start 0 0) (end 1 0) (width 0.2) (layer "F.Cu") (net "/A{slash}B")))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let names: Vec<_> = board.nets.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["GND", "/A/B"]);
    let nets: Vec<_> = board.tracks.iter().map(|t| t.net).collect();
    assert_eq!(nets, [None, Some(1), None, Some(1)]);
}

#[test]
fn footprint_metadata_links_flags_and_canonical_properties() {
    let design = read_board(
        "meta.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "Logo" (layer "B.Cu") (at 1 2 -90)
          (uuid "fp-uuid")
          (path "/sheet-uuid/symbol-uuid")
          (property "Reference" "G1")
          (property "Datasheet" "https://example.invalid/ds.pdf")
          (property "Description" "A logo")
          (attr board_only exclude_from_pos_files)
          (pad "1" smd rect (at 0 0 -450) (size 1 1) (layers "B.Cu"))
          (dimension (type aligned) (layer "B.Fab"))
          (table (column_count 1) (layer "B.Fab"))
          (model (type extruded) (layer "B.Fab")))
        (module "Fid" (layer F.Cu) (at 0 0) (tstamp 5C8E3F8A) (attr virtual))
        (footprint "R" (layer "F.Cu") (at 0 0) (uuid "own") (property "Datasheet" "~")))"#,
    )
    .unwrap();
    let board = design.board.as_ref().unwrap();
    let logo = &board.components[0];
    assert!(logo.board_only && logo.exclude_from_position && !logo.exclude_from_bom);
    assert_eq!(logo.uid.as_deref(), Some("symbol-uuid"));
    assert!((logo.rotation - 270.0).abs() < 1e-9);
    assert!((board.pads[0].rotation - 270.0).abs() < 1e-9);
    assert_eq!(
        logo.properties["datasheet"],
        "https://example.invalid/ds.pdf"
    );
    assert_eq!(logo.properties["description"], "A logo");
    assert!(logo.models.is_empty(), "{:?}", logo.models);
    let fid = &board.components[1];
    assert!(fid.exclude_from_bom && fid.exclude_from_position && !fid.board_only);
    assert_eq!(fid.uid.as_deref(), Some("5C8E3F8A"));
    let r = &board.components[2];
    assert_eq!(r.uid.as_deref(), Some("own"));
    assert!(!r.properties.contains_key("datasheet"));
    let skipped: Vec<_> = design
        .diagnostics
        .iter()
        .filter(|d| d.code == "kicad.pcb.skipped")
        .map(|d| d.message.as_str())
        .collect();
    // K5-6: tables are read (this one has no cells); a dimension without points is skipped.
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert!(skipped.iter().any(|m| m.contains("extruded")));
    assert!(skipped.iter().any(|m| m.contains("dimension")));
}

#[test]
fn diagnostic_codes_follow_the_format_document_kebab_name_grammar() {
    let design = read_board(
        "diag.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (gr_line (start 0 0) (end 1 0) (layer "Nope") (width 0.1))
        (gr_line (start 0 0) (end 1 0) (layer "Edge.Cuts") (width 0.1))
        (dimension (type aligned) (layer "F.Fab"))
        (footprint "X" (layer "F.Cu") (pad "1" smd hexagon (at 0 0) (size 1 1) (layers "F.Cu"))))"#,
    )
    .unwrap();
    assert!(design.diagnostics.len() >= 4);
    for d in &design.diagnostics {
        let parts: Vec<_> = d.code.split('.').collect();
        assert_eq!(parts.len(), 3, "{}", d.code);
        assert_eq!(&parts[..2], ["kicad", "pcb"]);
        assert!(
            parts[2].chars().all(|c| c.is_ascii_lowercase() || c == '-'),
            "{}",
            d.code
        );
    }
}

#[test]
fn text_boxes_anchor_their_text_inside_the_box() {
    use ecad_model::geometry::{HAlign, VAlign};
    let board = read_board(
        "tbox.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (gr_text_box "T" (start 0 0) (end 10 4) (margins 1 1 1 1) (layer "F.SilkS")
          (effects (font (size 1 1)) (justify right bottom)) (border yes)
          (stroke (width 0.1) (type solid)))
        (gr_text_box "C" (start 0 0) (end 10 4) (margins 1 1 1 1) (layer "F.SilkS")
          (effects (font (size 1 1))))
        (gr_text_box "R" (pts (xy 0 0) (xy 0 -10) (xy 4 -10) (xy 4 0)) (angle 90)
          (margins 0.5 0.5 0.5 0.5) (layer "F.SilkS") (effects (font (size 1 1)) (justify left top))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let t = &board.texts;
    assert_eq!(t[0].text.position, Point::from_mm(9.0, -3.0));
    assert_eq!(
        (t[0].text.style.h_align, t[0].text.style.v_align),
        (HAlign::Right, VAlign::Bottom)
    );
    assert_eq!(t[1].text.position, Point::from_mm(5.0, -2.0));
    // Turned 90°, the text reads upwards and its top faces -X: its top-left corner is the
    // box's lower-left one (Y up), inset by the margins along the text's own axes.
    assert!((t[2].text.rotation - 90.0).abs() < 1e-9);
    assert_eq!(t[2].text.position, Point::from_mm(0.5, 0.5));
    // Only the first box has a border.
    assert_eq!(board.graphics.len(), 1);
}

#[test]
fn legacy_details_stackup_sublayers_net_classes_text_size_and_missing_drills() {
    let design = read_board(
        "legacy.kicad_pcb",
        r#"(kicad_pcb (version 20171130)
        (setup (stackup
          (layer "F.Cu" (type "copper") (thickness 0.035))
          (layer "dielectric 1" (type "core") (thickness 0.1) (material "FR4")
            addsublayer (thickness 0.2) (material "FR4"))
          (layer "B.Cu" (type "copper") (thickness 0.035))))
        (net 0 "") (net 1 "GND") (net 2 "VCC")
        (net_class Power "power nets" (clearance 0.3) (via_drill 0.35) (add_net GND) (add_net VCC))
        (gr_text "T" (at 0 0) (layer F.SilkS) (effects (font (thickness 0.15))))
        (gr_text "U" (at 0 0) (layer F.SilkS))
        (gr_text_box "V" (start 0 0) (end 5 5) (layer F.SilkS) (effects (justify left)))
        (via (at 1 1) (size 0.6) (layers F.Cu B.Cu) (net 1)))"#,
    )
    .unwrap();
    let board = design.board.as_ref().unwrap();
    let gap: Vec<_> = board.stackup[1..3].iter().map(|e| e.thickness).collect();
    assert_eq!(gap, [mm(0.1), mm(0.2)]);
    assert!(
        board
            .nets
            .iter()
            .all(|n| n.class.as_deref() == Some("Power"))
    );
    // `effects` without a size: KiCad's legacy 60 mil; no `effects`: the 50 mil default.
    assert_eq!(board.texts[0].text.style.height, mm(1.524));
    assert_eq!(board.texts[1].text.style.height, mm(1.27));
    assert_eq!(board.texts[2].text.style.height, mm(1.524));
    // The via leaves its drill out: its net class has it.
    assert_eq!(board.vias[0].drill, mm(0.35));
    assert_eq!(design.diagnostics, []);
}

/// Whether each side of a via is tented, top first.
fn tented_sides(via: &ecad_model::board::Via) -> [bool; 2] {
    [via.tented(Side::Top), via.tented(Side::Bottom)]
}

#[test]
fn via_mask_openings_grow_the_land_by_the_board_margin_on_sides_they_reach() {
    use ecad_model::board::ViaMask;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "B.Cu" signal))
      (setup (pad_to_mask_clearance 0.05) (tenting (front no) (back yes)))
      (via (at 1 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu"))
      (via (at 2 2) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (tenting (front yes) (back no)))
      (via blind (at 3 3) (size 0.6) (drill 0.3) (layers "In1.Cu" "B.Cu") (tenting (front no) (back no))))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let open = ViaMask::Open { diameter: mm(0.7) };
    assert_eq!(board.vias[0].mask, [open, ViaMask::Covered]);
    assert_eq!(board.vias[1].mask, [ViaMask::Covered, open]);
    // A blind via that does not reach the top opens no mask there.
    assert_eq!(board.vias[2].mask, [ViaMask::Covered, open]);
    // A negative margin never shrinks the opening below nothing.
    let source = r#"(kicad_pcb (setup (pad_to_mask_clearance -1) (tenting (front no) (back no)))
      (via (at 1 1) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu")))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    assert_eq!(board.vias[0].mask, [ViaMask::Covered; 2]);
}

#[test]
fn only_same_net_copper_connects_unused_lands_and_custom_voids_stay_empty() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
        (footprint "P"
            (pad "1" smd custom (at 0 0) (size 1 1) (layers "F.Cu") (net 1)
                (primitives (gr_circle (center 5 0) (end 7 0) (width 0.5) (fill no))))
            (pad "2" thru_hole rect (at 10 0) (size 2 2) (drill 1)
                (layers "*.Cu") (remove_unused_layers yes) (net 1))
            (pad "3" smd rect (at 15 0) (size 2 2) (layers "B.Cu") (net 2)))
        (via (at 5 0) (size 0.6) (drill 0.3) (remove_unused_layers yes) (net 1))
        (via (at 7 0) (size 0.6) (drill 0.3) (remove_unused_layers yes) (net 1))
        (via (at 15 0) (size 0.6) (drill 0.3) (remove_unused_layers yes) (net 1))
        (segment (start 5 0) (end 5 1) (width 0.2) (layer "B.Cu") (net 2))
        (segment (start 10 0) (end 10 2) (width 0.2) (layer "F.Cu") (net 1))
        (segment (start 10 0) (end 10 2) (width 0.2) (layer "B.Cu") (net 2))
        (net 1 "A") (net 2 "B") (net "Named"))"#;
    let board = read_board("layers.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    assert_eq!(board.tracks[0].net, Some(1));
    assert_eq!(board.vias[0].net, Some(0));
    assert_eq!(board.net_by_name("Named"), Some(2));
    let top = Layer::TOP_COPPER;
    let bottom = Layer::BOTTOM_COPPER;
    assert_eq!(board.vias[0].diameter_on(top), Some(mm(0.3)));
    assert_eq!(board.vias[0].diameter_on(bottom), Some(mm(0.3)));
    assert_eq!(board.vias[1].diameter_on(top), Some(mm(0.6)));
    assert_eq!(board.vias[2].diameter_on(bottom), Some(mm(0.3)));
    assert_eq!(board.pads[1].copper_on(top).unwrap().size.width, mm(2.0));
    assert_eq!(board.pads[1].copper_on(bottom).unwrap().size.width, mm(1.0));
}

/// KP6-1: KiCad's connectivity sees a conditionally flashed via or pad as its hole, so a track
/// keeps the land only where its stroke reaches the hole: `drill / 2 + width / 2` from the
/// hole axis, here 0.25 mm for the vias and 0.35 mm for the pads.
#[test]
fn unused_lands_follow_the_full_width_and_path_of_routed_copper() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
        (net 1 "A") (net 2 "B")
        (via (at 0 -0.22) (size 1) (drill 0.3) (remove_unused_layers yes) (net 1))
        (via (at 10 2.24) (size 1) (drill 0.3) (remove_unused_layers yes) (net 1))
        (via (at 10 0) (size 1) (drill 0.3) (remove_unused_layers yes) (net 1))
        (footprint "P"
            (pad "1" thru_hole rect (at 20 0) (size 2 2) (drill 0.5)
                (layers "*.Cu") (remove_unused_layers yes) (net 1))
            (pad "2" thru_hole rect (at 30 0) (size 2 2) (drill 0.5)
                (layers "*.Cu") (remove_unused_layers yes) (net 1)))
        (segment (start -2100 0.02) (end 3 0.02) (width 0.2) (layer "F.Cu") (net 1))
        (segment (start -3 0.06) (end 3 0.06) (width 0.2) (layer "B.Cu") (net 1))
        (segment (start -3 -0.22) (end 3 -0.22) (width 0.2) (layer "B.Cu") (net 2))
        (arc (start 8 0) (mid 10 2) (end 12 0) (width 0.2) (layer "F.Cu") (net 1))
        (arc (start 8 0) (mid 10 -2) (end 12 0) (width 0.2) (layer "B.Cu") (net 1))
        (segment (start 17 0) (end 23 0) (width 0.2) (layer "F.Cu") (net 1))
        (segment (start 27 0.34) (end 33 0.34) (width 0.2) (layer "F.Cu") (net 1))
        (segment (start 17 0.36) (end 33 0.36) (width 0.2) (layer "B.Cu") (net 1)))"#;
    let board = read_board("traces.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let top = Layer::TOP_COPPER;
    let bottom = Layer::BOTTOM_COPPER;
    // Both a very long straight track and a curved one graze a hole midway; on the bottom a
    // track crosses the land of the first via short of its hole.
    for via in &board.vias[..2] {
        assert_eq!(via.diameter_on(top), Some(mm(1.0)));
        assert_eq!(via.diameter_on(bottom), Some(mm(0.3)));
    }
    // Neither arc connects at the midpoint of its chord.
    for layer in [top, bottom] {
        assert_eq!(board.vias[2].diameter_on(layer), Some(mm(0.3)));
    }
    // A track across the hole with no end there, and one grazing the hole, keep the land;
    // one across the land 0.01 mm short of the hole does not.
    for pad in &board.pads {
        assert_eq!(pad.copper_on(top).unwrap().size.width, mm(2.0));
        assert_eq!(pad.copper_on(bottom).unwrap().size.width, mm(0.5));
    }
}

/// KP6-1: the arcs reach a 0.3 mm hole at 0.25 mm from their centre line. Each via is on a
/// board of its own, since close vias of one net keep each other's lands.
#[test]
fn via_land_contacts_use_the_circular_path_between_arc_chords() {
    use ecad_model::layer::Layer;
    // A 51-chord approximation moves the apex inward by almost 1 µm, reversing both the
    // 0.5 µm gap inside and the 0.5 µm overlap outside. Just past the end of the arc, only
    // the round cap can connect.
    let cases = [
        ("0 1.8495", false),
        ("0 2.3495", true),
        ("2.1 -0.2", true),
        ("2.1 -0.26", false),
        ("2.1 -0.25", true),
    ];
    for (at, connected) in cases {
        let source = format!(
            r#"(kicad_pcb
            (net 1 "A")
            (arc (start -2.1 0) (mid 0 2.1) (end 2.1 0) (width 0.2) (layer "F.Cu") (net 1))
            (arc (start 2.1 0) (mid 0 2.1) (end -2.1 0) (width 0.2) (layer "B.Cu") (net 1))
            (via (at {at}) (size 1) (drill 0.3) (remove_unused_layers yes) (net 1)))"#
        );
        let board = read_board("arc-vias.kicad_pcb", &source)
            .unwrap()
            .board
            .unwrap();
        let land = Some(mm(if connected { 1.0 } else { 0.3 }));
        for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
            assert_eq!(board.vias[0].diameter_on(layer), land, "{at}");
        }
    }
}

/// KP6-1: copper of a custom pad far from its hole does not keep the land; a track must reach
/// the hole wall (0.15 mm + 0.1 mm from its axis).
#[test]
fn traces_on_a_custom_pad_connect_only_if_they_reach_its_hole() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
        (footprint "P"
            (pad "1" thru_hole custom (size 1 1) (drill 0.3)
                (layers "*.Cu") (remove_unused_layers yes)
                (primitives (gr_circle (center 5 0) (end 7 0) (width 0.5) (fill no)))))
        (segment (start 5 0) (end 6.7 0) (width 0.2) (layer "F.Cu"))
        (segment (start 0.24 0) (end 5 0) (width 0.2) (layer "B.Cu")))"#;
    let board = read_board("void.kicad_pcb", source).unwrap().board.unwrap();
    let pad = &board.pads[0];
    assert_eq!(
        pad.copper_on(Layer::TOP_COPPER).unwrap().size.width,
        mm(0.3)
    );
    assert_eq!(
        pad.copper_on(Layer::BOTTOM_COPPER).unwrap().size.width,
        mm(1.0)
    );
}

/// KP6-1: a track ending within `drill / 2 + width / 2` (0.35 mm) of the hole axis keeps the
/// land, from either side; one ending 0.36 mm away does not, though it ends on the land.
#[test]
fn unused_land_detection_includes_track_ends_on_both_sides_of_a_hole() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
      (footprint "P"
        (pad "1" thru_hole rect (size 2 2) (drill 0.5) (layers "*.Cu")
          (remove_unused_layers yes)))
      (footprint "Q"
        (pad "1" thru_hole rect (at 10 0) (size 2 2) (drill 0.5) (layers "*.Cu")
          (remove_unused_layers yes)))
      (segment (start 0.34 0) (end 2 0) (width 0.2) (layer "F.Cu"))
      (segment (start -0.34 0) (end -2 0) (width 0.2) (layer "B.Cu"))
      (segment (start 10.36 0) (end 12 0) (width 0.2) (layer "F.Cu"))
      (segment (start 9.64 0) (end 8 0) (width 0.2) (layer "B.Cu")))"#;
    let board = read_board("edges.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
        assert_eq!(board.pads[0].copper_on(layer).unwrap().size.width, mm(2.0));
        assert_eq!(board.pads[1].copper_on(layer).unwrap().size.width, mm(0.5));
    }
}

/// KP6-1 (`unused_lands_need_copper_at_the_hole`): copper on the annular ring short of the
/// hole does not keep a land; a track across the hole with no end there does.
#[test]
fn unused_lands_need_copper_at_the_hole() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (net 1 "A")
      (via (at 30 10) (size 0.8) (drill 0.4) (layers "F.Cu" "B.Cu") (remove_unused_layers yes)
        (keep_end_layers no) (net 1))
      (segment (start 30.5 10) (end 35 10) (width 0.2) (layer "In1.Cu") (net 1))
      (segment (start 29 10) (end 31 10) (width 0.2) (layer "In2.Cu") (net 1)))"#;
    let board = read_board("hole.kicad_pcb", source).unwrap().board.unwrap();
    let via = &board.vias[0];
    let (land, none) = (Some(mm(0.8)), Some(mm(0.4)));
    assert_eq!(via.diameter_on(Layer::TOP_COPPER), none);
    assert_eq!(via.diameter_on(Layer::Copper(1)), none);
    assert_eq!(via.diameter_on(Layer::Copper(2)), land);
    assert_eq!(via.diameter_on(Layer::BOTTOM_COPPER), none);
}

/// KP6-1 (`stacked_vias_keep_their_shared_land`): vias count as connections. Two stacked
/// micro vias whose holes meet keep their land on the shared layer; a via whose hole touches
/// another via's fixed land keeps its land, one short of it does not.
#[test]
fn stacked_vias_keep_their_shared_land() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (net 1 "A")
      (via micro (at 5 5) (size 0.3) (drill 0.1) (layers "F.Cu" "In1.Cu")
        (remove_unused_layers yes) (keep_end_layers no) (net 1))
      (via micro (at 5 5) (size 0.3) (drill 0.1) (layers "In1.Cu" "In2.Cu")
        (remove_unused_layers yes) (keep_end_layers no) (net 1))
      (via (at 8 5) (size 0.6) (drill 0.3) (net 1))
      (via (at 8.35 5) (size 0.6) (drill 0.2) (remove_unused_layers yes) (net 1))
      (via (at 20 5) (size 0.6) (drill 0.3) (net 1))
      (via (at 20.5 5) (size 0.6) (drill 0.2) (remove_unused_layers yes) (net 1)))"#;
    let board = read_board("stacked.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let lands = |i: usize| -> Vec<Option<ecad_model::geometry::Coord>> {
        [
            Layer::TOP_COPPER,
            Layer::Copper(1),
            Layer::Copper(2),
            Layer::BOTTOM_COPPER,
        ]
        .iter()
        .map(|&l| board.vias[i].diameter_on(l))
        .collect()
    };
    let (land, hole) = (Some(mm(0.3)), Some(mm(0.1)));
    assert_eq!(lands(0), [hole, land, None, None]);
    assert_eq!(lands(1), [None, land, hole, None]);
    assert_eq!(lands(3), [Some(mm(0.6)); 4]);
    assert_eq!(lands(5), [Some(mm(0.2)); 4]);
}

/// KP6-1: a pad of another footprint over the hole keeps the land, a pad of the same
/// footprint does not, and two pads that both remove unused lands never keep each other's.
#[test]
fn only_pads_of_other_footprints_keep_a_pad_land() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
      (net 1 "A")
      (footprint "Same"
        (pad "1" thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "*.Cu")
          (remove_unused_layers yes) (net 1))
        (pad "2" thru_hole circle (at 1 0) (size 2 2) (drill 0.5) (layers "*.Cu") (net 1)))
      (footprint "Kept"
        (pad "1" thru_hole circle (at 10 0) (size 2 2) (drill 1) (layers "*.Cu")
          (remove_unused_layers yes) (net 1)))
      (footprint "Other"
        (pad "1" thru_hole circle (at 11 0) (size 2 2) (drill 0.5) (layers "*.Cu") (net 1)))
      (footprint "Both"
        (pad "1" thru_hole circle (at 20 0) (size 2 2) (drill 1) (layers "*.Cu")
          (remove_unused_layers yes) (net 1)))
      (footprint "Removing"
        (pad "1" thru_hole circle (at 20.5 0) (size 2 2) (drill 1) (layers "*.Cu")
          (remove_unused_layers yes) (net 1))))"#;
    let board = read_board("pads.kicad_pcb", source).unwrap().board.unwrap();
    let width = |i: usize, layer| board.pads[i].copper_on(layer).unwrap().size.width;
    for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
        assert_eq!(width(0, layer), mm(1.0));
        assert_eq!(width(2, layer), mm(2.0));
        assert_eq!(width(4, layer), mm(1.0));
        assert_eq!(width(5, layer), mm(1.0));
    }
}

#[test]
fn malformed_or_duplicate_layer_lists_do_not_add_copper() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
        (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
        (via (at 0 0) (size 1) (drill 0.5) (layers "B.Cu" "In2.Cu"))
        (via (at 2 0) (size 1) (drill 0.5) (layers "F.Cu" "Missing"))
        (via (at 4 0) (size 1) (drill 0.5) (layers "F.Cu" "F.Cu"))
        (footprint "J"
            (pad "1" connect rect (size 2 2) (layers "F&B.Cu"))
            (pad "2" smd circle (size 1 1) (layers "F.Cu" "F.Cu")))
        (zone (layers "F.Cu" "F.Cu" "Lost")
            (polygon (pts (xy 0 0) (xy 5 0) (xy 5 5)))
            (filled_polygon (layer "Unknown") (pts (xy 1 1) (xy 4 1) (xy 4 4)))
            (filled_polygon (pts (xy 2 2) (xy 3 2) (xy 3 3)))))"#;
    let design = read_board("layers.kicad_pcb", source).unwrap();
    let board = design.board.unwrap();
    // KP6-4: a via without a type token is through whatever copper pair it names, a repeated
    // one included; only a name that resolves to no copper drops it.
    assert_eq!(board.vias.len(), 2);
    for via in &board.vias {
        assert_eq!(via.span, ecad_model::layer::LayerSpan::THROUGH);
    }
    let inner = board.pads[0].copper_on(Layer::Copper(1)).unwrap();
    assert_eq!(
        inner.polygons(),
        Vec::<ecad_model::geometry::Polygon>::new()
    );
    assert!(board.pads[1].copper_on(Layer::BOTTOM_COPPER).is_none());
    assert_eq!(board.zones.len(), 1);
    assert_eq!(board.zones[0].fill.len(), 1);
    for name in ["Missing", "Lost", "Unknown", "F.Cu"] {
        assert!(
            design
                .diagnostics
                .iter()
                .any(|d| d.code == "kicad.pcb.unknown-layer" && d.message.contains(name))
        );
    }
}

#[test]
fn a_missing_sublayer_property_does_not_shift_the_others() {
    let source = r#"(kicad_pcb (setup (stackup
        (layer "dielectric 1" (type "core") (thickness 0.5) (loss_tangent 0.01)
            addsublayer (thickness 0.25) (epsilon_r 3)
            addsublayer (thickness 0.75) (epsilon_r 5) (loss_tangent 0.02)))))"#;
    let board = read_board("stack.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let read: Vec<_> = board
        .stackup
        .iter()
        .map(|e| (e.thickness, e.dielectric_constant, e.loss_tangent))
        .collect();
    let expected = [
        (mm(0.5), None, Some(0.01)),
        (mm(0.25), Some(3.0), None),
        (mm(0.75), Some(5.0), Some(0.02)),
    ];
    assert_eq!(read, expected);
}

#[test]
fn recorded_zone_connections_expand_copper_layer_groups() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb
        (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
        (via (at 0 0) (size 1) (drill 0.3) (remove_unused_layers yes)
            (zone_layer_connections "*In.Cu"))
        (via (at 5 0) (size 1) (drill 0.3) (remove_unused_layers yes)
            (zone_layer_connections "F&B.Cu")))"#;
    let board = read_board("groups.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    for layer in [Layer::Copper(1), Layer::Copper(2)] {
        assert_eq!(board.vias[0].diameter_on(layer), Some(mm(1.0)));
        assert_eq!(board.vias[1].diameter_on(layer), Some(mm(0.3)));
    }
    for layer in [Layer::TOP_COPPER, Layer::BOTTOM_COPPER] {
        assert_eq!(board.vias[0].diameter_on(layer), Some(mm(0.3)));
        assert_eq!(board.vias[1].diameter_on(layer), Some(mm(1.0)));
    }
}

#[test]
fn unused_via_layers_lose_their_land_where_nothing_connects() {
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (net 0 "") (net 1 "GND")
      (via (at 0 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (remove_unused_layers yes)
        (zone_layer_connections "In2.Cu"))
      (via (at 5 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (remove_unused_layers yes)
        (keep_end_layers yes))
      (via (at 10 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (start_end_only yes))
      (via (at 15 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu"))
      (via (at 20 0) (size 0.6) (drill 0.3) (layers "F.Cu" "B.Cu") (remove_unused_layers yes)
        (net 1 "GND"))
      (zone (net 1) (net_name "GND") (layer "In2.Cu")
        (polygon (pts (xy 18 -2) (xy 22 -2) (xy 22 2) (xy 18 2))))
      (segment (start 0.1 0) (end 3 0) (width 0.2) (layer "In1.Cu"))
      (segment (start 10 0) (end 12 0) (width 0.2) (layer "In1.Cu")))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let lands = |i: usize| -> Vec<Option<ecad_model::geometry::Coord>> {
        [
            Layer::TOP_COPPER,
            Layer::Copper(1),
            Layer::Copper(2),
            Layer::BOTTOM_COPPER,
        ]
        .iter()
        .map(|&l| board.vias[i].diameter_on(l))
        .collect()
    };
    let (land, none) = (Some(mm(0.6)), Some(mm(0.3)));
    // Track on In1, zone connection on In2, nothing on the outer layers.
    assert_eq!(lands(0), [none, land, land, none]);
    // The end layers stay.
    assert_eq!(lands(1), [land, none, none, land]);
    // Only the end layers, even where a track ends on the via.
    assert_eq!(lands(2), [land, none, none, land]);
    // No removal asked.
    assert_eq!(lands(3), [land; 4]);
    // Without recorded zone connections a zone of the via's net keeps the land.
    assert_eq!(lands(4), [none, none, land, none]);
}

/// KC2 (round 3): through-hole pads honour `remove_unused_layers` / `keep_end_layers` like
/// vias; a removed land becomes copper the size of the hole, and a track reaching the hole
/// (KP6-1: within `drill / 2 + width / 2` of its axis) keeps the land.
#[test]
fn unused_pad_layers_lose_their_land_where_nothing_connects() {
    use ecad_model::board::{PadCopper, PadShape};
    use ecad_model::geometry::Size;
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (footprint "L:J" (layer "F.Cu") (at 0 0)
        (pad "1" thru_hole rect (at 0 0) (size 2 1) (drill 0.8) (layers "*.Cu" "*.Mask")
          (remove_unused_layers yes) (keep_end_layers yes))
        (pad "2" thru_hole oval (at 10 0) (size 3 2) (drill oval 2 1) (layers "*.Cu" "*.Mask")
          (remove_unused_layers yes))
        (pad "3" thru_hole circle (at 20 0) (size 2 2) (drill 1) (layers "*.Cu" "*.Mask")))
      (segment (start 0.45 0) (end 3 0) (width 0.2) (layer "In1.Cu")))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let copper = |i: usize| -> Vec<Option<PadCopper>> {
        [
            Layer::TOP_COPPER,
            Layer::Copper(1),
            Layer::Copper(2),
            Layer::BOTTOM_COPPER,
        ]
        .iter()
        .map(|&l| board.pads[i].copper_on(l))
        .collect()
    };
    let full = |shape: PadShape, w: f64, h: f64| {
        Some(PadCopper {
            shape,
            size: Size::new(mm(w), mm(h)),
            offset: Point::ZERO,
        })
    };
    let rect = full(PadShape::Rect, 2.0, 1.0);
    let hole = full(PadShape::Circle, 0.8, 0.8);
    // The track ends on the copper and reaches the hole wall on In1; outer layers kept.
    assert_eq!(copper(0), [rect.clone(), rect.clone(), hole, rect]);
    let slot = full(PadShape::Oval, 2.0, 1.0);
    assert_eq!(copper(1), [slot.clone(), slot.clone(), slot.clone(), slot]);
    assert!(
        board.pads[2].layer_overrides.is_empty(),
        "{:?}",
        board.pads[2].layer_overrides
    );
}

/// KP6-2: KiCad opens the mask of a plated through-hole pad at its full shape whether its
/// outer land is flashed or not. A pad that loses both outer lands keeps
/// a bare hole as copper there and the whole pad as its mask opening.
#[test]
fn removed_outer_pad_land_keeps_the_full_mask_opening() {
    use ecad_model::board::{PadCopper, PadShape};
    use ecad_model::geometry::Size;
    use ecad_model::layer::Layer;
    let source = r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (footprint "L:J" (layer "F.Cu") (at 0 0)
        (pad "1" thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "*.Cu" "*.Mask")
          (remove_unused_layers yes) (keep_end_layers no))
        (pad "2" thru_hole circle (at 10 0) (size 2 2) (drill 1) (layers "*.Cu" "*.Mask")
          (remove_unused_layers yes) (keep_end_layers yes)))
      (segment (start 0.4 0) (end 5 0) (width 0.2) (layer "In1.Cu"))
      (segment (start 10.4 0) (end 15 0) (width 0.2) (layer "In1.Cu")))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    let circle = |d: f64| PadCopper {
        shape: PadShape::Circle,
        size: Size::new(mm(d), mm(d)),
        offset: Point::ZERO,
    };
    let removed = &board.pads[0];
    // The track reaches the hole on In1.Cu, so only that inner land stays.
    assert_eq!(removed.copper_on(Layer::Copper(1)), Some(circle(2.0)));
    for side in [Side::Top, Side::Bottom] {
        assert!(removed.mask_open(side), "{side:?}");
        assert_eq!(removed.surface_geometry(side), circle(1.0), "{side:?}");
        assert_eq!(removed.mask_geometry(side), circle(2.0), "{side:?}");
    }
    let kept = &board.pads[1];
    for side in [Side::Top, Side::Bottom] {
        assert_eq!(kept.surface_geometry(side), circle(2.0), "{side:?}");
        assert_eq!(kept.mask_geometry(side), circle(2.0), "{side:?}");
    }
}

#[test]
fn rule_areas_keep_their_restrictions_and_segment_fills_become_strokes() {
    let board = read_board(
        "zones.kicad_pcb",
        r#"(kicad_pcb (version 20171130)
        (zone (net 0) (net_name "") (layer "F.Cu")
          (keepout (tracks not_allowed) (vias allowed) (copperpour not_allowed))
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10))))
        (zone (net 0) (net_name "") (layer "F.Cu")
          (keepout (tracks allowed) (vias not_allowed) (pads not_allowed) (copperpour allowed)
            (footprints not_allowed))
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10))))
        (zone (net 1) (net_name "GND") (layer "B.Cu") (min_thickness 0.2)
          (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10) (xy 0 10)))
          (fill_segments (pts (xy 1 1) (xy 9 1)) (pts (xy 1 2) (xy 9 2)))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(
        board.zones[0].keepout,
        Some(KeepOut {
            tracks: true,
            vias: false,
            pads: false,
            pours: true,
            footprints: false,
        })
    );
    assert_eq!(
        board.zones[1].keepout,
        Some(KeepOut {
            tracks: false,
            vias: true,
            pads: true,
            pours: false,
            footprints: true,
        })
    );
    let fill = &board.zones[2].fill;
    assert_eq!(fill.len(), 2);
    let b = fill[0].outline.bbox();
    assert_eq!(
        (b.min, b.max),
        (Point::from_mm(0.9, -1.1), Point::from_mm(9.1, -0.9))
    );
}

#[test]
fn scaled_footprint_matches_kicad_10_99_copper_and_silkscreen_plots() {
    // Reduced from our own 10.99.0 board. Compare with the output of
    // kicad-cli pcb export gerbers --layers F.Cu,F.Silkscreen scaled.kicad_pcb.
    let source = include_str!("fixtures/scaled.kicad_pcb");
    let board = read_board("scaled.kicad_pcb", source)
        .unwrap()
        .board
        .unwrap();
    let tilted = &board.pads[3];
    assert_eq!(tilted.position, Point::from_mm(14.0, -16.0));
    assert_eq!((tilted.size.width, tilted.size.height), (mm(1.5), mm(3.0)));
    assert!((tilted.rotation - 135.0).abs() < 1e-9);
    // D10 and D11 are the reference and plain text strokes. D13 and D14 are the
    // text-box letters and border. Only the rectangle's coordinates scale.
    assert_eq!(board.texts[0].text.style.thickness, 150_002);
    assert_eq!(board.texts[1].text.style.thickness, 210_000);
    let boxed = &board.texts[2].text;
    assert_eq!(boxed.style.thickness, 100_001);
    assert_eq!((boxed.style.width, boxed.style.height), (mm(1.0), mm(1.0)));
    let frame = &board.graphics[1];
    assert_eq!(frame.stroke.width, 240_000);
    let bounds = frame.shape.bbox();
    assert_eq!(bounds.min, Point::from_mm(11.0, -18.0));
    assert_eq!(bounds.max, Point::from_mm(14.0, -8.0));
}

#[test]
fn footprint_scale_stretches_children_in_the_footprints_own_axes() {
    use ecad_model::board::PadShape;
    let source = r#"(kicad_pcb (version 20261031)
      (footprint "Test:Scaled" (layer "F.Cu")
        (transform (translate 10 0) (rotate 90) (scale 2 1))
        (property "Reference" "U1" (at 0 0 90) (layer "F.SilkS")
          (effects (font (size 1 1) (thickness 0.1))))
        (pad "1" smd rect (at 1 0 90) (size 1 1) (layers "F.Cu"))
        (pad "2" smd rect (at 0 0 180) (size 1 2) (layers "F.Cu"))
        (pad "3" thru_hole circle (at 0 1 90) (size 1 1) (drill 0.5) (layers "*.Cu"))
        (fp_circle (center 0 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "F.SilkS"))))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    // Pad 1 at local (1, 0): scaled to (2, 0), turned 90° to (0, 2), moved to (10, 2).
    let p1 = &board.pads[0];
    assert_eq!(p1.position, Point::from_mm(10.0, 2.0));
    assert_eq!((p1.size.width, p1.size.height), (mm(2.0), mm(1.0)));
    // A pad turned 90° against the footprint sees the scale with its axes swapped.
    let p2 = &board.pads[1];
    assert_eq!((p2.size.width, p2.size.height), (mm(1.0), mm(4.0)));
    // Round pads and holes take the mean scale so they stay round.
    let p3 = &board.pads[2];
    assert_eq!(p3.shape, PadShape::Circle);
    assert_eq!(p3.size.width, mm(1.5));
    assert_eq!(p3.drill.unwrap().diameter, mm(0.75));
    // The circle becomes an ellipse along the footprint's axes, turned with it.
    let circle = board
        .graphics
        .iter()
        .find(|g| matches!(g.shape, Shape::Ellipse { .. }))
        .expect("scaled circle");
    let Shape::Ellipse {
        center,
        radius_x,
        radius_y,
        rotation,
    } = circle.shape
    else {
        unreachable!()
    };
    assert_eq!(center, Point::from_mm(10.0, 0.0));
    assert_eq!((radius_x, radius_y), (mm(2.0), mm(1.0)));
    assert!((rotation - 90.0).abs() < 1e-9, "{rotation}");
    assert_eq!(circle.stroke.width, mm(0.15));
    // Text: width by the X scale, height by the Y scale, thickness by the mean.
    let text = &board.texts[0].text;
    assert_eq!((text.style.width, text.style.height), (mm(2.0), mm(1.0)));
    assert_eq!(text.style.thickness, mm(0.15));
    // The scale is applied, not reported.
    let diagnostics = read_board("test.kicad_pcb", source).unwrap().diagnostics;
    assert!(
        !diagnostics.iter().any(|d| d.message.contains("scale")),
        "{diagnostics:?}"
    );
}

#[test]
fn footprint_libraries_read_every_footprint_in_order() {
    use kicad_tools::read_footprints;
    let a = r#"(footprint "Lib:A" (pad "1" smd rect (at 1 2) (size 1 1) (layers "F.Cu")))"#;
    let b = r#"(footprint "Lib:B" (pad "1" smd rect (at 0 0) (size 2 2) (layers "F.Cu"))
      (pad "2" smd rect (at 3 0) (size 2 2) (layers "F.Cu")))"#;
    let file = "lib.kicad_mod";
    let library = format!("(kicad_footprint_lib (version 20261031) {a} {b})");
    let design = read_footprints(file, &library).unwrap();
    assert_eq!(design.source.version.as_deref(), Some("20261031"));
    let names: Vec<_> = design
        .footprints
        .iter()
        .map(|f| f.components[0].footprint.as_str())
        .collect();
    assert_eq!(names, ["A", "B"]);
    assert_eq!(design.footprints[1].pads.len(), 2);
    // Each entry reads as the same footprint on its own.
    assert_eq!(
        design.footprints[0],
        read_footprint(file, a).unwrap().footprints[0]
    );
    // `read_any` reads the whole library; `read_footprint` still wants exactly one.
    assert_eq!(read_any(file, &library).unwrap().footprints.len(), 2);
    assert!(read_footprint(file, &library).is_err());
    // A plain footprint file is a library of one; an empty library is an error.
    assert_eq!(read_footprints(file, a).unwrap().footprints.len(), 1);
    assert!(read_footprints(file, "(kicad_footprint_lib (version 1))").is_err());
}

/// RC K4-8: the board-level paste ratio is clamped like the pad-level one.
#[test]
fn board_paste_ratio_is_clamped() {
    for (ratio, expected) in [("1e300", Some(1.0)), ("-7", Some(-1.0)), ("nan", None)] {
        let source = format!(
            r#"(kicad_pcb (version 20241229)
          (setup (pad_to_paste_clearance_ratio {ratio}))
          (footprint "A" (layer "F.Cu")
            (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu" "F.Paste"))))"#
        );
        let board = read_board("ratio.kicad_pcb", &source)
            .unwrap()
            .board
            .unwrap();
        assert_eq!(board.pads[0].paste_margin_ratio, expected, "{ratio}");
    }
}

/// RC K4-3: a footprint text box stores its angle relative to the footprint.
#[test]
fn footprint_text_box_angle_is_relative_to_the_footprint() {
    let board = read_board(
        "fptbox.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (footprint "A" (layer "F.Cu") (at 100 100 90)
          (fp_text_box "T" (start 0 0) (end 10 4) (angle 0) (margins 0.5 0.5 0.5 0.5)
            (layer "F.SilkS") (effects (font (size 1 1)) (justify left top)))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let text = &board.texts.last().unwrap().text;
    assert!((text.rotation - 90.0).abs() < 1e-9, "{}", text.rotation);
    // Local box (0..10, 0..-4) turned 90° CCW about (100, -100): x 100..104, y -100..-90.
    // Reading up with its top facing -X, the top-left corner is (100, -100), inset by 0.5.
    assert_eq!(text.position, Point::from_mm(100.5, -99.5));
}

/// RC K4-11: text boxes older than the `border` token keep their border.
#[test]
fn kicad7_text_boxes_keep_their_border() {
    let board = read_board(
        "tbox7.kicad_pcb",
        r#"(kicad_pcb (version 20221018)
        (gr_text_box "B" (start 0 0) (end 10 4) (layer "F.SilkS")
          (effects (font (size 1 1))) (stroke (width 0.15) (type solid)))
        (gr_text_box "N" (start 0 0) (end 10 4) (layer "F.SilkS")
          (effects (font (size 1 1)))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    assert_eq!(board.graphics.len(), 1);
    assert_eq!(board.graphics[0].stroke.width, mm(0.15));
}

/// RC K4-1: a through-hole pad has a land only on the copper layers it lists.
#[test]
fn plated_through_hole_pads_on_a_board_have_lands_on_every_copper_layer() {
    use ecad_model::layer::Layer;
    let board = read_board(
        "tht.kicad_pcb",
        r#"(kicad_pcb (version 20241229)
        (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
        (footprint "A" (layer "F.Cu")
          (pad "1" thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "B.Cu" "B.Mask"))
          (pad "2" thru_hole circle (at 5 0) (size 2 2) (drill 1) (layers "F&B.Cu" "*.Mask"))
          (pad "3" thru_hole circle (at 10 0) (size 2 2) (drill 1) (layers "*.Cu" "*.Mask"))))"#,
    )
    .unwrap()
    .board
    .unwrap();
    let land = |pad: usize, layer: Layer| {
        board.pads[pad]
            .copper_on(layer)
            .map(|c| c.size.width)
            .unwrap()
    };
    // K5-1: since KiCad 9 a plated through-hole pad on a board has a land on every copper
    // layer, whatever it lists ("B.Cu" only, "F&B.Cu").
    for pad in 0..2 {
        for l in board.copper_layers() {
            assert_eq!(land(pad, l), mm(2.0), "pad {pad} {l:?}");
        }
    }
    // "*.Cu": lands everywhere, no overrides.
    assert!(
        board.pads[2].layer_overrides.is_empty(),
        "{:?}",
        board.pads[2].layer_overrides
    );
}

/// RC K4-5: the footprint side follows the board's own name for the bottom layer.
#[test]
fn kicad5_renamed_bottom_layer_puts_footprints_on_the_bottom() {
    let board = read_board(
        "k5.kicad_pcb",
        "(kicad_pcb (version 20171130) (host pcbnew \"5.1.9\")
        (layers (0 Top signal) (31 Bottom signal) (44 Edge.Cuts user))
        (module R (layer Bottom) (at 0 0)
          (pad 1 smd rect (at 0 0) (size 1 1) (layers Bottom))))",
    )
    .unwrap();
    // KP6-6: `host` is the legacy `generator` and holds no board content.
    assert!(board.diagnostics.is_empty(), "{:?}", board.diagnostics);
    let board = board.board.unwrap();
    assert_eq!(board.components[0].side, Side::Bottom);
}

/// KP6-4: KiCad reads a via's span from `(layers …)` only when the via is `blind`, `buried`
/// or `micro`; a via without a type is through whatever pair it names.
#[test]
fn a_via_without_a_type_token_is_through_whatever_its_layers_say() {
    use ecad_model::layer::{Layer, LayerSpan};
    let source = r#"(kicad_pcb (version 20241229)
        (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
        (via (at 10 10) (size 0.8) (drill 0.4) (layers "F.Cu" "In1.Cu"))
        (via (at 12 10) (size 0.8) (drill 0.4) (layers "In2.Cu" "In2.Cu"))
        (via blind (at 14 10) (size 0.8) (drill 0.4) (layers "F.Cu" "In1.Cu"))
        (via micro (at 16 10) (size 0.3) (drill 0.1) (layers "In2.Cu" "B.Cu")))"#;
    let design = read_board("vias.kicad_pcb", source).unwrap();
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let board = design.board.unwrap();
    let spans: Vec<LayerSpan> = board.vias.iter().map(|v| v.span).collect();
    assert_eq!(
        spans,
        [
            LayerSpan::THROUGH,
            LayerSpan::THROUGH,
            LayerSpan {
                from: Layer::TOP_COPPER,
                to: Layer::Copper(1)
            },
            LayerSpan {
                from: Layer::Copper(2),
                to: Layer::BOTTOM_COPPER
            },
        ]
    );
}

/// KP6-5: KiCad discards the drill of SMD and `connect` pads (old files carry a default size
/// there); the offset of such a drill still moves the copper.
#[test]
fn a_drill_on_a_surface_pad_is_ignored() {
    let source = r#"(kicad_pcb (version 20241229)
        (net 1 "A")
        (footprint "J" (layer "F.Cu") (at 0 0)
          (pad "1" smd rect (at 10 0) (size 1 1) (drill 0.3) (layers "F.Cu" "F.Mask") (net 1 "A"))
          (pad "2" connect rect (at 12 0) (size 1 1) (drill 0.3 (offset 0.5 0)) (layers "F.Cu"))
          (pad "3" thru_hole circle (at 14 0) (size 1 1) (drill 0.3) (layers "*.Cu"))))"#;
    let root = kicad_tools::sexpr::parse(source).unwrap();
    let drills = kicad_tools::pcb::footprint_nodes(&root)
        .flat_map(|fp| fp.children("pad"))
        .filter_map(kicad_tools::pcb::pad_drill);
    assert_eq!(drills.count(), 1);
    let board = read_board("smd.kicad_pcb", source).unwrap().board.unwrap();
    assert!(board.pads[0].drill.is_none(), "{:?}", board.pads[0].drill);
    assert!(board.pads[1].drill.is_none(), "{:?}", board.pads[1].drill);
    assert_eq!(board.pads[1].position, Point::from_mm(12.5, 0.0));
    assert_eq!(board.pads[2].drill.unwrap().diameter, mm(0.3));
}

/// RC K4-6: huge pads with `remove_unused_layers` stay cheap: the connection grid no longer
/// fills one cell per 2 mm of every pad (this took minutes before).
#[test]
fn huge_pads_with_unused_layer_removal_read_quickly() {
    use ecad_model::layer::Layer;
    use std::fmt::Write;
    let mut source = String::from(
        r#"(kicad_pcb (version 20241229)
      (layers (0 "F.Cu" signal) (1 "In1.Cu" signal) (2 "In2.Cu" signal) (31 "B.Cu" signal))
      (footprint "L:J" (layer "F.Cu") (at 0 0)"#,
    );
    for i in 0..16 {
        write!(
            source,
            r#"(pad "{i}" thru_hole circle (at {x} {y}) (size 1000 1000) (drill 1)
              (layers "*.Cu" "*.Mask") (remove_unused_layers yes))"#,
            x = (i % 4) * 1050 - 1575,
            y = (i / 4) * 1050 - 1575
        )
        .unwrap();
    }
    source.push_str(
        r#") (segment (start -1575 -1575) (end -1574 -1575) (width 0.2) (layer "In1.Cu")))"#,
    );
    let start = std::time::Instant::now();
    let board = read_board("huge.kicad_pcb", &source)
        .unwrap()
        .board
        .unwrap();
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    // The track ends inside the first pad on In1; In2 has nothing.
    assert_eq!(
        board.pads[0]
            .copper_on(Layer::Copper(1))
            .unwrap()
            .size
            .width,
        mm(1000.0)
    );
    assert_eq!(
        board.pads[1]
            .copper_on(Layer::Copper(1))
            .unwrap()
            .size
            .width,
        mm(1.0)
    );
    assert_eq!(
        board.pads[0]
            .copper_on(Layer::Copper(2))
            .unwrap()
            .size
            .width,
        mm(1.0)
    );
}

/// KP6-3: the land index holds each via and pad once for all its layers, within one budget
/// for the whole board, so a small file of large pads on many layers stays cheap.
#[test]
fn many_large_pads_on_many_layers_read_quickly() {
    use ecad_model::layer::Layer;
    use std::fmt::Write;
    let mut source = String::from(r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal)"#);
    for i in 1..31 {
        write!(source, r#" ({i} "In{i}.Cu" signal)"#).unwrap();
    }
    source.push_str(r#" (31 "B.Cu" signal)) (net 1 "A") (footprint "L:J" (layer "F.Cu")"#);
    for i in 0..300 {
        // Every other pad keeps its outer lands, so its copper is indexed.
        let keep = if i % 2 == 0 {
            "(keep_end_layers yes)"
        } else {
            ""
        };
        write!(
            source,
            r#"(pad "{i}" thru_hole rect (at {x} {y}) (size 126 126) (drill 0.5)
              (layers "*.Cu") (remove_unused_layers yes) {keep} (net 1 "A"))"#,
            x = (i % 20) * 130,
            y = (i / 20) * 130
        )
        .unwrap();
    }
    source.push_str(r#") (segment (start 0 0) (end 1 0) (width 0.2) (layer "In5.Cu") (net 1)))"#);
    assert!(source.len() < 64 * 1024, "{}", source.len());
    let start = std::time::Instant::now();
    let board = read_board("many.kicad_pcb", &source)
        .unwrap()
        .board
        .unwrap();
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    assert_eq!(board.copper_layer_count, 32);
    let width = |i: usize, layer| board.pads[i].copper_on(layer).unwrap().size.width;
    assert_eq!(width(0, Layer::Copper(5)), mm(126.0));
    assert_eq!(width(0, Layer::Copper(6)), mm(0.5));
    assert_eq!(width(0, Layer::TOP_COPPER), mm(126.0));
    assert_eq!(width(1, Layer::TOP_COPPER), mm(0.5));
    assert_eq!(width(299, Layer::Copper(5)), mm(0.5));
}

/// RC K4-12: ellipses and elliptical arcs (board version 20260508) are read, so an elliptical
/// board edge closes; an extruded 3D body gives the component its height.
#[test]
fn ellipses_and_extruded_bodies_are_read() {
    let design = read_board(
        "ellipse.kicad_pcb",
        r#"(kicad_pcb (version 20260508)
        (gr_ellipse (center 10 20) (major_radius 5) (minor_radius 3) (rotation_angle 30)
          (stroke (width 0.1) (type solid)) (fill no) (layer "Edge.Cuts"))
        (gr_ellipse_arc (center 0 0) (major_radius 2) (minor_radius 1) (rotation_angle 0)
          (start_angle 0) (end_angle 90) (stroke (width 0.1) (type solid)) (layer "F.SilkS"))
        (footprint "A" (layer "F.Cu") (at 50 50 90)
          (fp_ellipse (center 1 0) (major_radius 2) (minor_radius 1) (rotation_angle 0)
            (stroke (width 0.1) (type solid)) (fill no) (layer "F.SilkS"))
          (model (type extruded) (overall_height 1.5) (body_pcb_gap 0.1))))"#,
    )
    .unwrap();
    let board = design.board.as_ref().unwrap();
    assert!(
        !design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("ellipse")),
        "{:?}",
        design.diagnostics
    );
    assert_eq!(board.outlines.len(), 1);
    let Shape::Ellipse {
        center,
        radius_x,
        radius_y,
        rotation,
    } = board.graphics[0].shape
    else {
        panic!("{:?}", board.graphics[0].shape)
    };
    assert_eq!(center, Point::from_mm(10.0, -20.0));
    assert_eq!((radius_x, radius_y), (mm(5.0), mm(3.0)));
    // 30° from +X towards +Y in the Y-down file is clockwise in the model.
    assert!((rotation - 330.0).abs() < 1e-9, "{rotation}");
    let Shape::Polyline { points } = &board.graphics[1].shape else {
        panic!("{:?}", board.graphics[1].shape)
    };
    assert_eq!(points[0], Point::from_mm(2.0, 0.0));
    assert_eq!(*points.last().unwrap(), Point::from_mm(0.0, -1.0));
    // The footprint ellipse is placed and turned with its footprint.
    let Shape::Ellipse {
        center, rotation, ..
    } = board.graphics[2].shape
    else {
        panic!("{:?}", board.graphics[2].shape)
    };
    assert_eq!(center, Point::from_mm(50.0, -49.0));
    assert!((rotation - 90.0).abs() < 1e-9, "{rotation}");
    assert_eq!(board.components[0].height, Some(mm(1.5)));
}

#[test]
fn routed_lengths_die_lengths_and_stackup_permittivity() {
    let text = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
  (general (thickness 1.6))
  (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
  (setup (stackup
    (layer "F.Cu" (type "copper") (thickness 0.035))
    (layer "dielectric 1" (type "core") (thickness 1.51) (material "FR4") (epsilon_r 4.2) (loss_tangent 0.02))
    (layer "B.Cu" (type "copper") (thickness 0.035))))
  (net 0 "")
  (net 1 "CLK_P")
  (net 2 "CLK_N")
  (footprint "R" (layer "F.Cu") (at 0 0)
    (property "Reference" "U1" (at 0 0) (layer "F.SilkS"))
    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "CLK_P") (die_length 1.5) (die_delay 9))
    (pad "2" smd rect (at 0 2) (size 1 1) (layers "F.Cu") (net 2 "CLK_N")))
  (footprint "R" (layer "F.Cu") (at 10 0)
    (property "Reference" "J1" (at 0 0) (layer "F.SilkS"))
    (pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "CLK_P"))
    (pad "2" smd rect (at 0 2) (size 1 1) (layers "F.Cu") (net 2 "CLK_N")))
  (segment (start 0 0) (end 10 0) (width 0.25) (layer "F.Cu") (net 1))
  (segment (start 0 2) (end 10 2) (width 0.25) (layer "F.Cu") (net 2))
)"#;
    let mut board = read_board("len.kicad_pcb", text).unwrap().board.unwrap();
    board.update_lengths();
    assert_eq!(board.stackup[1].dielectric_constant, Some(4.2));
    assert_eq!(board.stackup[1].loss_tangent, Some(0.02));
    let die = board.pads[0].die.as_ref().expect("die length");
    assert_eq!((die.length, die.delay_ps), (mm(1.5), Some(9.0)));
    let net = &board.lengths.nets[0];
    assert_eq!(net.name, "CLK_P");
    assert_eq!(net.pairs[0].length, mm(11.5));
    assert_eq!(net.pairs[0].track_length, mm(10.0));
    assert_eq!(board.diff_pairs.len(), 1);
    assert_eq!(board.diff_pairs[0].name, "CLK");
    let seg = &board.lengths.diff_pairs[0].segments[0];
    assert_eq!(seg.skew, mm(1.5));
}

/// KT-BOARD-1.1
#[test]
fn user_layers_of_type_signal_are_not_copper() {
    let source = r#"(kicad_pcb (version 20240706)
        (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (39 "User.1" signal) (25 "Edge.Cuts" user)))"#;
    let board = read_board("test.kicad_pcb", source).unwrap().board.unwrap();
    assert_eq!(board.copper_layer_count, 2);
    assert_eq!(board.copper_layers().len(), 2);
}

/// KT-BOARD-4.5
#[test]
fn a_copper_zone_has_the_fill_settings_that_its_file_states() {
    use ecad_model::board::{Islands, PadJoin, Thermal, ZoneSettings};
    let settings = |zone: &str| {
        let text = format!(
            r#"(kicad_pcb (version 20241229) (net 1 "GND") (zone (net 1) (net_name "GND") {zone}
              (polygon (pts (xy 0 0) (xy 10 0) (xy 10 10)))))"#
        );
        let board = read_board("z.kicad_pcb", &text).unwrap().board.unwrap();
        board
            .zones
            .into_iter()
            .map(|z| z.settings)
            .collect::<Vec<_>>()
    };
    let relief = Thermal {
        gap: mm(0.4),
        spoke: mm(0.6),
    };
    let full = ZoneSettings {
        clearance: Some(mm(3.0)),
        min_width: Some(mm(0.3)),
        pads: Some(PadJoin::Thermal(relief)),
        islands: Some(Islands::Remove),
    };
    let zone = |word: &str, islands: &str| {
        settings(&format!(
            r#"(layers "F.Cu" "B.Cu") (connect_pads {word} (clearance 3)) (min_thickness 0.3)
            (fill yes (thermal_gap 0.4) (thermal_bridge_width 0.6) {islands})"#
        ))
    };
    assert_eq!(zone("", ""), [Some(full.clone()), Some(full)]);
    for (word, pads) in [
        ("yes", Some(PadJoin::Solid)),
        ("no", Some(PadJoin::Apart)),
        ("thru_hole_only", Some(PadJoin::ThermalHoles(relief))),
        ("some_day", None),
    ] {
        assert_eq!(zone(word, "")[0].as_ref().unwrap().pads, pads, "{word}");
    }
    for (mode, islands) in [
        ("(island_removal_mode 0)", Some(Islands::Remove)),
        (
            "(island_removal_mode 1) (island_area_min 10)",
            Some(Islands::Keep),
        ),
        (
            "(island_removal_mode 2) (island_area_min 2.5)",
            Some(Islands::RemoveBelow {
                area: 2_500_000_000_000,
            }),
        ),
        ("(island_removal_mode 2)", None),
        ("(island_removal_mode 7)", None),
    ] {
        assert_eq!(
            zone("", mode)[0].as_ref().unwrap().islands,
            islands,
            "{mode}"
        );
    }
    // Half a relief is none, and a figure below nothing is no figure.
    let half = r#"(layer "F.Cu") (connect_pads (clearance -1)) (min_thickness 0.2) (fill (thermal_gap 0.4))"#;
    let expected = ZoneSettings {
        min_width: Some(mm(0.2)),
        islands: Some(Islands::Remove),
        ..ZoneSettings::default()
    };
    assert_eq!(settings(half), [Some(expected)]);
    // Nothing is stated, a rule area, and an area of silkscreen.
    assert_eq!(settings(r#"(layer "F.Cu")"#), [None]);
    assert_eq!(
        settings(r#"(layer "F.Cu") (min_thickness 0.2) (keepout (tracks not_allowed))"#),
        [None]
    );
    assert_eq!(settings(r#"(layer "F.SilkS") (min_thickness 0.2)"#), [None]);
}

/// KT-BOARD-3.7: the fabrication property of a pad says what it is for, and no property says nothing.
#[test]
fn a_pad_says_what_it_is_for() {
    let property = |name: &str| {
        format!(
            r#"(pad "1" smd circle (at 0 0) (size 1 1) (property {name}) (layers "F.Cu" "F.Mask"))"#
        )
    };
    let pads = [
        property("pad_prop_bga"),
        property("pad_prop_heatsink"),
        property("pad_prop_testpoint"),
        property("pad_prop_fiducial_glob"),
        property("pad_prop_fiducial_loc"),
        property("pad_prop_mechanical"),
        property("pad_prop_castellated"),
        property("pad_prop_pressfit"),
        r#"(pad "2" connect rect (at 5 0) (size 1 1) (layers "F.Cu"))"#.to_owned(),
        property("pad_prop_unheard_of"),
        r#"(pad "3" smd rect (at 9 0) (size 1 1) (layers "F.Cu"))"#.to_owned(),
        r#"(pad "" smd rect (at 9 0) (size 1 1) (property pad_prop_heatsink) (layers "F.Paste"))"#
            .to_owned(),
    ]
    .concat();
    let source = format!(r#"(kicad_pcb (version 20241229) (footprint "U" (layer "F.Cu") {pads}))"#);
    let board = read_board("use.kicad_pcb", &source).unwrap().board.unwrap();
    let lands = board.fabrication.lands.iter();
    let found: Vec<_> = lands.map(|l| (l.owner, l.function)).collect();
    let stated = [
        LandFunction::Bga,
        LandFunction::Thermal,
        LandFunction::Test,
        LandFunction::Fiducial,
        LandFunction::Fiducial,
        LandFunction::Mechanical,
        LandFunction::Castellated,
        LandFunction::ThroughHole,
        LandFunction::Connector,
    ];
    let expected = stated.into_iter().enumerate();
    let expected: Vec<_> = expected
        .map(|(i, function)| (Owner::Pad(i), Some(function)))
        .collect();
    assert_eq!(found, expected);
    assert_eq!(board.pads.len(), 12);
}
