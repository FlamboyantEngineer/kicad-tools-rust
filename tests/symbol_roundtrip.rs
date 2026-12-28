//! Library symbols read from files, written and read again stay the same, in the spelling of
//! every KiCad since 6.

use ecad_model::geometry::{Color, Fill, Point, Shape};
use ecad_model::schematic::{Pin, SchGraphic, SchSymbol};
use kicad_tools::library::put_symbol;
use kicad_tools::read_symbol_library;
use kicad_tools::write;

fn read(text: &str) -> Vec<SchSymbol> {
    let d = read_symbol_library("t.kicad_sym", text).unwrap_or_else(|e| panic!("{e}: {text}"));
    // Only these have parts that the model does not hold, which the reader says.
    let more = text.contains("(body_styles") || text.contains("(alternate");
    let mut said = d.diagnostics.iter();
    let expected = said.all(|d| more && d.code == "kicad.sch.unsupported");
    assert!(expected, "{:?}", d.diagnostics);
    d.symbols
}

fn library(version: u32, symbols: &str) -> String {
    format!("(kicad_symbol_lib (version {version}) (generator t)\n{symbols})\n")
}

#[test]
fn symbol_text_round_trips_literal_escape_names_and_markup() {
    let version = 20_251_024;
    let literal = "A{slash}B ${slash} {space}{brace} ~{bar} {{quote}}";
    let mut sym = read(&library(version, &part(version))).remove(0);
    sym.value = literal.to_owned();
    sym.properties.insert("Zone".to_owned(), literal.to_owned());
    sym.text_boxes[0].text.text = literal.to_owned();
    sym.pins[0].name = "{slash}".to_owned();
    let written = write::symbol(&sym, version);
    let back = read(&library(version, &written.text)).remove(0);
    assert_eq!(back.value, literal);
    assert_eq!(back.properties["Zone"], literal);
    assert_eq!(back.text_boxes[0].text.text, literal);
    assert_eq!(back.pins[0].name, "{slash}");
}

#[test]
fn old_libraries_report_a_literal_tilde_in_fields_and_pins() {
    let mut sym = read(&library(20_241_209, &part(20_241_209))).remove(0);
    sym.value = "~".to_owned();
    sym.pins[0].name = "~".to_owned();
    sym.pins[0].number = "~".to_owned();
    for (version, expected, losses) in [(20_250_317, "", 3), (20_250_318, "~", 0)] {
        let written = write::symbol(&sym, version);
        let notes = written.diagnostics.iter();
        let tildes = notes.filter(|d| d.message.contains("literal tilde"));
        assert_eq!(tildes.count(), losses);
        let back = read(&library(version, &written.text)).remove(0);
        assert_eq!(back.value, expected);
        assert_eq!(back.pins[0].name, expected);
        assert_eq!(back.pins[0].number, expected);
    }
}

/// Text on one line, however it was broken.
fn flat(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").replace(" )", ")")
}

/// A symbol in the spelling of `version`, as KiCad of that time writes it.
fn part(version: u32) -> String {
    let pick =
        |from: u32, new: &str, old: &str| (if version >= from { new } else { old }).to_owned();
    let pin_hide = pick(20_241_004, "(hide yes)", "hide");
    let effects_hide = pick(20_231_120, "(hide yes)", "hide");
    let empty = pick(20_250_318, "\"\"", "\"~\"");
    let italic = pick(20_231_120, "(italic yes)", "italic");
    let bold = pick(20_231_120, "(bold yes)", "bold");
    let no_sim = pick(20_231_120, "(exclude_from_sim no)", "");
    let mut id = 0;
    let mut field = |key: &str, value: &str, at: &str, hidden: bool, extra: &str| {
        let number = pick(20_220_914, "", &format!("(id {id})"));
        id += 1;
        let (beside, within) = match (hidden, version >= 20_251_024) {
            (false, _) => ("", ""),
            (true, true) => ("(hide yes)", ""),
            (true, false) => ("", effects_hide.as_str()),
        };
        format!(
            "(property \"{key}\" \"{value}\" {number} (at {at}) {beside} \
             (effects (font (size 1.27 1.27) {extra}) (justify left) {within}))\n"
        )
    };
    let mut fields = field("Reference", "M", "0 6.35 0", false, &bold);
    fields += &field("Value", "Meter", "0 -6.35 90", false, "");
    fields += &field("Footprint", "Lib:F", "1 2 0", true, "");
    fields += &field("Datasheet", "https://example.com", "0 0 0", true, "");
    if version >= 20_230_620 {
        fields += &field("Description", "A meter", "0 0 0", true, "");
    }
    fields += &field("ki_keywords", "meter", "0 0 0", true, "");
    if version < 20_230_620 {
        fields += &field("ki_description", "A meter", "0 0 0", true, "");
    }
    // Not in the order of the alphabet.
    fields += &field("Zone", "z", "3 3 0", true, "");
    fields += &field("Area", "a", "4 4 0", false, &italic);
    let mut newer = Vec::new();
    if version >= 20_220_914 {
        fields += &field("Named", "n", "5 5 0", false, "(color 1 2 3 1)").replace(
            "(at 5 5 0)",
            &pick(
                20_251_024,
                "(at 5 5 0) (show_name yes)",
                "(at 5 5 0) (show_name)",
            ),
        );
        let margins = pick(20_241_209, "(margins 1 0.5 1 0.5)", "");
        newer.push(format!(
            "(text_box \"box\" (at -2 2 0) (size 4 -4) {margins} (stroke (width 0) (type dash)) \
             (fill (type none)) (effects (font (size 1 1)) (justify right top)))\n"
        ));
    }
    if version >= 20_250_829 {
        newer.push(
            "(rectangle (start -3 -3) (end 3 3) (radius 0.5) (stroke (width 0) (type solid)) \
                  (fill (type none)))\n"
                .to_owned(),
        );
    }
    if version >= 20_260_710 {
        newer.push(
            "(ellipse (center 1 2) (major_radius 3) (minor_radius 1) (rotation_angle 30) \
                  (stroke (width 0) (type solid)) (fill (type none)))\n\
                  (polyline (pts (xy 0 0) (xy 1 1) (xy 2 1)) (stroke (width 0.2) (type solid)) \
                  (start_shape arrow (length 1)) (end_shape circle (stroke (width 0.1) \
                  (type solid))) (fill (type none)))\n"
                .to_owned(),
        );
    }
    let newer = newer.concat();
    let pin = |kind: &str, at: &str, hide: &str, name: &str, number: &str| {
        format!(
            "(pin {kind} line (at {at}) (length 2.54) {hide} \
             (name {name} (effects (font (size 1.27 1.27)))) \
             (number \"{number}\" (effects (font (size 1 1)))))\n"
        )
    };
    format!(
        "(symbol \"Meter\" (pin_numbers {pin_hide}) (pin_names (offset 0.254) {pin_hide}) {no_sim} \
         (in_bom yes) (on_board no)\n{fields}\
         (symbol \"Meter_1_1\"\n\
         (text \"A\" (at 1 0 0) (effects (font (size 2.54 2.54)) (justify left)))\n\
         (text \"up\" (at 2 0 900) (effects (font (size 1 1) (thickness 0.2) {bold})))\n\
         (circle (center 0 0) (radius 2.54) (stroke (width 0.254) (type dot) (color 200 10 20 1)) \
         (fill (type background)))\n\
         (arc (start 1 0) (mid 0 1) (end -1 0) (stroke (width -0.0001) (type default)) \
         (fill (type color) (color 1 2 3 0.4)))\n\
         {newer}{}{})\n(symbol \"Meter_2_1\"\n{}))\n",
        pin("passive", "0 5.08 270", "", "\"+\"", "1"),
        pin("power_in", "0 -5.08 90", &pin_hide, &empty, "2"),
        pin("no_connect", "0 0 0", "", &empty, "3"),
    )
}

const VERSIONS: [u32; 6] = [
    20_211_014, 20_220_914, 20_231_120, 20_241_209, 20_251_024, 20_260_710,
];

#[test]
fn symbols_stay_the_same_in_every_version() {
    for version in VERSIONS {
        let text = library(version, &part(version));
        let before = read(&text);
        assert_eq!(before[0].properties["description"], "A meter", "{version}");
        assert_eq!(before[0].pins[1].name, "");
        for old in [None, Some(text.as_str())] {
            let (after, left_out) = if let Some(old) = old {
                let w = put_symbol(Some(old), &before[0], true).unwrap();
                (w.text, w.diagnostics)
            } else {
                let w = write::symbol(&before[0], version);
                (library(version, &w.text), w.diagnostics)
            };
            assert!(left_out.is_empty(), "{version} {left_out:?}");
            assert_eq!(before, read(&after), "{version}\n{after}");
        }
    }
}

/// KiCad 8 refuses `(pin_numbers (hide yes))`, and KiCad 7 `(hide yes)` anywhere.
#[test]
fn flags_have_the_spelling_of_the_library() {
    for version in VERSIONS {
        let symbol = &read(&library(version, &part(version)))[0];
        let text = flat(&write::symbol(symbol, version).text);
        let has = |new: bool, a: &str, b: &str| {
            let (is, not) = if new { (a, b) } else { (b, a) };
            assert!(text.contains(is), "{version} {is}\n{text}");
            assert!(!text.contains(not), "{version} {not}\n{text}");
        };
        let from = |v: u32| version >= v;
        has(
            from(20_241_004),
            "(pin_numbers (hide yes))",
            "(pin_numbers hide)",
        );
        has(
            from(20_241_004),
            "(pin_names (offset 0.254) (hide yes))",
            "(pin_names (offset 0.254) hide)",
        );
        has(
            from(20_241_004),
            "(length 2.54) (hide yes)",
            "(length 2.54) hide",
        );
        has(from(20_250_318), "(name \"\"", "(name \"~\"");
        has(from(20_230_620), "\"Description\"", "\"ki_description\"");
        has(from(20_231_120), "(bold yes)", " bold)");
        assert_eq!(text.contains("(id 0)"), !from(20_220_914));
        assert_eq!(text.contains("exclude_from_sim"), from(20_231_120));
        let hidden = if from(20_251_024) {
            "(at 3 3 0) (hide yes) (effects"
        } else if from(20_231_120) {
            "(justify left) (hide yes)))"
        } else {
            "(justify left) hide))"
        };
        assert!(text.contains(hidden), "{version} {hidden}\n{text}");
        assert_eq!(text.contains("(show_name yes)"), from(20_251_024));
    }
}

#[test]
fn a_symbol_for_an_older_version_says_what_is_left_out() {
    let new = &read(&library(20_260_710, &part(20_260_710)))[0];
    let w = write::symbol(new, 20_211_014);
    for what in ["color", "text box", "shows its name", "line endings"] {
        assert_eq!(
            w.diagnostics
                .iter()
                .filter(|d| d.message.contains(what))
                .count(),
            1,
            "{what} {:?}",
            w.diagnostics
        );
    }
    assert_eq!(w.diagnostics.len(), 4, "{:?}", w.diagnostics);
    let back = read(&library(20_211_014, &w.text)).remove(0);
    assert_eq!(back.properties["ki_description"], "A meter");
    assert_eq!(back.pins, new.pins);
    // The rounded rectangle and the ellipse are lines.
    assert_eq!(back.graphics.len(), new.graphics.len());
}

/// What the model has no place for, in a symbol with two units and a second body style.
const RICH: &str = r#"(symbol "Gate" (power local) (body_styles demorgan) (exclude_from_sim yes)
  (in_bom yes) (on_board yes) (in_pos_files no)
  (property "Reference" "U" (at 0 0 0) (do_not_autoplace yes) (effects (font (size 1 1))))
  (property "Value" "Gate" (at 0 0 0) (effects (font (size 1 1))))
  (property "Footprint" "" (at 0 0 0) (hide yes) (effects (font (size 1 1))))
  (property "Datasheet" "" (at 0 0 0) (hide yes) (effects (font (size 1 1))))
  (property "Description" "" (at 0 0 0) (hide yes) (effects (font (size 1 1))))
  (property private "Note" "mine" (at 0 0 0) (effects (font (size 1 1))))
  (property "Rating" "5 A" (at 0 0 0) (hide yes) (effects (font (size 1 1))))
  (pin_maps (pin_map "m" (entry "1" "A1")))
  (symbol "Gate_0_1" (text "both" (at 0 1 0) (effects (font (size 1 1)))))
  (symbol "Gate_1_0" (circle (center 0 0) (radius 1) (stroke (width 0) (type solid)) (fill (type none))))
  (symbol "Gate_1_1" (unit_name "first")
    (text private "secret" (at 0 2 0) (effects (font (size 1 1))))
    (pin input line (at 0 0 0) (length 1) (name "A" (effects (font (size 1 1))))
      (number "1" (effects (font (size 1 1)))) (alternate "SDA" bidirectional line) (alternate "TX" output clock)))
  (symbol "Gate_1_2" (rectangle (start 0 0) (end 7 7) (stroke (width 0) (type solid)) (fill (type none)))
    (pin input inverted (at 0 0 0) (length 1) (name "A" (effects (font (size 1 1))))
      (number "1" (effects (font (size 1 1))))))
  (symbol "Gate_2_1" (text "second" (at 0 3 0) (effects (font (size 1 1))))
    (pin input line (at 0 5 0) (length 1) (name "B" (effects (font (size 1 1))))
      (number "2" (effects (font (size 1 1))))))
  (symbol "Gate_2_2" (pin input inverted (at 0 5 0) (length 1) (name "B" (effects (font (size 1 1))))
      (number "2" (effects (font (size 1 1))))))
  (embedded_fonts no)
  (embedded_files (file (name "a.pdf") (type datasheet) (data |KLUv/SA=
    AAAA|) (checksum "00")))
)"#;

const DERIVED: &str = r#"(symbol "Other" (extends "Gate")
  (property "Value" "Other" (at 0 0 0) (effects (font (size 1 1))))
  (embedded_fonts yes))"#;

/// The parts of [`RICH`] every replacement keeps, with the names of the sub-symbols.
const KEPT: [&str; 13] = [
    "(alternate \"SDA\" bidirectional line)",
    "(alternate \"TX\" output clock)",
    "(power local)",
    "(body_styles demorgan)",
    "(exclude_from_sim yes)",
    "(in_pos_files no)",
    "(do_not_autoplace yes)",
    "(pin_maps (pin_map \"m\" (entry \"1\" \"A1\")))",
    "(unit_name \"first\")",
    "(text private \"secret\"",
    "(text \"second\"",
    "(end 7 7)",
    "(type datasheet) (data |KLUv/SA= AAAA|)",
];

#[test]
fn replacing_a_symbol_keeps_what_the_model_does_not_hold() {
    let text = library(20_251_024, &format!("{RICH}\n{DERIVED}\n"));
    for (i, name) in ["Gate", "Other"].iter().enumerate() {
        let before = read(&text);
        let mut symbol = before[i].clone();
        assert_eq!(symbol.lib_id, *name);
        symbol.value = "new".into();
        symbol.pins[0].name = "renamed".into();
        let w = put_symbol(Some(&text), &symbol, true).unwrap();
        assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
        let after = read(&w.text);
        assert_eq!(after[i].value, "new");
        assert_eq!(after[i].pins, symbol.pins);
        assert_eq!(after[i].other_units, symbol.other_units);
        assert_eq!(after[1 - i].lib_id, before[1 - i].lib_id);
        let start = w.text.find(&format!("(symbol \"{name}\"")).unwrap();
        let entry = flat(&w.text[start..]);
        for part in KEPT {
            assert_eq!(entry.matches(part).count(), 1, "{part}\n{entry}");
        }
        // One text for both units, and a circle for both body styles.
        assert_eq!(entry.matches("(text \"both\"").count(), 2, "{entry}");
        assert_eq!(entry.matches("(circle").count(), 2, "{entry}");
        assert!(entry.contains("(property private \"Note\" \"mine\" (at 0 0 0) (effects"));
        for sub in ["1_1", "1_2", "2_1", "2_2"] {
            assert!(
                entry.contains(&format!("(symbol \"{name}_{sub}\"")),
                "{sub}"
            );
        }
        assert!(entry.contains(["(embedded_fonts no)", "(embedded_fonts yes)"][i]));
        assert!(!entry.contains("(extends \"Gate\")") || i == 0);
        // Nothing piles up.
        let again = put_symbol(Some(&w.text), &after[i], true).unwrap().text;
        assert_eq!(again, w.text);
    }
}

#[test]
fn a_replacement_says_what_it_drops() {
    let text = library(20_251_024, RICH);
    let new = SchSymbol {
        lib_id: "Gate".into(),
        unit: 1,
        pins: vec![Pin {
            number: "9".into(),
            ..Pin::default()
        }],
        ..SchSymbol::default()
    };
    let w = put_symbol(Some(&text), &new, true).unwrap();
    for what in ["pin 1", "unit 2", "body style 2", "\"Rating\"", "\"Note\""] {
        assert_eq!(
            w.diagnostics
                .iter()
                .filter(|d| d.message.contains(what))
                .count(),
            1,
            "{what} {:?}",
            w.diagnostics
        );
    }
    assert!(!w.text.contains("demorgan") && !w.text.contains("_1_2"));
}

#[test]
fn a_symbol_built_in_code_shows_its_reference_and_value() {
    let symbol = SchSymbol {
        designator: "U".into(),
        value: "X".into(),
        lib_id: "X".into(),
        graphics: vec![SchGraphic {
            shape: Shape::Arc {
                center: Point::ZERO,
                radius: 1_000_000,
                start_angle: 0.0,
                sweep: 270.0,
            },
            stroke: ecad_model::geometry::Stroke {
                color: Some(Color::rgba(1, 2, 3, 255)),
                ..Default::default()
            },
            fill: Fill::None,
        }],
        ..SchSymbol::default()
    };
    for (version, arcs) in [(20_220_914, 2), (20_241_209, 1)] {
        let read = &read(&library(version, &write::symbol(&symbol, version).text))[0];
        for f in &read.fields {
            let shown = f.name == "Reference" || f.name == "Value";
            assert_eq!(f.text.visible, shown, "{}", f.name);
        }
        // KiCad 7 and newer draw an arc over half a turn in an old library the short way.
        assert_eq!(read.graphics.len(), arcs);
        assert_eq!(read.graphics[0].stroke, symbol.graphics[0].stroke);
    }
}
