//! Escapes in texts, and texts that are not KiCad's.

use kicad_tools::common::unescape_text;
use kicad_tools::{Error, read_any, read_project_with};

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

/// KC8-8, KT-LIMIT-1.1.
#[test]
fn read_any_says_what_a_text_is() {
    for text in ["", " \n", "\u{feff}", ")"] {
        let read = read_any("f", text);
        assert!(matches!(read, Err(Error::Syntax(_))), "{text:?}: {read:?}");
    }
    let long = "x".repeat(1000);
    for (text, word) in [
        ("EESchema Schematic File Version 4\n", "EESchema"),
        ("version https://example.com/spec/v1\noid 1\n", "version"),
        ("(gerber_job)", "gerber_job"),
        (&long, &long[..40]),
    ] {
        match read_any("f", text) {
            Err(Error::NotKicad { found, .. }) => assert_eq!(found, word),
            other => panic!("{text:?}: {other:?}"),
        }
    }
}
