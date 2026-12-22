//! Settings of a `.kicad_pro` file: repeated keys, escapes and values out of range.

use std::collections::HashMap;

use ecad_model::Design;
use kicad_tools::{Error, read_project_with};

const PCB: &str = r#"(kicad_pcb (version 20241229) (layers (0 "F.Cu" signal) (2 "B.Cu" signal)) (gr_text "${V}" (at 0 0) (layer "F.SilkS")))"#;
const SCH: &str = r#"(kicad_sch (version 20250114) (uuid "11111111-1111-1111-1111-111111111111") (text "hello" (at 1 1 0)))"#;

fn codes(design: &Design) -> Vec<&str> {
    design.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

fn project(files: &[(&str, &str)], name: &str) -> Result<Design, Error> {
    let files: HashMap<&str, &str> = files.iter().copied().collect();
    read_project_with(name, |path| files.get(path).map(|t| (*t).to_owned()))
}

/// KC8-7, KT-PROJECT-1.4: the last value of a repeated key counts, at every level.
#[test]
fn the_last_value_of_a_repeated_key_counts() {
    for pro in [
        r#"{"text_variables":{"V":"old","V":"new"}}"#,
        r#"{"text_variables":{"V":"old"},"text_variables":{"V":"new"}}"#,
    ] {
        let design = project(&[("p.kicad_pro", pro), ("p.kicad_pcb", PCB)], "p.kicad_pro").unwrap();
        assert_eq!(design.board.unwrap().texts[0].text.text, "new", "{pro}");
    }
    let pro = r#"{"schematic":{"bus_aliases":{"B":["OLD"],"B":["NEW"]}}}"#;
    let design = project(&[("p.kicad_pro", pro), ("p.kicad_sch", SCH)], "p.kicad_pro").unwrap();
    let sheet = &design.schematic.unwrap().sheets[0];
    assert_eq!(sheet.bus_aliases["B"], ["NEW"]);
}

/// KS8-3, KT-PROJECT-2.2: labels lose their escapes, so the aliases do too.
#[test]
fn bus_aliases_of_the_project_lose_their_escapes() {
    let pro = r#"{"schematic":{"bus_aliases":{"C{slash}T":["RD{slash}WR"," A "]}}}"#;
    let design = project(&[("p.kicad_pro", pro), ("p.kicad_sch", SCH)], "p.kicad_pro").unwrap();
    let sheet = &design.schematic.unwrap().sheets[0];
    assert_eq!(sheet.bus_aliases["C/T"], ["RD/WR", "A"]);
}

/// DS8-7, KT-PROJECT-2.2.
#[test]
fn a_text_offset_ratio_out_of_range_is_clamped_with_a_warning() {
    for (written, used, warnings) in [
        ("0.15", 0.15, 0),
        ("0", 0.0, 0),
        ("10", 10.0, 0),
        ("1e300", 10.0, 1),
        ("-3", 0.0, 1),
    ] {
        let pro = format!(r#"{{"schematic":{{"drawing":{{"text_offset_ratio":{written}}}}}}}"#);
        let design = project(
            &[("p.kicad_pro", &pro), ("p.kicad_sch", SCH)],
            "p.kicad_pro",
        )
        .unwrap();
        let count = codes(&design)
            .iter()
            .filter(|c| **c == "kicad.project.unsupported")
            .count();
        assert_eq!(count, warnings, "{written}: {:?}", design.diagnostics);
        let ratio = design.schematic.unwrap().sheets[0].label_offset_ratio;
        assert_eq!(ratio, Some(used), "{written}");
    }
}
