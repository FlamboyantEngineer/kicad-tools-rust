//! Clearances, track widths and via sizes from the files of a project.

use ecad_model::rules::{PairRule, Rules};
use kicad_tools::design_rules;

const PROJECT: &str = r#"{
  "board": { "design_settings": { "rules": {
    "min_clearance": 0.3, "min_track_width": 0.1, "min_via_diameter": 0.5, "min_through_hole_diameter": 0.25,
    "min_copper_edge_clearance": 0.4, "min_hole_to_hole": 0.2 } } },
  "net_settings": { "classes": [
    { "name": "Default", "clearance": 0.2, "track_width": 0.15, "via_diameter": 0.6, "via_drill": 0.3,
      "diff_pair_width": 0.2, "diff_pair_gap": 0.25 },
    { "name": "HS", "clearance": 0.5, "via_drill": 0.2, "diff_pair_width": 0.18, "diff_pair_gap": 0.35 },
    { "name": "Power", "track_width": 0.4 } ] }
}"#;

/// KT-PROJECT-8.1, KT-PROJECT-8.2
#[test]
fn classes_take_the_rest_from_default_and_keep_the_minimums() {
    let (rules, diagnostics) = design_rules(Some(PROJECT), None, None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(rules.default.clearance, 300_000);
    assert_eq!(rules.default.track_width, 150_000);
    assert_eq!(rules.classes["HS"].clearance, 500_000);
    assert_eq!(rules.classes["HS"].via_drill, 250_000);
    assert_eq!(rules.classes["HS"].via_diameter, 600_000);
    assert_eq!(rules.classes["Power"].track_width, 400_000);
    assert_eq!(rules.classes["Power"].clearance, 300_000);
    let pair = |width, gap| Some(PairRule { width, gap });
    assert_eq!(rules.classes["HS"].pair, pair(180_000, 350_000));
    assert_eq!(rules.classes["Power"].pair, pair(200_000, 300_000));
    assert_eq!(
        (rules.edge_clearance, rules.hole_to_hole),
        (400_000, 200_000)
    );
}

/// KT-PROJECT-8.1
#[test]
fn a_kicad_5_board_has_its_classes_itself() {
    let board = r#"(kicad_pcb (version 20171130)
        (setup (trace_min 0.2) (via_min_size 0.4) (via_min_drill 0.3))
        (net_class Default "" (clearance 0.25) (trace_width 0.15) (via_dia 0.8) (via_drill 0.4))
        (net_class HV "" (clearance 1.5) (trace_width 0.5) (via_dia 0.8) (via_drill 0.4) (add_net A)))"#;
    let (rules, diagnostics) = design_rules(None, Some(board), None);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(rules.default.track_width, 200_000);
    assert_eq!(rules.default.via_diameter, 800_000);
    assert_eq!(rules.classes["HV"].clearance, 1_500_000);
}

/// KT-PROJECT-8.3
#[test]
fn custom_rules_for_a_class_or_all_nets_count_and_others_are_reported() {
    let custom = r#"(version 1)
        (rule wide (condition "A.NetClass == 'Power'") (constraint track_width (min 0.5) (opt 0.8)))
        (rule all (constraint clearance (min 0.35)) (constraint edge_clearance (min 0.6mm)))
        (rule hv (condition "A.hasNetclass('HV')") (constraint clearance (min 40mil)))
        (rule low (condition "A.NetClass == 'Default'") (constraint clearance (min 0.1)))
        (rule vias (condition "A.Type == 'Via'") (constraint hole_size (min 0.35)))
        (rule off (severity ignore) (constraint clearance (min 9)))
        (rule timing (constraint length (max 10)))
        (rule inner (layer inner) (constraint clearance (min 9)))
        (rule pair (condition "A.NetClass == 'HS' && B.NetClass == 'HV'") (constraint clearance (min 9)))
        (rule ring (constraint annular_width (min 0.1)))"#;
    let (rules, diagnostics) = design_rules(Some(PROJECT), None, Some(custom));
    assert_eq!(rules.classes["Power"].track_width, 800_000);
    // The later rule goes first, also before the larger distance of the class.
    assert_eq!(rules.classes["HS"].clearance, 350_000);
    assert_eq!(rules.classes["HV"].clearance, 1_016_000);
    assert_eq!(rules.classes["HV"].track_width, 150_000);
    // Nothing is below the minimum of the board.
    assert_eq!(rules.default.clearance, 300_000);
    assert_eq!(rules.classes["HS"].via_drill, 350_000);
    assert_eq!(rules.edge_clearance, 600_000);
    let [found] = &diagnostics[..] else {
        panic!("{diagnostics:?}");
    };
    assert_eq!(found.code, "kicad.project.unsupported");
    assert_eq!(found.count, Some(3));
    assert!(found.message.ends_with("(annular_width, clearance)"));
}

/// KT-PROJECT-8.4
#[test]
fn a_design_without_sizes_says_so() {
    let (rules, diagnostics) = design_rules(None, Some("(kicad_pcb (version 20241229))"), None);
    assert_eq!(rules, Rules::default());
    assert_eq!(diagnostics[0].code, "kicad.project.no-net-classes");
    let (_, diagnostics) = design_rules(Some("{"), None, Some("(rule"));
    let codes: Vec<_> = diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(
        codes,
        [
            "kicad.project.invalid-project-file",
            "kicad.project.no-net-classes",
            "kicad.project.invalid-rules-file"
        ]
    );
}
