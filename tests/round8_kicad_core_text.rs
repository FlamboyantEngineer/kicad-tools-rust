//! Escapes in texts.

use kicad_tools::common::unescape_text;
use kicad_tools::read_project_with;

/// KC8-6, KT-MAP-4.4.
#[test]
fn variables_named_like_an_escape_are_variables() {
    for (written, read) in [
        ("~{A{slash}B}", "~{A/B}"),
        ("{{slash}}", "{/}"),
        ("{brace}slash}", "{slash}"),
        ("{unknown}{slash", "{unknown}{slash"),
        ("${slash}", "${slash}"),
        ("$ {slash}", "$ /"),
        ("${A{slash}B}", "${A/B}"),
        ("a{backslash}{dblquote}{quote}{lt}{gt}{colon}", "a\\\"'<>:"),
        ("é{space}{tab}{return}é", "é \t\né"),
    ] {
        assert_eq!(unescape_text(written), read, "{written}");
    }
    for name in ["slash", "space", "tab", "brace"] {
        let design = read_project_with("p.kicad_pro", |path| {
            Some(match path {
                "p.kicad_pro" => format!(r#"{{"text_variables":{{"{name}":"VALUE"}}}}"#),
                "p.kicad_pcb" => format!(
                    r#"(kicad_pcb (version 20241229) (gr_text "${{{name}}}" (at 0 0) (layer "F.SilkS")))"#
                ),
                "p.kicad_sch" => format!(
                    r#"(kicad_sch (version 20250114) (text "${{{name}}}" (at 1 1 0)))"#
                ),
                _ => return None,
            })
        })
        .unwrap();
        assert_eq!(design.board.unwrap().texts[0].text.text, "VALUE", "{name}");
        let sheet = &design.schematic.unwrap().sheets[0];
        assert_eq!(sheet.texts[0].text, "VALUE", "{name}");
    }
}
