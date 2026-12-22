//! Length rules from the `.kicad_dru` file.

use ecad_model::Design;
use ecad_model::board::LengthRule;
use kicad_tools::read_project_with;

/// Reads the rules `dru` for a board with the nets CLK (0) and DAT (1).
fn read(dru: &str) -> (Vec<LengthRule>, Vec<(String, String)>) {
    let load = |name: &str| {
        Some(match name {
            "p.kicad_pro" => {
                r#"{"net_settings": {"netclass_patterns": [{"pattern": "*", "netclass": "HS"}]}}"#
                    .to_owned()
            }
            "p.kicad_pcb" => {
                r#"(kicad_pcb (version 20241229) (net 0 "") (net 1 "CLK") (net 2 "DAT"))"#
                    .to_owned()
            }
            "p.kicad_dru" => dru.to_owned(),
            _ => return None,
        })
    };
    let Design {
        board, diagnostics, ..
    } = read_project_with("p.kicad_pro", load).unwrap();
    let diagnostics = diagnostics
        .into_iter()
        .filter(|d| d.code != "kicad.project.no-schematic")
        .map(|d| (d.code, d.message))
        .collect();
    (board.unwrap().length_rules, diagnostics)
}

/// KP8-7: the condition is optional.
#[test]
fn a_rule_without_a_condition_has_every_net() {
    let (rules, diagnostics) = read(
        r#"(version 1)
        (rule all (constraint length (max 50mm)))
        (rule blank (condition " ") (constraint length (max 50mm)))
        (rule other (condition "A.Width > 1mm") (constraint length (max 50mm)))"#,
    );
    let nets: Vec<_> = rules.iter().map(|r| r.nets.as_slice()).collect();
    assert_eq!(nets, [&[0, 1][..], &[0, 1], &[]]);
    assert_eq!(rules[2].scope, "A.Width > 1mm");
    assert_eq!(diagnostics, []);
}

/// KP8-8: the last rule that matches applies.
#[test]
fn later_rules_come_first_by_priority() {
    let (rules, _) = read(
        r#"(version 1)
        (rule all (condition "A.NetClass == 'HS'") (constraint length (max 50mm)) (constraint skew (max 1mm)))
        (rule width (constraint track_width (min 0.2mm)))
        (rule clk (condition "A.NetName == 'CLK'") (constraint length (max 80mm)))"#,
    );
    let order: Vec<_> = rules.iter().map(|r| (&*r.name, r.priority)).collect();
    assert_eq!(
        order,
        [("all", Some(2)), ("all", Some(2)), ("clk", Some(1))]
    );
    assert_eq!(
        (&rules[0].nets[..], &rules[2].nets[..]),
        (&[0, 1][..], &[0][..])
    );
}

/// KP8-9: a byte order mark, a unit that stands apart, values out of range and unknown units.
#[test]
fn odd_values_of_a_rules_file_are_read_or_reported() {
    let (rules, diagnostics) = read(
        "\u{feff}# length (all\n(version 1)\n(rule a (constraint length (min 1e300mm) (max 2000 mil)))",
    );
    assert_eq!(diagnostics, []);
    assert_eq!(rules.len(), 1);
    assert_eq!(
        (rules[0].min, rules[0].max),
        (Some(2_147_483_637), Some(50_800_000))
    );

    let (rules, diagnostics) = read(
        r#"(version 1)
        (rule metric (constraint length (min 1mm) (max 5cm)))
        (rule sum (constraint skew (max 1 2)))
        (rule empty (constraint length (max)))
        (rule quoted (constraint length (max "3 mm")))"#,
    );
    let limits: Vec<_> = rules.iter().map(|r| (r.min, r.max, r.tolerance)).collect();
    assert_eq!(
        limits,
        [
            (Some(1_000_000), None, None),
            (None, None, None),
            (None, None, None),
            (None, Some(3_000_000), None)
        ]
    );
    assert_eq!(
        diagnostics,
        [(
            "kicad.project.unsupported".to_owned(),
            "3 length or skew limit(s) of the custom rules cannot be read and are not used \
             (rules `metric`, `sum`, `empty`)"
                .to_owned()
        )]
    );
}
