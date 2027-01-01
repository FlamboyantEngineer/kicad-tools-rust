//! Reading and changing the stack-up of a board file.

use ecad_model::Board;
use ecad_model::geometry::mm;
use ecad_model::layer::{Layer, StackEntry, StackMaterial};
use ecad_model::stackup::{
    DielectricKind, DielectricModel, EdgeConnector, StackLayer, Stackup, SurfaceFinish,
};
use kicad_tools::pcb::{StackupError, change_stackup, stackup_support};
use kicad_tools::read_board;

const FOUR: &str = r##"(kicad_pcb
	(version 20260601)
	(generator "pcbnew")
	(general
		(thickness 1.025)
		(legacy_teardrops no)
	)
	(layers
		(0 "F.Cu" signal)
		(4 "In1.Cu" power "GND plane")
		(6 "In2.Cu" signal)
		(2 "B.Cu" signal)
		(5 "F.SilkS" user "F.Silkscreen")
		(1 "F.Mask" user)
		(3 "B.Mask" user)
	)
	(setup
		(stackup
			(layer "F.SilkS" (type "Top Silk Screen") (color "White"))
			(layer "F.Paste" (type "Top Solder Paste"))
			(layer "F.Mask" (type "Top Solder Mask") (color "#11223380") (thickness 0.01))
			(layer "F.Cu" (type "copper") (thickness 0.035))
			(layer "dielectric 1" (type "prepreg") (color "FR4 natural") (thickness 0.1 locked) (material "PP") (epsilon_r 4.2) (loss_tangent 0.015) (spec_frequency 1000000000) (dielectric_model djordjevic_sarkar) (future 7)
				addsublayer (thickness 0.05) (material "PP2") (epsilon_r 3.1))
			(layer "In1.Cu" (type "copper") (thickness 0.0175))
			(layer "dielectric 2" (type "core") (thickness 0.6) (material "FR4") (epsilon_r 4.5))
			(layer "In2.Cu" (type "copper") (thickness 0.0175))
			(layer "dielectric 3" (type "prepreg") (thickness 0.15) (material "PP"))
			(layer "B.Cu" (type "copper") (thickness 0.035))
			(layer "B.Mask" (type "Bottom Solder Mask") (thickness 0.01))
			(copper_finish "ENIG")
			(dielectric_constraints yes)
			(edge_connector bevelled)
		)
		(pad_to_mask_clearance 0)
	)
	(net 0 "")
	(net 1 "In2.Cu")
	(gr_text "In2.Cu" (at 0 0) (layer "F.SilkS"))
	(segment (start 1 1) (end 2 1) (width 0.25) (layer "In2.Cu") (net 1))
	(via blind (at 2 1) (size 0.6) (drill 0.3) (layers "F.Cu" "In2.Cu") (net 1))
)
"##;

fn board(text: &str) -> Board {
    read_board("b.kicad_pcb", text).unwrap().board.unwrap()
}

fn change(text: &str, stack: &Stackup) -> (String, Vec<String>) {
    let changed = change_stackup("b.kicad_pcb", text, stack).unwrap();
    let messages = changed.diagnostics.into_iter().map(|d| d.message);
    (changed.text, messages.collect())
}

fn refusal(text: &str, stack: &Stackup) -> String {
    match change_stackup("b.kicad_pcb", text, stack) {
        Err(StackupError::Refused(why)) => why.join("; "),
        other => panic!("{other:?}"),
    }
}

fn at(stack: &Stackup, name: &str) -> usize {
    let found = stack.layers.iter().position(|l| l.entry.name == name);
    found.unwrap()
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// KT-BOARD-1.4, KT-BOARD-1.6
#[test]
fn every_property_is_read() {
    let b = board(FOUR);
    let s = b.stack();
    let first = &s.layers[at(&s, "dielectric 1")].entry;
    assert_eq!(first.kind, Some(DielectricKind::Prepreg));
    assert_eq!((first.thickness, first.thickness_locked), (mm(0.1), true));
    assert_eq!(first.substance, "PP");
    assert_eq!(first.properties.frequency_hz, Some(1e9));
    assert_eq!(
        first.properties.dielectric_model,
        Some(DielectricModel::DjordjevicSarkar)
    );
    let second = &s.layers[at(&s, "dielectric 1 (2)")].entry;
    assert_eq!(second.dielectric_constant, Some(3.1));
    assert_eq!(second.loss_tangent, None);
    assert!(b.build.impedance_controlled);
    assert_eq!(b.build.edge_connector, EdgeConnector::Bevelled);
    assert_eq!(s.finish[1].as_ref().unwrap().name, "ENIG");
    assert_eq!(
        s.layers[at(&s, "GND plane")].entry.layer,
        Some(Layer::Copper(1))
    );
}

/// KT-BOARD-10.1, KT-BOARD-10.2
#[test]
fn an_unchanged_stack_keeps_every_item() {
    let (text, notes) = change(FOUR, &board(FOUR).stack());
    assert_eq!(notes, Vec::<String>::new());
    assert_eq!(squeezed(&text), squeezed(FOUR));
}

/// KT-BOARD-10.1, KT-BOARD-10.2, KT-BOARD-10.3
#[test]
fn figures_change_in_place() {
    let mut s = board(FOUR).stack();
    let i = at(&s, "dielectric 2");
    let e = &mut s.layers[i].entry;
    e.thickness = mm(0.7);
    e.thickness_locked = true;
    e.substance = "370HR".to_owned();
    e.dielectric_constant = Some(4.04);
    e.loss_tangent = Some(0.021);
    e.properties.frequency_hz = Some(2e9);
    e.properties.glass_transition_c = Some(180.0);
    let i = at(&s, "dielectric 1");
    s.layers[i].entry.properties.dielectric_model = None;
    let finish = SurfaceFinish {
        name: "Immersion silver".to_owned(),
        ..SurfaceFinish::default()
    };
    s.finish = [Some(finish.clone()), Some(finish)];
    s.build.edge_plating = true;
    s.build.edge_connector = EdgeConnector::None;
    let (text, notes) = change(FOUR, &s);
    assert!(text.contains(
        r#"(layer "dielectric 2" (type "core") (thickness 0.7 locked) (material "370HR") (epsilon_r 4.04) (loss_tangent 0.021) (spec_frequency 2000000000))"#
    ), "{text}");
    assert!(text.contains("(future 7)") && text.contains("FR4 natural"));
    assert!(!text.contains("djordjevic"));
    assert!(text.contains(r#"(copper_finish "Immersion silver")"#));
    assert!(text.contains("(edge_plating yes)") && !text.contains("edge_connector"));
    assert!(text.contains("(thickness 1.125)"));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("glass transition"));
    let read = board(&text).stack();
    assert_eq!(read.finish, s.finish);
    assert_eq!(read.build, s.build);
}

fn new_layer(material: StackMaterial, thickness: f64, name: &str) -> StackLayer {
    StackLayer {
        was: None,
        entry: StackEntry {
            material,
            thickness: mm(thickness),
            name: name.to_owned(),
            dielectric_constant: (material == StackMaterial::Dielectric).then_some(4.0),
            ..StackEntry::default()
        },
    }
}

/// KT-BOARD-10.4
#[test]
fn copper_added_in_the_middle_moves_what_is_below() {
    let mut s = board(FOUR).stack();
    let i = at(&s, "GND plane") + 1;
    let added = [
        new_layer(StackMaterial::Dielectric, 0.1, "x"),
        new_layer(StackMaterial::Copper, 0.0175, "Signal"),
        new_layer(StackMaterial::Dielectric, 0.1, "y"),
        new_layer(StackMaterial::Copper, 0.0175, ""),
    ];
    s.layers.splice(i..i, added);
    let (text, notes) = change(FOUR, &s);
    let b = board(&text);
    assert_eq!(b.copper_layer_count, 6);
    assert_eq!(b.tracks[0].layer, Layer::Copper(4));
    assert_eq!(b.vias[0].span.to, Layer::Copper(4));
    assert!(text.contains(r#"(net 1 "In2.Cu")"#) && text.contains(r#"(gr_text "In2.Cu""#));
    let table = squeezed(&text);
    assert!(table.contains(
        r#"(0 "F.Cu" signal) (4 "In1.Cu" power "GND plane") (6 "In2.Cu" signal "Signal") (8 "In3.Cu" signal) (10 "In4.Cu" signal) (2 "B.Cu" signal) (5 "F.SilkS""#
    ), "{table}");
    // The permittivity needs a material beside it, or KiCad drops it.
    assert!(text.contains(r#"(material "Unnamed") (epsilon_r 4)"#));
    assert!(notes.iter().any(|n| n.contains("refill")), "{notes:?}");

    // And back again: both new layers are empty.
    let mut back = b.stack();
    let i = at(&back, "Signal");
    back.layers.drain(i - 1..i + 3);
    let (text, _) = change(&text, &back);
    assert_eq!(squeezed(&text), squeezed(FOUR));
}

/// KT-BOARD-10.4
#[test]
fn the_names_a_user_gave_the_outer_layers_stay() {
    // The keys that the model has for these layers, as in KiCad's own `interf_u` example.
    let named = FOUR
        .replace(r#""F.Cu" signal)"#, r#""F.Cu" signal "top_copper")"#)
        .replace(r#""B.Cu" signal)"#, r#""B.Cu" signal "bottom_copper")"#);
    let mut stack = board(&named).stack();
    let i = at(&stack, "GND plane") + 1;
    let added = [
        new_layer(StackMaterial::Dielectric, 0.1, "x"),
        new_layer(StackMaterial::Copper, 0.0175, ""),
        new_layer(StackMaterial::Dielectric, 0.1, "y"),
        new_layer(StackMaterial::Copper, 0.0175, ""),
    ];
    stack.layers.splice(i..i, added);
    let (text, _) = change(&named, &stack);
    assert!(text.contains(r#"(0 "F.Cu" signal "top_copper")"#), "{text}");
    assert!(text.contains(r#"(2 "B.Cu" signal "bottom_copper")"#));
}

/// KT-BOARD-10.2
#[test]
fn paste_stays_without_a_solder_mask() {
    let text = FOUR.replace(
        "\t\t\t(layer \"F.Mask\" (type \"Top Solder Mask\") (color \"#11223380\") (thickness 0.01))\n",
        "",
    );
    assert_ne!(text, FOUR);
    let mut stack = board(&text).stack();
    let core = at(&stack, "dielectric 2");
    stack.layers[core].entry.thickness = mm(0.7);
    let (out, notes) = change(&text, &stack);
    assert_eq!(notes, [""; 0]);
    let place = |what: &str| out.find(what).unwrap_or_else(|| panic!("{what} is gone"));
    assert!(place("(layer \"F.SilkS\" (type") < place("(layer \"F.Paste\""));
    assert!(place("(layer \"F.Paste\"") < place("(layer \"F.Cu\" (type"));
    assert_eq!(out.matches("\"F.Paste\"").count(), 1);
}

#[test]
fn a_layer_in_use_stays() {
    let mut s = board(FOUR).stack();
    let i = at(&s, "In2.Cu");
    s.layers.drain(i..i + 2);
    // One of the pair is empty, the other has a track and the end of a via.
    let i = at(&s, "GND plane");
    s.layers.drain((i - 1)..=i);
    let why = refusal(FOUR, &s);
    assert!(why.contains("In2.Cu cannot be removed: 2 items"), "{why}");
}

/// KT-BOARD-10.5
#[test]
fn what_kicad_cannot_hold_is_refused() {
    let old = board(FOUR).stack();
    let mut odd = old.clone();
    let i = at(&odd, "GND plane");
    odd.layers.drain((i - 1)..=i);
    assert!(refusal(FOUR, &odd).contains("even number"));

    let mut stiff = old.clone();
    stiff
        .layers
        .push(new_layer(StackMaterial::Stiffener, 0.3, "steel"));
    assert!(refusal(FOUR, &stiff).contains("steel"));

    let mut outside = old;
    outside
        .layers
        .push(new_layer(StackMaterial::Dielectric, 0.3, "film"));
    assert!(refusal(FOUR, &outside).contains("film"));

    let mut deep = board(FOUR).stack();
    let i = at(&deep, "GND plane") + 1;
    let pairs = (0..30).flat_map(|_| {
        [
            new_layer(StackMaterial::Dielectric, 0.1, ""),
            new_layer(StackMaterial::Copper, 0.0175, ""),
        ]
    });
    deep.layers.splice(i..i, pairs);
    assert_eq!(deep.copper().len(), 34);
    assert!(refusal(FOUR, &deep).contains("32"));
    deep.layers.drain(i..i + 4);
    assert_eq!(board(&change(FOUR, &deep).0).stack().copper().len(), 32);
}

/// KT-BOARD-10.8
#[test]
fn a_file_stores_what_its_support_says() {
    for version in ["20241229", "20260601"] {
        let mut text = FOUR.replace("20260601", version);
        if version == "20241229" {
            // Files of this version do not have them.
            text = text
                .replace(" (spec_frequency 1000000000)", "")
                .replace(" (dielectric_model djordjevic_sarkar)", "");
        }
        let mut asked = board(&text).stack();
        for layer in &mut asked.layers {
            let e = &mut layer.entry;
            if e.material != StackMaterial::Dielectric {
                continue;
            }
            e.thickness_locked = true;
            e.dielectric_constant = Some(3.5);
            e.loss_tangent = Some(0.01);
            e.properties.frequency_hz = Some(5e9);
            e.properties.dielectric_model = Some(DielectricModel::DjordjevicSarkar);
            e.properties.glass_transition_c = Some(170.0);
            e.properties.density_g_cm3 = Some(1.9);
        }
        let changed = change_stackup("b.kicad_pcb", &text, &asked).unwrap();
        let read = board(&changed.text).stack();
        assert_eq!(changed.stack, read);
        let source = read_board("b", &text).unwrap().source;
        assert_eq!(source.version.as_deref(), Some(version));
        let support = stackup_support(source.version.as_deref());
        // KiCad names the layers that have no name of a user.
        let nameless = |stack: &Stackup| {
            let mut stack = stack.clone();
            for layer in &mut stack.layers {
                layer.entry.name.clear();
            }
            stack
        };
        assert_eq!(nameless(&read), nameless(&support.trimmed(&asked)));

        assert_eq!(changed.lost.len(), 4);
        for lost in &changed.lost {
            assert_eq!(lost.properties.density_g_cm3, Some(1.9));
            assert_eq!(lost.properties.glass_transition_c, Some(170.0));
            assert_eq!(
                lost.properties.frequency_hz.is_some(),
                version == "20241229"
            );
        }
        let again = change_stackup("b.kicad_pcb", &changed.text, &changed.stack).unwrap();
        assert_eq!((again.lost, again.diagnostics), (vec![], vec![]));
    }
}

/// KT-BOARD-10.6
#[test]
fn a_board_without_a_stack_gets_one() {
    let plain = r#"(kicad_pcb (version 20240108) (general (thickness 1.6))
	(layers (0 "F.Cu" signal) (31 "B.Cu" signal))
	(setup (pad_to_mask_clearance 0.1))
	(segment (start 1 1) (end 2 1) (width 0.25) (layer "B.Cu") (net 0)))"#;
    let bare = plain.replace("(setup (pad_to_mask_clearance 0.1))\n", "");
    for source in [plain, &bare] {
        let mut s = board(source).stack();
        assert!(s.assumed);
        let core = s.copper()[0] + 1;
        s.layers[core].entry.thickness = mm(0.71);
        s.layers[core].entry.properties.frequency_hz = Some(1e9);
        let (text, notes) = change(source, &s);
        let b = board(&text);
        assert!(!b.stack().assumed);
        assert_eq!(b.thickness, mm(0.8));
        assert_eq!(b.stackup[core].substance, "FR4");
        assert!(text.contains(r#"(layer "B.Paste" (type "Bottom Solder Paste"))"#));
        // KiCad 8 does not know the frequency.
        assert!(!text.contains("spec_frequency"));
        assert!(notes.iter().any(|n| n.contains("frequency")), "{notes:?}");
    }
}

/// KT-BOARD-10.7
#[test]
fn line_ends_stay() {
    let windows = FOUR.replace('\n', "\r\n");
    let mut s = board(&windows).stack();
    s.build.impedance_controlled = false;
    let (text, _) = change(&windows, &s);
    assert!(text.contains("(dielectric_constraints no)"));
    assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
}

/// KT-BOARD-1.6: the file says that edges are plated and not which.
#[test]
fn a_plated_edge_without_a_place_is_reported() {
    let text = |setup: &str| {
        format!(
            "(kicad_pcb (version 20240108) (general (thickness 1.6)) (setup (stackup {setup})))"
        )
    };
    let read = |setup| read_board("b.kicad_pcb", &text(setup)).unwrap();
    let is_said = |design: &ecad_model::Design| {
        let mut notes = design.diagnostics.iter();
        notes.any(|d| d.code == "kicad.pcb.unsupported" && d.message.contains("edge plating"))
    };
    let plated = read("(edge_plating yes)");
    let board = plated.board.as_ref().unwrap();
    assert!(board.build.edge_plating && board.plated_edges.is_empty() && is_said(&plated));
    assert!(!is_said(&read("(edge_plating no)")));
}
