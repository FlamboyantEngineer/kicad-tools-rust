//! Schematic reader behaviour, checked on small synthetic files.

use std::collections::HashMap;

use ecad_model::Design;
use ecad_model::schematic::{FieldRole, PartStates, SchSymbol, StackDisplay};

/// A schematic file with the given root uuid and body items.
fn sheet(uuid: &str, body: &str) -> String {
    format!(
        r#"(kicad_sch (version 20250114) (generator "eeschema") (generator_version "9.0") (uuid "{uuid}") (paper "A4")
  (lib_symbols
    (symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0))
      (property "Reference" "R" (at 2 0 90) (effects (font (size 1.27 1.27))))
      (symbol "R_1_1"
        (pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27))))))))
{body})"#
    )
}

/// A placed resistor with uuid `uid`, Reference property `reference` and the given
/// `(instances …)` text.
fn resistor(uid: &str, reference: &str, instances: &str) -> String {
    format!(
        r#"  (symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "{uid}")
    (property "Reference" "{reference}" (at 102 49 0) (effects (font (size 1.27 1.27))))
    (property "Value" "10k" (at 102 51 0) (effects (font (size 1.27 1.27))))
    (instances {instances}))
"#
    )
}

fn sheet_symbol(uid: &str, name: &str, file: &str) -> String {
    format!(
        r#"  (sheet (at 150 30) (size 20 10) (uuid "{uid}")
    (property "Sheetname" "{name}" (at 150 29 0) (effects (font (size 1.27 1.27))))
    (property "Sheetfile" "{file}" (at 150 41 0) (effects (font (size 1.27 1.27)))))
"#
    )
}

fn read_files(root: &str, files: &HashMap<&str, String>) -> Design {
    kicad_tools::read_schematic_with(root, &files[root], |p| files.get(p).cloned())
        .expect("readable")
}

fn reference_text(sym: &SchSymbol) -> &str {
    &sym.fields
        .iter()
        .find(|f| f.role == FieldRole::Reference)
        .expect("reference field")
        .text
        .text
}

#[test]
fn instance_reference_reaches_properties_and_field_variables() {
    let text = sheet(
        "ROOT",
        r#"
        (text "See ${PROJECTNAME}" (at 0 0 0) (effects (href "https://example.com/")))
        (symbol (lib_id "Device:R") (at 0 0) (unit 1) (uuid "S1")
            (property "Reference" "R?" (at 0 0))
            (property "Value" "Part ${REFERENCE}" (at 0 1))
            (instances (project "demo" (path "/ROOT" (reference "R14") (unit 1)))))"#,
    );
    let design = kicad_tools::read_any("demo.kicad_sch", &text).unwrap();
    let sheet = &design.schematic.unwrap().sheets[0];
    let sym = &sheet.symbols[0];
    assert_eq!(sym.properties["Reference"], "R14");
    assert_eq!(sym.fields[1].text.text, "Part R14");
    assert_eq!(sheet.hyperlinks[0].text.text, "See demo");
}

#[test]
fn instance_overrides_preserve_user_fields_and_unescape_their_values_once() {
    let body = r#"(symbol (lib_id "L:Part") (uuid "PART")
        (property "Reference" "Reference: U" (show_name yes))
        (property "Value" "Old")
        (property "Designator" "factory ID")
        (property "Comment" "do not change")
        (property "Footprint" "Old:Package"))
        (symbol_instances (path "/PART" (reference "U{slash}1") (unit 1)
          (value "A{slash}B") (footprint "Pkg:Part{space}A")))"#;
    let (sheet, _) = read_one(&sheet_v(20_220_404, r#"(symbol "L:Part")"#, body));
    let sym = &sheet.symbols[0];
    let text = |name: &str| {
        sym.fields
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .text
            .text
            .as_str()
    };
    assert_eq!(text("Reference"), "U/1");
    assert_eq!(text("Value"), "A/B");
    assert_eq!(text("Footprint"), "Pkg:Part A");
    assert_eq!(text("Designator"), "factory ID");
    assert_eq!(text("Comment"), "do not change");
    assert_eq!(sym.properties["Reference"], sym.designator);
    assert!(sym.fields[0].show_name);
}

#[test]
fn instance_unit_and_variant_without_reference_keep_the_placed_designator() {
    let lib = r#"(symbol "L:Pair"
      (symbol "Pair_1_1" (pin input line (at 0 0 0) (number "1")))
      (symbol "Pair_2_1" (pin output line (at 1 0 0) (number "2"))))"#;
    let body = r#"(symbol (lib_id "L:Pair") (unit 1) (property "Reference" "U4")
        (instances (project "demo" (path "/ROOT" (unit 2)
           (variant (name "Lite") (dnp yes))))))"#;
    let design = kicad_tools::read_any("demo.kicad_sch", &sheet_v(20_261_015, lib, body)).unwrap();
    let sym = &design.schematic.as_ref().unwrap().sheets[0].symbols[0];
    assert_eq!(sym.designator_in("/"), "U4");
    assert_eq!(sym.unit_in("/"), 2);
    assert_eq!(sym.pins_in("/")[0].number, "2");
    assert_eq!(design.variants[0].part("U4").unwrap().dnp, Some(true));
}

#[test]
fn instance_data_of_other_projects_is_ignored() {
    // KS1: the first project listed is a stale one with another root UUID.
    let text = sheet(
        "ROOT",
        &resistor(
            "S1",
            "R5",
            r#"(project "other" (path "/AAAA" (reference "R?") (unit 1)))
               (project "this" (path "/ROOT" (reference "R5") (unit 1)))"#,
        ),
    );
    let design = kicad_tools::read_any("this.kicad_sch", &text).unwrap();
    let schematic = design.schematic.unwrap();
    let sym = &schematic.sheets[0].symbols[0];
    assert_eq!(sym.designator, "R5");
    assert_eq!(reference_text(sym), "R5");
    assert_eq!(sym.designator_in("/"), "R5");
    assert_eq!(sym.instance_designators.len(), 1);

    // Paths that only belong to another project leave the Reference property standing.
    let text = sheet(
        "ROOT",
        &resistor(
            "S1",
            "R7",
            r#"(project "other" (path "/AAAA" (reference "R1") (unit 1)))"#,
        ),
    );
    let design = kicad_tools::read_any("this.kicad_sch", &text).unwrap();
    let sym = &design.schematic.unwrap().sheets[0].symbols[0];
    assert_eq!(sym.designator, "R7");
    assert_eq!(sym.designator_in("/"), "R7");
    assert_eq!(design.source.version.as_deref(), Some("20250114"));
    assert_eq!(design.source.generator.as_deref(), Some("eeschema"));
}

#[test]
fn child_sheets_resolve_against_their_parents_folder() {
    // KS2: root -> sub/a.kicad_sch -> b.kicad_sch, which lives next to a.
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet("ROOT", &sheet_symbol("SA", "A", "sub/a.kicad_sch")),
        ),
        (
            "sub/a.kicad_sch",
            sheet("A", &sheet_symbol("SB", "B", "b.kicad_sch")),
        ),
        (
            "sub/b.kicad_sch",
            sheet(
                "B",
                &resistor(
                    "S1",
                    "R?",
                    r#"(project "p" (path "/ROOT/SA/SB" (reference "R3") (unit 1)))"#,
                ),
            ),
        ),
    ]
    .into();
    let design = read_files("root.kicad_sch", &files);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 3);
    assert_eq!(schematic.instances.len(), 3);
    let b = schematic
        .sheets
        .iter()
        .find(|s| s.file_name == "sub/b.kicad_sch")
        .expect("b read from the sub-folder");
    assert_eq!(b.symbols[0].designator_in("/SA/SB"), "R3");
    assert_eq!(
        schematic.sheets[1].sheet_symbols[0].file_name,
        "sub/b.kicad_sch"
    );

    // Two different files of one name in different folders are two sheets.
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet(
                "ROOT",
                &(sheet_symbol("SX", "X", "x/c.kicad_sch")
                    + &sheet_symbol("SY", "Y", "./y/../y/c.kicad_sch")),
            ),
        ),
        ("x/c.kicad_sch", sheet("CX", &resistor("S1", "R1", ""))),
        ("y/c.kicad_sch", sheet("CY", &resistor("S2", "R2", ""))),
    ]
    .into();
    let design = read_files("root.kicad_sch", &files);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 3);
    assert_eq!(schematic.instances.len(), 3);
    let designators: Vec<_> = schematic.instances[1..]
        .iter()
        .map(|i| schematic.sheets[i.sheet].symbols[0].designator.clone())
        .collect();
    assert_eq!(designators, ["R1", "R2"]);
}

#[test]
fn missing_sheet_never_borrows_a_different_file_with_the_same_name() {
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet(
                "ROOT",
                &(sheet_symbol("A", "Connected", "x/channel.kicad_sch")
                    + &sheet_symbol("B", "Missing", "y/channel.kicad_sch")
                    + &sheet_symbol("C", "Missing too", "channel.kicad_sch")),
            ),
        ),
        ("x/channel.kicad_sch", sheet("X", &resistor("S1", "R1", ""))),
    ]
    .into();
    let design = read_files("root.kicad_sch", &files);
    let sch = design.schematic.unwrap();
    assert_eq!(sch.sheets[0].sheet_symbols.len(), 3);
    assert_eq!(sch.instances.len(), 2);
    assert_eq!(sch.instances[1].path, "/A");
    assert_eq!(
        design
            .diagnostics
            .iter()
            .filter(|d| d.code == "kicad.sch.missing-sheet")
            .count(),
        2
    );
}

#[test]
fn projects_with_several_top_level_sheets_read_each_of_them() {
    // KS3: KiCad 10 lists its top-level sheets in the project file; the project's UUID is the
    // root of the instance paths, even when the file carries another one.
    let pro = r#"{"meta": {"version": 1}, "schematic": {"drawing": {"text_offset_ratio": 0.2},
      "top_level_sheets": [
        {"filename": "demo.kicad_sch", "name": "Main", "uuid": "U1"},
        {"filename": "second.kicad_sch", "name": "Second", "uuid": "U2"},
        {"filename": "third.kicad_sch", "name": "Third", "uuid": "00000000-0000-0000-0000-000000000000"}]}}"#;
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", pro.to_owned()),
        (
            "demo.kicad_sch",
            sheet(
                "U1",
                &resistor(
                    "S1",
                    "R?",
                    r#"(project "demo" (path "/U1" (reference "R1")))"#,
                ),
            ),
        ),
        (
            "second.kicad_sch",
            sheet(
                "FILE2",
                &(resistor(
                    "S2",
                    "R?",
                    r#"(project "demo" (path "/U2" (reference "R2")))"#,
                ) + &sheet_symbol("SS", "Child", "child.kicad_sch")),
            ),
        ),
        (
            "child.kicad_sch",
            sheet(
                "C",
                &resistor(
                    "S4",
                    "R?",
                    r#"(project "demo" (path "/U2/SS" (reference "R4")))"#,
                ),
            ),
        ),
        (
            "third.kicad_sch",
            sheet(
                "U3",
                &resistor(
                    "S3",
                    "R?",
                    r#"(project "demo" (path "/U3" (reference "R3")))"#,
                ),
            ),
        ),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    let schematic = design.schematic.unwrap();
    assert_eq!(schematic.sheets.len(), 4);
    let roots: Vec<_> = schematic
        .instances
        .iter()
        .filter(|i| i.parent.is_none())
        .map(|i| i.path.as_str())
        .collect();
    assert_eq!(roots, ["/", "/Second", "/Third"]);
    assert_eq!(schematic.instances.len(), 4);
    let designator = |path: &str| {
        let inst = schematic.instances.iter().find(|i| i.path == path).unwrap();
        schematic.sheets[inst.sheet].symbols[0]
            .designator_in(path)
            .to_owned()
    };
    assert_eq!(designator("/"), "R1");
    assert_eq!(designator("/Second"), "R2");
    assert_eq!(designator("/Second/SS"), "R4");
    assert_eq!(designator("/Third"), "R3");
    assert_eq!(schematic.sheets[0].label_offset_ratio, Some(0.2));
    assert_eq!(design.source.version.as_deref(), Some("20250114"));
}

#[test]
fn a_project_without_top_level_sheets_reads_the_schematic_named_after_it() {
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", r#"{"schematic": {}}"#.to_owned()),
        ("demo.kicad_sch", sheet("U1", "")),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    assert_eq!(design.schematic.unwrap().sheets.len(), 1);
    assert_eq!(design.source.generator.as_deref(), Some("eeschema"));
}

/// Reads one sheet on its own.
fn read_one(text: &str) -> (ecad_model::schematic::Sheet, Vec<ecad_model::Diagnostic>) {
    let design = kicad_tools::read_any("one.kicad_sch", text).expect("readable");
    let mut schematic = design.schematic.expect("schematic");
    (schematic.sheets.remove(0), design.diagnostics)
}

/// A sheet of format `version` with library symbols `lib` and items `body`.
fn sheet_v(version: u32, lib: &str, body: &str) -> String {
    format!(
        "(kicad_sch (version {version}) (generator \"eeschema\") (uuid \"ROOT\") (paper \"A4\")\n(lib_symbols {lib})\n{body})"
    )
}

#[test]
fn mirror_flags_follow_the_model_order_rotate_then_mirror_in_sheet_axes() {
    // KS22 / CX16: rebuild the pin from rotation, mirror_x and mirror_y as the model documents
    // them and compare with the reader's pin, for every orientation.
    use ecad_model::Point;
    let lib = r#"(symbol "L:P" (symbol "P_1_1"
        (pin passive line (at 2.54 1.27 180) (length 1.27) (name "A") (number "1"))))"#;
    let lib_pin = (2.54_f64, 1.27_f64);
    for angle in [0, 90, 180, 270] {
        for mirror in ["", "(mirror x)", "(mirror y)"] {
            let body = format!(
                r#"(symbol (lib_id "L:P") (at 100 50 {angle}) {mirror} (unit 1) (uuid "S"))"#
            );
            let (sheet, _) = read_one(&sheet_v(20_250_114, lib, &body));
            let sym = &sheet.symbols[0];
            let (s, c) = sym.rotation.to_radians().sin_cos();
            let (mut x, mut y) = (lib_pin.0 * c - lib_pin.1 * s, lib_pin.0 * s + lib_pin.1 * c);
            if sym.mirror_x {
                y = -y;
            }
            if sym.mirror_y {
                x = -x;
            }
            let expected = sym.position + Point::from_mm(x, y);
            let got = sym.pins[0].position;
            assert!(
                (got.x - expected.x).abs() <= 1 && (got.y - expected.y).abs() <= 1,
                "angle {angle} {mirror}: reader {got:?}, model doc {expected:?}"
            );
            assert_eq!(sym.mirror_x, mirror == "(mirror x)");
            assert_eq!(sym.mirror_y, mirror == "(mirror y)");
        }
    }
}

#[test]
fn local_power_symbols_name_a_local_net() {
    // KS8 / D8: `(power local)` sets `power` and emits a local label; global ones a power label.
    // KS6-8: the local one carries a power shape, so it can outrank a plain local label.
    use ecad_model::schematic::{LabelKind, LabelShape};
    let lib = r#"(symbol "power:VCC" (power) (symbol "VCC_1_1" (pin power_in line (at 0 0 90) (length 0) (name "VCC") (number "1"))))
        (symbol "power:LVCC" (power local) (symbol "LVCC_1_1" (pin power_in line (at 0 0 90) (length 0) (name "VCC") (number "1"))))"#;
    let body = r#"(symbol (lib_id "power:VCC") (at 10 10 0) (unit 1) (property "Value" "VCC" (at 10 8 0)))
        (symbol (lib_id "power:LVCC") (at 20 10 0) (unit 1) (property "Value" "VCC" (at 20 8 0)))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_318, lib, body));
    assert!(sheet.symbols.iter().all(|s| s.power));
    assert!(
        sheet
            .symbols
            .iter()
            .all(|s| !s.properties.contains_key("power"))
    );
    let kinds: Vec<_> = sheet
        .labels
        .iter()
        .map(|l| (l.kind, l.shape, l.text.text.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (LabelKind::Power, LabelShape::None, "VCC"),
            (LabelKind::Local, LabelShape::PowerBar, "VCC")
        ]
    );
    assert!(sheet.labels[1].shape.is_power());
    // A plain local label never has a power shape, whatever the file says.
    let body = r#"(label "ABC" (at 10 10 0) (shape dot)) (label "DEF" (at 20 10 0))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_318, "", body));
    assert!(
        sheet
            .labels
            .iter()
            .all(|l| l.kind == LabelKind::Local && l.shape == LabelShape::None),
        "{:?}",
        sheet.labels
    );
}

#[test]
fn fields_keep_hidden_ones_roles_canonical_keys_and_show_name() {
    // CX17, CX18, KS17, KS10.
    let lib = r#"(symbol "Device:R" (symbol "R_1_1" (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))))"#;
    let body = r#"(title_block (title "T") (rev "B") (company "C") (comment 2 "c2"))
      (symbol (lib_id "Device:R") (at 100 50 0) (unit 1)
        (property "Reference" "R1" (at 102 49 0))
        (property "Value" "10k" (at 102 51 0) (effects (font (size 1.27 1.27)) (justify left mirror)))
        (property "Footprint" "R_0603" (at 100 50 0) (effects (font (size 1.27 1.27)) (hide yes)))
        (property "Datasheet" "~" (at 100 50 0) (effects (hide yes)))
        (property "Description" "Resistor" (at 100 50 0) (effects (hide yes)))
        (property "MPN" "ABC" (at 100 55 0) (show_name yes))
        (property private "Secret" "Internal" (at 100 56 0)))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_318, lib, body));
    assert_eq!(
        sheet.title_block.get("revision").map(String::as_str),
        Some("B")
    );
    assert!(!sheet.title_block.contains_key("rev"));
    assert_eq!(
        sheet.title_block.get("comment2").map(String::as_str),
        Some("c2")
    );
    let sym = &sheet.symbols[0];
    let field = |name: &str| sym.fields.iter().find(|f| f.name == name).unwrap();
    let fp = field("Footprint");
    assert!(!fp.text.visible);
    assert_eq!(fp.role, FieldRole::Footprint);
    assert_eq!(field("Value").role, FieldRole::Value);
    assert!(!field("Value").text.style.mirrored);
    // KS17: the value stays the text; the field says it shows its name (drawn `MPN: ABC`).
    assert_eq!(field("MPN").text.text, "ABC");
    assert!(field("MPN").show_name);
    assert!(!field("Value").show_name);
    assert_eq!(sym.properties["MPN"], "ABC");
    assert!(!field("Secret").text.visible);
    assert_eq!(sym.properties["Secret"], "Internal");
    assert!(!sym.properties.contains_key("private"));
    assert_eq!(sym.properties["description"], "Resistor");
    assert!(!sym.properties.contains_key("datasheet"));
}

#[test]
fn tilde_is_empty_only_in_files_older_than_20250318() {
    // KS18.
    let lib = r#"(symbol "Device:R" (symbol "R_1_1" (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))))"#;
    let body = r#"(symbol (lib_id "Device:R") (at 100 50 0) (unit 1)
        (property "Value" "~" (at 102 51 0)) (property "Footprint" "~" (at 0 0 0)))"#;
    let (old, _) = read_one(&sheet_v(20_230_121, lib, body));
    assert_eq!(old.symbols[0].value, "");
    assert_eq!(old.symbols[0].footprint, None);
    assert_eq!(old.symbols[0].pins[0].name, "");
    let (new, _) = read_one(&sheet_v(20_250_318, lib, body));
    assert_eq!(new.symbols[0].value, "~");
    assert_eq!(new.symbols[0].pins[0].name, "~");
}

#[test]
fn library_symbols_units_text_private_items_and_alternates() {
    use ecad_model::geometry::HAlign;
    use ecad_model::schematic::{PinDecoration, PinElectrical};
    // KS4: a one-unit part whose name ends in two numbers.
    let lib = r#"(symbol "L:C_100n_0402_2"
        (symbol "C_100n_0402_2_0_1" (rectangle (start -1 -1) (end 1 1)))
        (symbol "C_100n_0402_2_1_1" (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))))
      (symbol "L:U" (symbol "U_0_1"
          (text "TTL" (at -2.54 0 900) (effects (font (size 1.27 1.27))))
          (text "L" (at 0 0 0) (effects (font (size 1.27 1.27)) (justify left)))
          (text private "note" (at 0 0 0))
          (rectangle private (start 0 0) (end 1 1)))
        (symbol "U_1_1"
          (pin bidirectional line (at 0 5.08 270) (length 2.54) (name "PA0") (number "4")
            (alternate "TIM1_CH1" output clock))
          (pin unconnected line (at 2.54 5.08 270) (length 2.54) (name "NC") (number "5"))))"#;
    let body = r#"(symbol (lib_id "L:C_100n_0402_2") (at 10 10 0) (unit 1))
      (symbol (lib_id "L:U") (at 50 50 0) (unit 1) (pin "4" (alternate "TIM1_CH1")))
      (symbol (lib_id "L:U") (at 80 50 90) (mirror y) (unit 1))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, lib, body));
    let c = &sheet.symbols[0];
    assert_eq!(c.unit_count, 1);
    assert_eq!(c.graphics.len(), 1);
    assert_eq!(c.pins.len(), 1);
    let u = &sheet.symbols[1];
    assert!(u.graphics.is_empty(), "private shapes are not drawn");
    let texts: Vec<_> = u
        .fields
        .iter()
        .map(|f| (f.text.text.as_str(), f.text.rotation))
        .collect();
    // KS6: tenths of a degree.
    assert_eq!(texts, [("TTL", 90.0), ("L", 0.0)]);
    // KS9: the chosen alternate replaces name, type and shape.
    let p4 = u.pins.iter().find(|p| p.number == "4").unwrap();
    assert_eq!(p4.name, "TIM1_CH1");
    assert_eq!(p4.electrical, PinElectrical::Output);
    assert_eq!(p4.decoration, PinDecoration::Clock);
    // KS24: the pre-2021 spelling of no-connect.
    let p5 = u.pins.iter().find(|p| p.number == "5").unwrap();
    assert_eq!(p5.electrical, PinElectrical::NoConnect);
    // KS6: body text turns with the symbol and flips its justification under a mirror.
    let turned = &sheet.symbols[2];
    let ttl = turned.fields.iter().find(|f| f.text.text == "TTL").unwrap();
    assert!(ttl.text.rotation.abs() < 1e-9, "{}", ttl.text.rotation);
    let l = turned.fields.iter().find(|f| f.text.text == "L").unwrap();
    assert!((l.text.rotation - 90.0).abs() < 1e-9, "{}", l.text.rotation);
    let (mirrored, _) = read_one(&sheet_v(
        20_250_114,
        lib,
        r#"(symbol (lib_id "L:U") (at 80 50 0) (mirror y) (unit 1))"#,
    ));
    let l = mirrored.symbols[0]
        .fields
        .iter()
        .find(|f| f.text.text == "L")
        .unwrap();
    assert_eq!(l.text.style.h_align, HAlign::Right);
}

#[test]
fn symbol_libraries_carry_fields_and_inherit_from_their_parents() {
    // KS25.
    use ecad_model::Point;
    let lib = r#"(kicad_symbol_lib (version 20231120) (generator "kicad_symbol_editor")
      (symbol "LED" (property "Reference" "D" (at 0 2.54 0) (effects (font (size 1.27 1.27))))
        (property "Datasheet" "http://x" (at 0 0 0) (effects (hide yes)))
        (symbol "LED_1_1" (pin passive line (at -3.81 0 0) (length 2.54) (name "K") (number "1"))))
      (symbol "LED_RED" (extends "LED") (property "Value" "LED_RED" (at 0 -2.54 0)))
      (symbol "LED_RED_BRIGHT" (extends "LED_RED")))"#;
    let design = kicad_tools::read_symbol_library("leds.kicad_sym", lib).unwrap();
    let led = &design.symbols[0];
    let reference = led
        .fields
        .iter()
        .find(|f| f.role == FieldRole::Reference)
        .unwrap();
    assert_eq!(reference.text.position, Point::from_mm(0.0, 2.54));
    assert_eq!(led.properties["datasheet"], "http://x");
    let bright = &design.symbols[2];
    assert_eq!(bright.pins.len(), 1, "drawing of the grandparent");
    assert_eq!(bright.designator, "D");
    assert_eq!(bright.value, "LED_RED");
    assert_eq!(
        design.source.generator.as_deref(),
        Some("kicad_symbol_editor")
    );
}

/// KS6-4 corrected this test: as in KiCad, an empty mandatory field lets the
/// inherited value through, and the exclusion flags come from the root symbol.
#[test]
fn deep_forward_inheritance_preserves_the_body_and_nearest_field_overrides() {
    use std::fmt::Write;
    let mut lib = String::from("(kicad_symbol_lib (version 20250101)");
    // A forward chain deeper than the previous 16-generation cut-off.
    for i in (1..=32).rev() {
        let property = match i {
            32 => r#"(property "Value" "Derived") (in_bom yes)"#,
            20 => r#"(property "Datasheet" "")"#,
            _ => "",
        };
        write!(
            lib,
            r#"(symbol "Part{i}" (extends "Part{}") {property})"#,
            i - 1
        )
        .unwrap();
    }
    lib.push_str(
        r#"(symbol "Part0" (in_bom no) (on_board no)
        (property "Reference" "U") (property "Value" "Base")
        (property "Datasheet" "base.pdf")
        (symbol "Part0_1_1" (pin input line (at 1 2 0) (name "IN") (number "1")))))"#,
    );
    let design = kicad_tools::read_symbol_library("deep.kicad_sym", &lib).unwrap();
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let child = &design.symbols[0];
    assert_eq!(child.lib_id, "Part32");
    assert_eq!(child.pins[0].name, "IN");
    assert_eq!(child.designator, "U");
    assert_eq!(child.value, "Derived");
    assert_eq!(child.properties["datasheet"], "base.pdf");
    assert!(child.exclude_from_board && child.exclude_from_bom);
    let base = &design.symbols[32];
    assert!(base.exclude_from_bom && base.exclude_from_board);
    assert_eq!(base.properties["datasheet"], "base.pdf");
}

#[test]
fn invalid_library_links_are_diagnosed_without_borrowing_an_unrelated_body() {
    let lib = r#"(kicad_symbol_lib (version 20250101)
      (symbol "A" (extends "B") (pin input line (at 0 0 0) (name "A") (number "1")))
      (symbol "B" (extends "A") (pin output line (at 0 0 0) (name "B") (number "2")))
      (symbol "C" (extends "Gone") (property "Reference" "C"))
      (symbol "D" (property "Value" "old"))
      (symbol "D" (property "Value" "new")))"#;
    let design = kicad_tools::read_symbol_library("links.kicad_sym", lib).unwrap();
    assert_eq!(design.symbols.len(), 4);
    assert_eq!(design.symbols[0].pins[0].name, "A");
    assert_eq!(design.symbols[1].pins[0].name, "B");
    assert_eq!(design.symbols[2].designator, "C");
    assert_eq!(design.symbols[3].value, "new");
    for code in [
        "kicad.sch.inheritance-cycle",
        "kicad.sch.missing-parent",
        "kicad.sch.duplicate-lib-symbol",
    ] {
        assert_eq!(
            design.diagnostics.iter().filter(|d| d.code == code).count(),
            1
        );
    }
}

#[test]
fn escaped_slashes_match_across_placements_embedded_symbols_and_parents() {
    let lib = r#"
      (symbol "L:Child{slash}A" (extends "Base{slash}IO"))
      (symbol "L:Base/IO" (symbol "Base{slash}IO_1_1"
        (pin input line (at 1 2 0) (name "A{slash}B") (number "1"))))"#;
    let body = r#"
      (symbol (lib_id "L:Child/A") (at 0 0 0))
      (symbol (lib_id "L:Base{slash}IO") (at 10 0 0))
      (symbol (lib_id "Other:X{slash}Y") (lib_name "L:Base{slash}IO") (at 20 0 0))"#;
    let (sheet, diagnostics) = read_one(&sheet_v(20_250_318, lib, body));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(sheet.symbols[0].lib_id, "L:Child/A");
    assert_eq!(sheet.symbols[1].lib_id, "L:Base/IO");
    assert_eq!(sheet.symbols[2].lib_id, "Other:X/Y");
    for symbol in &sheet.symbols {
        assert_eq!(symbol.pins.len(), 1);
        assert_eq!(symbol.pins[0].name, "A{slash}B");
    }
}

/// KS6-4 corrected this test: pin maps and footprint associations inherit as one bundle, so
/// a derived symbol with its own maps has no association and its pins keep their numbers;
/// a placed symbol without `in_bom` is in the BOM whatever its library symbol says.
#[test]
fn a_derived_symbol_with_its_own_pin_maps_does_not_take_the_parents_association() {
    let lib = r#"
      (symbol "L:Child" (extends "Base") (pin_maps (pin_map "Flip" (entry "1" "8"))))
      (symbol "L:Base" (pin_names hide) (in_bom no)
        (associated_footprints (footprint "Pkg:Test" (map "Flip")))
        (pin_maps (pin_map "Flip" (entry "1" "2")))
        (symbol "Base_1_1" (pin input line (at 1 2 0) (name "A") (number "1"))))"#;
    let body = r#"
      (symbol (lib_id "L:Child") (at 3 4 90) (mirror x) (property private "Footprint" "Pkg:Test"))
      (symbol (lib_id "L:Base") (at 0 0 0) (property "Footprint" "Pkg:Test"))
      (symbol (lib_id "L:Child") (at 0 0 0) (in_bom yes) (pin_map_override (mode identity)))"#;
    let (sheet, diagnostics) = read_one(&sheet_v(20_261_015, lib, body));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let pin = &sheet.symbols[0].pins[0];
    assert_eq!(pin.position, ecad_model::Point::from_mm(1.0, -5.0));
    assert!(!pin.show_name);
    assert_eq!(pin.pad_numbers(), ["1"]);
    assert_eq!(sheet.symbols[1].pins[0].pad_numbers(), ["2"]);
    assert_eq!(sheet.symbols[2].pins[0].pad_numbers(), ["1"]);
    assert!(!sheet.symbols[0].exclude_from_bom);
    assert!(!sheet.symbols[2].exclude_from_bom);
}

#[test]
fn legacy_library_arcs_dashed_kicad_6_lines_and_open_filled_shapes() {
    use ecad_model::Point;
    use ecad_model::geometry::{Dash, Fill, Shape};
    // KS19: `(radius (at) (length) (angles))` arcs of files before 20211014.
    let lib = r#"(symbol "L:V" (symbol "V_0_1"
        (arc (start 0 0.762) (end -1.27 -0.762) (radius (at 0.6096 -1.0414) (length 1.905) (angles 108.7 171.5)))
        (polyline (pts (xy 0 0) (xy 1 1) (xy 2 0)) (stroke (width -0.0001)) (fill (type outline)))))"#;
    let body = r#"(symbol (lib_id "L:V") (at 0 0 0) (unit 1))
      (polyline (pts (xy 0 0) (xy 10 0) (xy 10 10)) (stroke (width 0) (type default)))"#;
    let (sheet, _) = read_one(&sheet_v(20_211_123, lib, body));
    let sym = &sheet.symbols[0];
    let Shape::Arc {
        center,
        radius,
        start_angle,
        sweep,
    } = sym.graphics[0].shape
    else {
        panic!("{:?}", sym.graphics[0].shape)
    };
    assert_eq!(center, Point::from_mm(0.6096, -1.0414));
    assert!((radius as f64 - 1.905e6).abs() < 2_000.0, "{radius}");
    assert!(sweep.abs() <= 180.0);
    let end = start_angle + sweep;
    let at = |a: f64| {
        let (s, c) = a.to_radians().sin_cos();
        Point::from_f64(
            center.x as f64 + radius as f64 * c,
            center.y as f64 + radius as f64 * s,
        )
    };
    let near = |a: Point, b: Point| a.distance(b) < 5_000.0;
    let (p0, p1) = (Point::from_mm(0.0, 0.762), Point::from_mm(-1.27, -0.762));
    assert!(
        near(at(start_angle), p0) && near(at(end), p1)
            || near(at(start_angle), p1) && near(at(end), p0)
    );
    // KS11 / KS12: a filled open polyline keeps its fill and its "not stroked" width.
    let poly = &sym.graphics[1];
    assert!(matches!(poly.shape, Shape::Polyline { .. }));
    assert_eq!(poly.fill, Fill::Outline);
    assert!(poly.stroke.width < 0);
    // KS13.
    assert_eq!(sheet.graphics[0].stroke.dash, Dash::Dash);
    let (newer, _) = read_one(&sheet_v(20_230_121, lib, body));
    assert_eq!(newer.graphics[0].stroke.dash, Dash::Solid);
}

#[test]
fn text_boxes_anchor_their_text_inside_the_box_and_keep_fills_without_outline() {
    // KS7, KS11.
    use ecad_model::Point;
    use ecad_model::geometry::{Fill, HAlign, VAlign, mm};
    use ecad_model::schematic::BoxMargins;
    let body = r#"(text_box "Supply" (at 175.26 193.04 0) (size -39.37 16.51) (margins 0.9525 0.9525 0.9525 0.9525)
        (stroke (width 0) (type solid)) (fill (type none)) (effects (font (size 1.27 1.27)) (justify left top)))
      (text_box "RB" (at 10 10 0) (size 20 10) (margins 1 1 1 1) (effects (font (size 1.27 1.27)) (justify right bottom)))
      (text_box "Up" (at 10 10 90) (size 20 10) (margins 1 1 1 1) (effects (font (size 1.27 1.27)) (justify left top)))
      (text_box "" (at 50 50 0) (size 10 10) (stroke (width -0.0001)) (fill (type color) (color 255 0 0 1)))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, "", body));
    // R7: each box is one `SchTextBox`, with its size and margins; nothing else is emitted.
    assert!(sheet.texts.is_empty(), "{:?}", sheet.texts);
    assert!(sheet.graphics.is_empty(), "{:?}", sheet.graphics);
    let boxes = &sheet.text_boxes;
    assert_eq!(boxes.len(), 4);
    // A negative size spans to the left of `at`.
    assert_eq!(
        (boxes[0].min, boxes[0].max),
        (
            Point::from_mm(135.89, -(193.04 + 16.51)),
            Point::from_mm(175.26, -193.04)
        )
    );
    assert_eq!(boxes[0].margins, BoxMargins::uniform(mm(0.9525)));
    assert_eq!(boxes[0].wrap_width(), mm(39.37 - 2.0 * 0.9525));
    let t = &boxes[0].text;
    assert_eq!(
        t.position,
        Point::from_mm(135.89 + 0.9525, -(193.04 + 0.9525))
    );
    assert_eq!(
        (t.style.h_align, t.style.v_align),
        (HAlign::Left, VAlign::Top)
    );
    assert_eq!(boxes[1].text.position, Point::from_mm(29.0, -19.0));
    // Vertical text: left-justified text starts at the bottom, top-justified at the left.
    assert_eq!(boxes[2].text.position, Point::from_mm(11.0, -19.0));
    assert!(
        (boxes[2].text.rotation - 90.0).abs() < 1e-9,
        "{}",
        boxes[2].text.rotation
    );
    assert_eq!(boxes[2].wrap_width(), mm(10.0 - 2.0));
    // Without a border the fill stays.
    let last = &boxes[3];
    assert!(matches!(last.fill, Fill::Color(_)));
    assert!(last.stroke.is_none());
    // Without `margins`: half the border plus 3/4 of the text height.
    assert_eq!(last.margins, BoxMargins::uniform(mm(1.27 * 0.75) - 50));
}

#[test]
fn library_text_boxes_turn_with_their_symbol() {
    // R7: a text box inside a library symbol, placed turned by 90°.
    use ecad_model::Point;
    use ecad_model::geometry::{HAlign, mm};
    use ecad_model::schematic::BoxMargins;
    let lib = r#"(symbol "L:Box" (symbol "Box_0_1"
          (text_box "Note" (at 0 2 0) (size 10 2) (margins 1 0.5 2 0.25)
            (stroke (width 0) (type default)) (fill (type none))
            (effects (font (size 1 1)) (justify left top)))
          (text_box private "hidden" (at 0 0 0) (size 1 1))))"#;
    let body = r#"(symbol (lib_id "L:Box") (at 50 50 0) (unit 1))
      (symbol (lib_id "L:Box") (at 50 50 90) (unit 1))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, lib, body));
    let flat = &sheet.symbols[0].text_boxes;
    assert_eq!(flat.len(), 1, "private boxes are not drawn");
    // Library Y is up and KiCad negates the size with it: the box runs from y = 2 up to
    // y = 4 above the symbol at (50, -50).
    assert_eq!(
        (flat[0].min, flat[0].max),
        (Point::from_mm(50.0, -48.0), Point::from_mm(60.0, -46.0))
    );
    assert_eq!(flat[0].text.position, Point::from_mm(51.0, -46.5));
    let turned = &sheet.symbols[1].text_boxes[0];
    assert_eq!(
        (turned.min, turned.max),
        (Point::from_mm(46.0, -50.0), Point::from_mm(48.0, -40.0))
    );
    // The library's left margin now sits at the bottom, its top margin on the left.
    assert_eq!(
        turned.margins,
        BoxMargins {
            left: mm(0.5),
            top: mm(2.0),
            right: mm(0.25),
            bottom: mm(1.0),
        }
    );
    assert!((turned.text.rotation - 90.0).abs() < 1e-9);
    assert_eq!(turned.text.style.h_align, HAlign::Left);
    assert_eq!(turned.text.position, Point::from_mm(46.5, -49.0));
    assert!(
        sheet.symbols[0]
            .fields
            .iter()
            .all(|f| f.text.text != "Note"),
        "not also a field"
    );
}

#[test]
fn tables_rule_areas_and_unknown_items_are_drawn_or_reported() {
    // KS15 (D9): one counted diagnostic per dropped kind; tables become cell texts and lines.
    let cell = |x: f64, y: f64, text: &str| {
        format!(
            r#"(table_cell "{text}" (at {x} {y} 0) (size 20 5) (margins 1 1 1 1) (span 1 1) (fill (type none)) (effects (font (size 1.27 1.27)) (justify left top)))"#
        )
    };
    let body = format!(
        r#"(table (column_count 2) (border (external yes) (header yes) (stroke (width 0)))
            (separators (rows yes) (cols yes) (stroke (width 0)))
            (cells {} {} {} {}))
          (rule_area (polyline (pts (xy 0 0) (xy 10 0) (xy 10 10) (xy 0 10)) (stroke (width 0) (type dash))))
          (ellipse_arc (center 0 0) (major_radius 2) (minor_radius 1))
          (ellipse_arc (center 0 0) (major_radius 2) (minor_radius 1))
          (net_chain "X")
          (bus_alias "USB" (members "D_P" "D_N"))"#,
        cell(10.0, 10.0, "A"),
        cell(30.0, 10.0, "B"),
        cell(10.0, 15.0, "C"),
        cell(30.0, 15.0, "D")
    );
    let (sheet, diagnostics) = read_one(&sheet_v(20_250_114, "", &body));
    let texts: Vec<_> = sheet
        .text_boxes
        .iter()
        .map(|t| t.text.text.as_str())
        .collect();
    assert_eq!(texts, ["A", "B", "C", "D"]);
    // Cells have no outline of their own: the table draws the lines.
    assert!(sheet.text_boxes.iter().all(|b| b.stroke.is_none()));
    // One row separator, one column separator per row and the border, then (S5-1) the two
    // elliptical arcs, drawn as polylines.
    assert_eq!(sheet.graphics.len(), 2 + 2 + 1 + 2);
    assert!(
        sheet.graphics[5..]
            .iter()
            .all(|g| matches!(g.shape, ecad_model::geometry::Shape::Polyline { .. }))
    );
    // The rule area is an area, drawn as its outline.
    assert_eq!(sheet.areas.len(), 1);
    assert_eq!(
        sheet.areas[0].kind,
        ecad_model::schematic::SchAreaKind::RuleArea
    );
    assert_eq!(sheet.areas[0].region.outline.bbox().width(), 10_000_000);
    assert_eq!(sheet.bus_aliases["USB"], ["D_P", "D_N"]);
    let skipped: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == "kicad.sch.skipped")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert!(skipped.iter().any(|m| m.contains("`net_chain`")));
}

#[test]
fn embedded_images_take_their_size_from_the_files_density() {
    // KS5.
    use base64::Engine;
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let chunk = |png: &mut Vec<u8>, kind: &[u8], body: &[u8]| {
        png.extend_from_slice(&(body.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(body);
        png.extend_from_slice(&[0; 4]);
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1055u32.to_be_bytes());
    ihdr.extend_from_slice(&348u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    let mut phys = Vec::new();
    phys.extend_from_slice(&3700u32.to_be_bytes());
    phys.extend_from_slice(&3700u32.to_be_bytes());
    phys.push(1);
    chunk(&mut png, b"pHYs", &phys);
    chunk(&mut png, b"IEND", &[]);
    let jpeg: Vec<u8> = [
        &[0xFF, 0xD8][..],
        &[0xFF, 0xC0, 0, 11, 8, 0x01, 0x2C, 0x02, 0x58, 1, 0, 0, 0],
        &[0xFF, 0xD9],
    ]
    .concat();
    let image = |data: &[u8], scale: f64| {
        let b64 = base64::engine::general_purpose::STANDARD.encode(data);
        let (a, b) = b64.split_at(10);
        format!(r#"(image (at 100 100) (scale {scale}) (data "{a}" "{b}"))"#)
    };
    let width = |version: u32, data: &[u8], scale: f64| {
        let (sheet, _) = read_one(&sheet_v(version, "", &image(data, scale)));
        let img = &sheet.images[0];
        (
            (img.max.x - img.min.x) as f64 / 1e6,
            (img.max.y - img.min.y) as f64 / 1e6,
        )
    };
    // 3700 px/m = 37 px/cm = 94 px/inch.
    let (w, _) = width(20_250_114, &png, 0.465_469);
    assert!((w - 132.7).abs() < 0.1, "{w}");
    let (w, _) = width(20_220_101, &png, 0.465_469);
    assert!((w - 1055.0 / 300.0 * 25.4 * 0.465_469).abs() < 0.01, "{w}");
    let (w, h) = width(20_250_114, &jpeg, 1.0);
    assert!(
        (w - 50.8).abs() < 0.001 && (h - 25.4).abs() < 0.001,
        "{w} {h}"
    );
}

/// KT-SCH-3.5
#[test]
fn png_density_stays_within_the_declared_chunk() {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&[0; 17]);
    let header = png.len();
    png.extend_from_slice(b"\0\0\0\x08pHYs");
    png.extend_from_slice(&3700u32.to_be_bytes());
    png.extend_from_slice(&3700u32.to_be_bytes());
    // The first byte of the checksum looks like the missing unit.
    png.extend_from_slice(&[1, 0, 0, 0]);
    assert_eq!(kicad_tools::sch::image_info(&png).density, None);
    png[header..header + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(kicad_tools::sch::image_info(&png).density, None);
    png[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(kicad_tools::sch::image_info(&png).density, None);
}

#[test]
fn texts_with_a_link_are_hyperlinks_and_directive_fields_are_parameters() {
    let body = r#"(text "KiCad" (at 10 10 0) (effects (font (size 1.27 1.27)) (href "https://kicad.org")))
      (text "plain" (at 10 20 0))
      (directive_label "D" (at 0 0 0) (shape dot) (fields_autoplaced yes)
        (property "Netclass" "Power" (at 2 0 0) (effects (font (size 1 1))))
        (property "Component Class" "" (at 2 0 0) (effects (font (size 1 1)) (hide yes))))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, "", body));
    assert_eq!(sheet.hyperlinks.len(), 1);
    assert_eq!(sheet.hyperlinks[0].url, "https://kicad.org");
    assert_eq!(sheet.hyperlinks[0].text.text, "KiCad");
    let texts: Vec<_> = sheet.texts.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["plain", "Power"]);
    let params = &sheet.labels[0].parameters;
    assert_eq!(params["Netclass"], "Power");
    assert_eq!(params["Component Class"], "");
}

#[test]
fn sheet_text_and_labels_ignore_hide_and_mirror_and_keep_upright() {
    // KS24.
    let body = r#"(text "A" (at 10 10 180) (effects (font (size 1.27 1.27)) (justify left mirror) hide))
      (label "N" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, "", body));
    assert!(
        sheet.texts[0].rotation.abs() < 1e-9,
        "{}",
        sheet.texts[0].rotation
    );
    assert!(!sheet.texts[0].style.mirrored);
    assert!(sheet.texts[0].visible);
    assert!(sheet.labels[0].text.visible);
}

#[test]
fn diagnostic_codes_follow_the_format_document_kebab_name_grammar() {
    // CX23.
    let lib = r#"(symbol "L:U" (symbol "U_0_1" (text_box "x" (at 0 0 0) (size 1 1)) (rectangle (start 0 0) (end 1 1) (fill (type hatch)))))"#;
    let body = r#"(symbol (lib_id "L:U") (at 0 0 0) (unit 1)) (symbol (lib_id "L:Missing") (at 0 0 0) (unit 1))
      (image (at 0 0) (data "!!!")) (image (at 0 0) (rotate 90) (data "AAAA")) (table (cells)) (foo)
      (directive_label "D" (shape diamond) (at 0 0 0))"#;
    let (_, diagnostics) = read_one(&sheet_v(20_250_114, lib, body));
    // Image rotation and directive label shapes are read since round 5, so they add none.
    assert!(diagnostics.len() >= 5, "{diagnostics:?}");
    let files: HashMap<&str, String> = [(
        "root.kicad_sch",
        sheet("R", &sheet_symbol("S", "S", "gone.kicad_sch")),
    )]
    .into();
    let design = read_files("root.kicad_sch", &files);
    let project = kicad_tools::read_project_with("p.kicad_pro", |p| {
        (p == "p.kicad_pro")
            .then(|| "{".to_owned())
            .or_else(|| (p == "p.kicad_sch").then(|| sheet("R", "")))
    })
    .unwrap();
    for d in diagnostics
        .iter()
        .chain(&design.diagnostics)
        .chain(&project.diagnostics)
    {
        let parts: Vec<_> = d.code.split('.').collect();
        assert_eq!(parts.len(), 3, "{}", d.code);
        assert_eq!(parts[0], "kicad");
        assert!(matches!(parts[1], "sch" | "project"), "{}", d.code);
        assert!(
            parts[2].chars().all(|c| c.is_ascii_lowercase() || c == '-'),
            "{}",
            d.code
        );
    }
}

#[test]
fn extreme_coordinates_neither_panic_nor_wrap() {
    // KS23.
    let body = r#"(bus_entry (at 1e300 -1e300) (size 1e300 nan))
      (sheet (at 1e300 1e300) (size 1e300 1e300))
      (text_box "x" (at -1e300 1e300 0) (size 1e300 -1e300) (margins 1e300 1e300 1e300 1e300))
      (image (at 1e300 1e300) (scale 1e300) (data "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"))
      (junction (at 9e18 -9e18) (diameter 1e300))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, "", body));
    let entry = &sheet.bus_entries[0];
    assert!(entry.points[1].x > entry.points[0].x - 1);
    assert_eq!(sheet.images.len(), 1);
}

#[test]
fn kicad_6_root_instances_set_designator_value_footprint_and_power_nets() {
    // KS20: in the default_instance era the properties hold library defaults.
    let lib = r#"(symbol "A:U" (symbol "U_1_1" (pin input line (at 0 0 0) (length 1) (name "I") (number "1"))))
      (symbol "power:GND" (power) (symbol "GND_1_1" (pin power_in line (at 0 0 270) (length 0) (name "GND") (number "1"))))"#;
    let body = r##"(symbol (lib_id "A:U") (at 10 10 0) (unit 1) (uuid "S1")
        (property "Reference" "U" (at 10 8 0)) (property "Value" "" (at 10 12 0)))
      (symbol (lib_id "power:GND") (at 30 10 0) (unit 1) (uuid "S2")
        (property "Reference" "#PWR" (at 30 8 0) (effects (hide yes))) (property "Value" "" (at 30 12 0)))
      (sheet_instances (path "/" (page "1")))
      (symbol_instances
        (path "/S1" (reference "U1") (unit 1) (value "TL072") (footprint "Pkg:SO8"))
        (path "/S2" (reference "#PWR01") (unit 1) (value "GND") (footprint "")))"##;
    let (sheet, _) = read_one(&sheet_v(20_220_404, lib, body));
    let u = &sheet.symbols[0];
    assert_eq!(u.designator, "U1");
    assert_eq!(u.value, "TL072");
    assert_eq!(u.footprint.as_deref(), Some("Pkg:SO8"));
    assert_eq!(reference_text(u), "U1");
    let value = u
        .fields
        .iter()
        .find(|f| f.role == FieldRole::Value)
        .unwrap();
    assert_eq!(value.text.text, "TL072");
    assert_eq!(sheet.symbols[1].designator, "#PWR01");
    assert_eq!(sheet.labels[0].text.text, "GND");
    assert_eq!(sheet.title_block["sheet_number"], "1");
    assert_eq!(sheet.title_block["sheet_count"], "1");
}

#[test]
fn page_numbers_reach_the_title_blocks() {
    // KS21.
    let files: HashMap<&str, String> = [
        (
            "root.kicad_sch",
            sheet(
                "ROOT",
                r#"(sheet (at 150 30) (size 20 10) (uuid "SA")
                    (property "Sheetname" "A" (at 150 29 0)) (property "Sheetfile" "a.kicad_sch" (at 150 41 0))
                    (instances (project "p" (path "/ROOT" (page "7")))))
                  (sheet_instances (path "/" (page "1")))"#,
            ),
        ),
        ("a.kicad_sch", sheet("A", "")),
    ]
    .into();
    let schematic = read_files("root.kicad_sch", &files).schematic.unwrap();
    let numbers: Vec<_> = schematic
        .sheets
        .iter()
        .map(|s| {
            (
                s.title_block["sheet_number"].as_str(),
                s.title_block["sheet_count"].as_str(),
            )
        })
        .collect();
    assert_eq!(numbers, [("1", "2"), ("7", "2")]);
}

#[test]
fn repeated_sheets_keep_page_numbers_and_names_at_each_depth() {
    let root = sheet(
        "ROOT",
        r#"
       (sheet (at 10 20) (size 20 10) (uuid "A")
         (property "Sheetname" "First") (property "Sheetfile" "port.kicad_sch")
         (instances (project "p" (path "/ROOT" (page "2")))))
       (sheet (at 50 20) (size 20 10) (uuid "B")
         (property "Sheetname" "Second") (property "Sheetfile" "port.kicad_sch")
         (instances (project "p" (path "/ROOT" (page "6")))))
       (sheet_instances (path "/" (page "1")))"#,
    );
    let port = sheet(
        "PORT",
        r#"
       (sheet (at 10 20) (size 20 10) (uuid "C")
         (property "Sheetname" "PHY") (property "Sheetfile" "phy.kicad_sch")
         (instances (project "p" (path "/ROOT/B" (page "9")) (path "/ROOT/A" (page "3")))))"#,
    );
    let files = [
        ("root.kicad_sch", root),
        ("port.kicad_sch", port),
        ("phy.kicad_sch", sheet("PHY", "")),
    ]
    .into();
    let sch = read_files("root.kicad_sch", &files).schematic.unwrap();
    let child = &sch.sheets[2];
    assert!(!child.title_block.contains_key("sheet_number"));
    assert_eq!(child.page_number_in("/A/C"), Some("3"));
    assert_eq!(child.page_number_in("/B/C"), Some("9"));
    assert_eq!(child.display_path_in("/A/C"), "/First/PHY/");
    assert_eq!(child.display_path_in("/B/C"), "/Second/PHY/");
    assert_eq!(child.page_number_in("/C"), None);
}

#[test]
fn text_variables_of_the_project_title_block_and_symbol_fields_expand() {
    // KS14.
    let pro = r#"{"text_variables": {"VAR": "v1", "NEST": "${VAR}!"}}"#;
    let body = r#"(title_block (title "${PROJECTNAME} board") (rev "C"))
      (text "${TITLE} rev ${REVISION}, ${NEST} ${UNKNOWN} \${VAR} p${#}/${##}" (at 10 10 0))
      (label "${VAR}" (at 0 0 0))
      (text_box "${VAR} box" (at 0 0 0) (size 10 5))
      (symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "S1")
        (property "Reference" "R1" (at 102 49 0))
        (property "Value" "${MPN}" (at 102 51 0))
        (property "MPN" "ABC" (at 102 53 0) (effects (hide yes))))
      (sheet_instances (path "/" (page "3")))"#;
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", pro.to_owned()),
        ("demo.kicad_sch", sheet("U1", body)),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    let sheet = &design.schematic.unwrap().sheets[0];
    assert_eq!(sheet.title_block["title"], "demo board");
    assert_eq!(
        sheet.texts[0].text,
        r"demo board rev C, v1! ${UNKNOWN} \${VAR} p3/1"
    );
    assert_eq!(sheet.labels[0].text.text, "${VAR}");
    assert_eq!(sheet.text_boxes[0].text.text, "v1 box");
    let sym = &sheet.symbols[0];
    let value = sym
        .fields
        .iter()
        .find(|f| f.role == FieldRole::Value)
        .unwrap();
    assert_eq!(value.text.text, "ABC");
    assert_eq!(sym.properties["Value"], "${MPN}");
}

/// KC4 (round 3): an expansion that would grow past 1 MiB stops before it allocates more,
/// leaves the text as written and is noted once.
#[test]
fn oversized_text_variable_expansion_is_left_as_written() {
    let body = format!(
        r#"(symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "S1")
        (property "Reference" "R1" (at 102 49 0))
        (property "Value" "${{B}}" (at 102 51 0))
        (property "A" "{a}" (at 102 53 0) (effects (hide yes)))
        (property "B" "{b}" (at 102 55 0) (effects (hide yes))))
      (text "small ${{UNKNOWN}}" (at 10 10 0))"#,
        a = "x".repeat(2_000),
        b = "${A}".repeat(1_000),
    );
    let design = kicad_tools::read_any("vars.kicad_sch", &sheet("U1", &body)).unwrap();
    let sheet = &design.schematic.as_ref().unwrap().sheets[0];
    let sym = &sheet.symbols[0];
    let field = |name: &str| {
        &sym.fields
            .iter()
            .find(|f| f.name == name)
            .unwrap()
            .text
            .text
    };
    assert_eq!(field("Value"), "${B}");
    assert_eq!(sheet.texts[0].text, "small ${UNKNOWN}");
    let notes: Vec<_> = design
        .diagnostics
        .iter()
        .filter(|d| d.message.contains("text variable expansion too large"))
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", design.diagnostics);
    assert_eq!(notes[0].code, "kicad.sch.unsupported");
}

#[test]
fn clock_low_and_falling_edge_clock_are_two_decorations() {
    // KS24: KiCad's `clock_low` and `edge_clock_high` are different shapes.
    use ecad_model::schematic::PinDecoration;
    let lib = r#"(symbol "L:FF" (symbol "FF_1_1"
          (pin input clock_low (at 0 0 0) (length 2.54) (name "A") (number "1"))
          (pin input edge_clock_high (at 0 2.54 0) (length 2.54) (name "B") (number "2"))))"#;
    let body = r#"(symbol (lib_id "L:FF") (at 10 10 0) (unit 1))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_114, lib, body));
    let decorations: Vec<_> = sheet.symbols[0].pins.iter().map(|p| p.decoration).collect();
    assert_eq!(
        decorations,
        [PinDecoration::ClockLow, PinDecoration::FallingEdgeClock]
    );
}

/// A resistor `R` library symbol for [`sheet_v`].
const LIB_R: &str = r#"(symbol "Device:R" (symbol "R_1_1"
      (pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))))"#;

/// A placed resistor with uuid `uid` and one instance path `path` carrying `extra`.
fn placed_r(uid: &str, reference: &str, flags: &str, path: &str, extra: &str) -> String {
    format!(
        r#"(symbol (lib_id "Device:R") (at 100 50 0) (unit 1) {flags} (uuid "{uid}")
      (property "Reference" "{reference}" (at 102 49 0))
      (property "Value" "10k" (at 102 51 0))
      (instances (project "demo" (path "{path}" (reference "{reference}") (unit 1) {extra}))))"#
    )
}

#[test]
fn project_variants_name_their_parts_states_and_fields() {
    // KS16 (R1): project variant names and descriptions, per-instance variant data.
    let pro = r#"{"schematic": {"variants": [
        {"name": "Lite", "description": "fewer parts"}, {"name": "Full"}]}}"#;
    let body = [
        placed_r(
            "S1",
            "R1",
            "",
            "/ROOT",
            r#"(variant (name "Lite") (dnp yes) (in_bom no) (field (name "Value") (value "22k")))
               (variant (name "Full") (on_board no))"#,
        ),
        placed_r(
            "S2",
            "R2",
            "(dnp yes)",
            "/ROOT",
            r#"(variant (name "Full") (dnp no))"#,
        ),
        placed_r(
            "S3",
            "R3",
            "",
            "/ROOT",
            r#"(variant (name "Extra") (symbol_override "Lib:R_Alt"))"#,
        ),
    ]
    .join("\n");
    let files: HashMap<&str, String> = [
        ("demo.kicad_pro", pro.to_owned()),
        ("demo.kicad_sch", sheet_v(20_260_306, LIB_R, &body)),
    ]
    .into();
    let design =
        kicad_tools::read_project_with("demo.kicad_pro", |p| files.get(p).cloned()).unwrap();
    let names: Vec<_> = design.variants.iter().map(|v| v.name.as_str()).collect();
    // The project's variants in its order, then names only the instances use.
    assert_eq!(names, ["Lite", "Full", "Extra"]);
    let [lite, full, extra] = &design.variants[..] else {
        panic!("three variants")
    };
    assert_eq!(lite.description.as_deref(), Some("fewer parts"));
    assert_eq!(full.description, None);
    let r1 = lite.part("R1").unwrap();
    assert_eq!(r1.dnp, Some(true));
    // From format 20260306 `in_bom no` means "not in the BOM".
    assert_eq!(r1.exclude_from_bom, Some(true));
    assert_eq!(r1.exclude_from_board, Some(false));
    assert_eq!(r1.fields["Value"], "22k");
    assert!(lite.part("R2").is_none(), "R2 is unchanged in Lite");
    assert_eq!(full.part("R1").unwrap().exclude_from_board, Some(true));
    // R2 is DNP as drawn and fitted in Full.
    assert_eq!(full.part("R2").unwrap().dnp, Some(false));
    let alt = extra.part("R3").unwrap().alternate.as_ref().unwrap();
    assert_eq!(alt.lib_id, "Lib:R_Alt");
    assert_eq!(alt.library.as_deref(), Some("Lib"));
    assert_eq!(lite.not_fitted().collect::<Vec<_>>(), ["R1"]);
}

#[test]
fn variant_discovery_and_fitting_follow_only_live_placements() {
    let root = sheet(
        "ROOT",
        r#"(sheet (uuid "a") (dnp yes)
              (property "Sheetname" "A") (property "Sheetfile" "middle.kicad_sch")
              (instances
                (project "old" (path "/OLD" (variant (name "Foreign"))))
                (project "demo" (path "/ROOT" (variant (name "Lite") (dnp no))))))
           (sheet (uuid "b")
              (property "Sheetname" "B") (property "Sheetfile" "middle.kicad_sch"))"#,
    );
    let middle = sheet("MIDDLE", &sheet_symbol("c", "C", "leaf.kicad_sch"));
    let leaf = sheet(
        "LEAF",
        &resistor(
            "S1",
            "R?",
            r#"(project "old" (path "/OLD/a/c" (reference "R99") (variant (name "Stale"))))
             (project "demo"
                (path "/ROOT/deleted/c" (reference "R3") (variant (name "Deleted")))
                (path "/ROOT/a/c" (reference "R1"))
                (path "/ROOT/b/c" (reference "R2") (variant (name "Lite") (on_board no))))"#,
        )
        .replace("(unit 1)", "(unit 1) (in_bom false)"),
    );
    let design = read_files(
        "demo.kicad_sch",
        &HashMap::from([
            ("demo.kicad_sch", root),
            ("middle.kicad_sch", middle),
            ("leaf.kicad_sch", leaf),
        ]),
    );
    let sch = design.schematic.unwrap();
    let r = &sch.sheets[2].symbols[0];
    assert_eq!(r.designator, "R1");
    assert_eq!(r.instance_designators.len(), 2);
    assert!(r.states_in("/a/c").dnp);
    assert!(!r.states_in("/b/c").dnp);
    assert!(r.exclude_from_bom);
    assert_eq!(design.variants.len(), 1);
    let lite = &design.variants[0];
    assert_eq!(lite.name, "Lite");
    assert_eq!(lite.part("R1").unwrap().dnp, Some(false));
    assert_eq!(lite.part("R2").unwrap().exclude_from_board, Some(true));
    assert_eq!(lite.part("R2").unwrap().exclude_from_bom, Some(true));
}

#[test]
fn variant_bom_flags_before_20260306_store_the_exclusion() {
    // KS16: KiCad wrote the exclusion itself under `in_bom` until format 20260306.
    let body = placed_r(
        "S1",
        "R1",
        "",
        "/ROOT",
        r#"(variant (name "A") (in_bom yes)) (variant (name "B") (in_bom no))"#,
    );
    let read = |version: u32| {
        kicad_tools::read_any("one.kicad_sch", &sheet_v(version, LIB_R, &body))
            .unwrap()
            .variants
            .iter()
            .map(|v| v.part("R1").unwrap().exclude_from_bom)
            .collect::<Vec<_>>()
    };
    assert_eq!(read(20_251_028), [Some(true), Some(false)]);
    assert_eq!(read(20_260_306), [Some(false), Some(true)]);
}

#[test]
fn sheet_states_and_sheet_variants_reach_the_parts_below() {
    // KS16: a sheet symbol's `(dnp yes)` / `(in_bom no)` apply to everything below it, and
    // its variant data per instance does the same in that variant.
    let sub = |name: &str, flags: &str, variant: &str| {
        format!(
            r#"(sheet (at 150 30) (size 20 10) (uuid "{name}") {flags}
              (property "Sheetname" "{name}" (at 150 29 0))
              (property "Sheetfile" "{name}.kicad_sch" (at 150 41 0))
              (instances (project "demo" (path "/ROOT" (page "2") {variant}))))"#
        )
    };
    let root = sheet_v(
        20_260_306,
        "",
        &[
            sub("a", "(dnp yes) (in_bom no)", ""),
            sub("b", "", r#"(variant (name "V") (dnp yes))"#),
        ]
        .join("\n"),
    );
    let child = |uid: &str, sheet: &str, reference: &str| {
        sheet_v(
            20_260_306,
            LIB_R,
            &placed_r(uid, reference, "", &format!("/ROOT/{sheet}"), ""),
        )
    };
    let files: HashMap<&str, String> = [
        ("demo.kicad_sch", root),
        ("a.kicad_sch", child("SA", "a", "R10")),
        ("b.kicad_sch", child("SB", "b", "R20")),
    ]
    .into();
    let design = read_files("demo.kicad_sch", &files);
    let schematic = design.schematic.as_ref().unwrap();
    let sym = |file: &str| {
        let sheet = schematic
            .sheets
            .iter()
            .find(|s| s.file_name == file)
            .unwrap();
        &sheet.symbols[0]
    };
    let r10 = sym("a.kicad_sch");
    assert!(r10.do_not_populate && r10.exclude_from_bom && !r10.exclude_from_board);
    let r20 = sym("b.kicad_sch");
    assert!(!r20.do_not_populate);
    assert_eq!(design.variants.len(), 1);
    let v = &design.variants[0];
    assert_eq!(v.part("R20").unwrap().dnp, Some(true));
    assert!(v.part("R10").is_none(), "{:?}", v.parts);
}

#[test]
fn a_sheet_used_below_a_dnp_sheet_and_elsewhere_is_fitted_per_instance() {
    // KS16: one child sheet placed twice, once by a `(dnp yes)` sheet symbol. As drawn, only
    // the parts of that instance are not fitted.
    let placed = |uid: &str, flags: &str| {
        format!(
            r#"(sheet (at 150 30) (size 20 10) (uuid "{uid}") {flags}
              (property "Sheetname" "{uid}" (at 150 29 0))
              (property "Sheetfile" "child.kicad_sch" (at 150 41 0)))"#
        )
    };
    let root = sheet_v(
        20_260_306,
        "",
        &[placed("u1", "(dnp yes) (on_board no)"), placed("u2", "")].join("\n"),
    );
    let child = sheet_v(
        20_260_306,
        LIB_R,
        r#"(symbol (lib_id "Device:R") (at 100 50 0) (unit 1) (uuid "R")
          (property "Reference" "R5" (at 102 49 0))
          (property "Value" "10k" (at 102 51 0))
          (instances (project "demo"
            (path "/ROOT/u1" (reference "R5") (unit 1))
            (path "/ROOT/u2" (reference "R6") (unit 1)))))"#,
    );
    let files: HashMap<&str, String> =
        [("demo.kicad_sch", root), ("child.kicad_sch", child)].into();
    let design = read_files("demo.kicad_sch", &files);
    assert!(
        !design
            .diagnostics
            .iter()
            .any(|d| d.message.contains("only some")),
        "{:?}",
        design.diagnostics
    );
    let schematic = design.schematic.unwrap();
    let sym = &schematic.sheets[1].symbols[0];
    assert!(!sym.do_not_populate && !sym.exclude_from_board);
    let under = sym.states_in("/u1");
    assert!(under.dnp && under.exclude_from_board && !under.exclude_from_bom);
    assert_eq!(sym.states_in("/u2"), PartStates::default());
    assert!(!sym.instance_states.contains_key("/u2"));
}

#[test]
fn each_sheet_instance_shows_its_own_unit() {
    // KS20 (R8): a two-unit part whose sheet is placed twice, one unit per instance.
    let lib = r#"(symbol "L:Dual"
        (symbol "Dual_1_1" (rectangle (start -1 -1) (end 1 1))
          (pin input line (at -3 0 0) (length 2) (name "A") (number "1")))
        (symbol "Dual_2_1" (circle (center 0 0) (radius 1))
          (pin input line (at -3 0 0) (length 2) (name "B") (number "2"))
          (pin output line (at 3 0 180) (length 2) (name "Y") (number "3"))))"#;
    let child = sheet_v(
        20_250_114,
        lib,
        r#"(symbol (lib_id "L:Dual") (at 10 10 0) (unit 1) (uuid "U")
          (property "Reference" "U1" (at 0 0 0))
          (instances (project "demo"
            (path "/ROOT/s1" (reference "U1") (unit 1))
            (path "/ROOT/s2" (reference "U1") (unit 2)))))"#,
    );
    let root = sheet_v(
        20_250_114,
        "",
        &[
            sheet_symbol("s1", "one", "dual.kicad_sch"),
            sheet_symbol("s2", "two", "dual.kicad_sch"),
        ]
        .join("\n"),
    );
    let files: HashMap<&str, String> = [("demo.kicad_sch", root), ("dual.kicad_sch", child)].into();
    let design = read_files("demo.kicad_sch", &files);
    let schematic = design.schematic.unwrap();
    let sym = &schematic.sheets[1].symbols[0];
    assert_eq!(sym.unit, 1);
    assert_eq!(sym.instance_units.get("/s2"), Some(&2));
    assert!(!sym.instance_units.contains_key("/s1"));
    assert_eq!(sym.other_units.len(), 1);
    assert_eq!(sym.other_units[0].unit, 2);
    let pins = |path: &str| -> Vec<&str> {
        sym.pins_in(path)
            .iter()
            .map(|p| p.number.as_str())
            .collect()
    };
    assert_eq!(pins("/s1"), ["1"]);
    assert_eq!(pins("/s2"), ["2", "3"]);
    assert!(matches!(
        sym.graphics_in("/s2")[0].shape,
        ecad_model::geometry::Shape::Circle { .. }
    ));
}

#[test]
fn kicad_6_root_instance_lists_give_symbols_their_unit_per_instance() {
    // KS20: KiCad 6 keeps the unit per instance in the root's `symbol_instances`.
    let lib = r#"(symbol "L:Dual"
        (symbol "Dual_1_1" (pin input line (at -3 0 0) (length 2) (name "A") (number "1")))
        (symbol "Dual_2_1" (pin input line (at -3 0 0) (length 2) (name "B") (number "2"))))"#;
    let child = sheet_v(
        20_211_123,
        lib,
        r#"(symbol (lib_id "L:Dual") (at 10 10 0) (unit 1) (uuid "U")
          (property "Reference" "U" (id 0) (at 0 0 0)))"#,
    );
    let root = sheet_v(
        20_211_123,
        "",
        &format!(
            "{}\n{}\n(symbol_instances (path \"/s1/U\" (reference \"U1\") (unit 1)) (path \"/s2/U\" (reference \"U1\") (unit 2)))",
            sheet_symbol("s1", "one", "dual.kicad_sch"),
            sheet_symbol("s2", "two", "dual.kicad_sch"),
        ),
    );
    let files: HashMap<&str, String> = [("demo.kicad_sch", root), ("dual.kicad_sch", child)].into();
    let design = read_files("demo.kicad_sch", &files);
    let sym = &design.schematic.unwrap().sheets[1].symbols[0];
    assert_eq!(sym.designator, "U1");
    assert_eq!(sym.unit_in("/s2"), 2);
    assert_eq!(sym.pins_in("/s2")[0].number, "2");
    assert_eq!(sym.pins_in("/s1")[0].number, "1");
}

#[test]
fn stacked_pin_numbers_become_one_pin_per_number() {
    // RC K4-2: `[1,2,5-6]` is one drawn pin standing for four pads.
    let lib = r#"(symbol "L:U" (symbol "U_1_1"
        (pin power_in line (at 0 0 0) (length 2.54) (name "GND") (number "[1,2,5-6]"))
        (pin passive line (at 0 5.08 0) (length 2.54) (name "A") (number "3"))))"#;
    let body =
        r#"(symbol (lib_id "L:U") (at 10 10 0) (unit 1) (property "Reference" "U1" (at 10 8 0)))"#;
    let (sheet, _) = read_one(&sheet_v(20_250_901, lib, body));
    let pins = &sheet.symbols[0].pins;
    let numbers: Vec<_> = pins.iter().map(|p| p.number.as_str()).collect();
    assert_eq!(numbers, ["1", "2", "5", "6", "3"]);
    assert!(pins.iter().all(|p| p.name == "GND" || p.number == "3"));
    assert!(pins[..4].iter().all(|p| p.position == pins[0].position));
    // Only the first of the stack draws its name and number.
    let shown: Vec<_> = pins.iter().map(|p| (p.show_name, p.show_number)).collect();
    assert_eq!(
        shown,
        [
            (true, true),
            (false, false),
            (false, false),
            (false, false),
            (true, true)
        ]
    );
    // KiCad expands the notation in files of any version; a malformed list stays as written.
    let (sheet, _) = read_one(&sheet_v(20_240_910, lib, body));
    assert_eq!(sheet.symbols[0].pins.len(), 5);
    let lib = lib.replace("[1,2,5-6]", "[1,6-2]");
    let (sheet, diagnostics) = read_one(&sheet_v(20_250_901, &lib, body));
    assert_eq!(sheet.symbols[0].pins[0].number, "[1,6-2]");
    assert!(
        diagnostics.iter().any(|d| d.message.contains("stacked")),
        "{diagnostics:?}"
    );
}

/// KT-SYMBOL-3.3: the first pin of a stack says what the sheet shows of it.
#[test]
fn a_stacked_pin_keeps_its_list_and_how_it_shows() {
    let read = |number: &str, more: &str, place: &str| {
        let lib = format!(
            r#"(symbol "L:U" (symbol "U_1_1"
            (pin power_in line (at 0 0 0) (length 2.54) (name "GND") (number "{number}") {more})
            (pin passive line (at 0 5 90) (length 2.54) (name "A") (number "[21,22]"))
            (pin passive line (at 0 9 0) (length 2.54) (name "B") (number "3") {more})))"#
        );
        let body = format!(
            r#"(symbol (lib_id "L:U") (at 10 10 {place}) (unit 1) (property "Reference" "U1" (at 0 0 0)))"#
        );
        let (sheet, diagnostics) = read_one(&sheet_v(20_261_123, &lib, &body));
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        sheet.symbols[0].pins.clone()
    };
    let pins = read("[10, 2,5-6,B\\\\,2]", "", "0");
    let shown = pins[0].stack.as_deref().unwrap();
    assert_eq!(shown.items, ["10", "2", "5-6", "B,2"]);
    assert_eq!((shown.count, shown.lowest.as_str()), (5, "2"));
    assert_eq!(shown.display, StackDisplay::All);
    assert!(!shown.icon_on_name && !shown.flipped);
    assert!(pins[1..5].iter().all(|p| p.stack.is_none()));
    assert!(
        pins.last().unwrap().stack.is_none(),
        "one number is no stack"
    );

    for (word, display) in [
        ("all", StackDisplay::All),
        ("first", StackDisplay::First),
        ("first_and_icon", StackDisplay::FirstAndIcon),
        ("first_and_count", StackDisplay::FirstAndCount),
        ("icon_only", StackDisplay::IconOnly),
    ] {
        let more = format!("(number_display {word}) (stack_icon_on_name yes)");
        let pins = read("[1,2]", &more, "0");
        let shown = pins[0].stack.as_deref().unwrap();
        assert_eq!(
            (shown.display, shown.icon_on_name),
            (display, true),
            "{word}"
        );
    }

    // The level pin and the upright one, whose columns change sides on their own.
    for (place, level, upright) in [
        ("0", false, false),
        ("0) (mirror x", true, false),
        ("0) (mirror y", false, true),
        ("180", true, true),
        ("90", false, true),
        ("270", true, false),
    ] {
        let pins = read("[1,2]", "", place);
        let flipped = |i: usize| pins[i].stack.as_deref().unwrap().flipped;
        assert_eq!((flipped(0), flipped(2)), (level, upright), "{place}");
    }
}

/// KT-SYMBOL-3.3: a map that sends a whole stack to other pads leaves the list on the sheet.
#[test]
fn a_mapped_stack_still_shows_its_list() {
    let source = include_str!("fixtures/pin-map.kicad_sch")
        .replace(r#" (edit "1" "[9,6-7]")"#, "")
        .replace(
            r#"(name "CAP+") (number "1")"#,
            r#"(name "CAP+") (number "[1,4]")"#,
        )
        .replace(r#"(entry "1" "2")"#, r#"(entry "[1,4]" "2")"#);
    let (sheet, _) = read_one(&source);
    let pin = &sheet.symbols[0].pins[0];
    assert_eq!(pin.pad_numbers(), ["2"]);
    assert_eq!(pin.stack.as_deref().unwrap().items, ["1", "4"]);
}

#[test]
fn legacy_power_symbols_take_their_net_from_the_hidden_pin() {
    // RC K4-4: before format 20230221 KiCad renames the value to the hidden power pin's name.
    let lib = r#"(symbol "power:+3V3" (power) (symbol "+3V3_0_1"
        (pin power_in line (at 0 0 90) (length 0) hide (name "+3V3") (number "1"))))"#;
    let body = r##"(symbol (lib_id "power:+3V3") (at 10 10 0) (unit 1)
        (property "Reference" "#PWR01" (at 10 8 0))
        (property "Value" "+3V3A" (at 10 6 0)))"##;
    let (sheet, diagnostics) = read_one(&sheet_v(20_211_123, lib, body));
    assert_eq!(sheet.labels[0].text.text, "+3V3");
    assert_eq!(sheet.symbols[0].value, "+3V3");
    let value = sheet.symbols[0]
        .fields
        .iter()
        .find(|f| f.role == FieldRole::Value)
        .unwrap();
    assert_eq!(value.text.text, "+3V3");
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("power symbol value")),
        "{diagnostics:?}"
    );
    // KiCad 7 and later files keep the value as the net name.
    let (sheet, _) = read_one(&sheet_v(20_230_221, lib, body));
    assert_eq!(sheet.labels[0].text.text, "+3V3A");
}

#[test]
fn zero_length_pins_keep_their_direction() {
    // RC K4-10: the direction of a pin without length comes from its written angle.
    let lib = r#"(symbol "L:Z" (symbol "Z_1_1"
        (pin passive line (at 0 0 0) (length 0) (name "A") (number "1"))
        (pin passive line (at 0 0 90) (length 0) (name "B") (number "2"))
        (pin passive line (at 0 0 180) (length 0) (name "C") (number "3"))
        (pin passive line (at 0 0 270) (length 0) (name "D") (number "4"))))"#;
    for (rotation, mirror) in [(0.0, ""), (90.0, ""), (0.0, "(mirror y)")] {
        let body = format!(
            r#"(symbol (lib_id "L:Z") (at 10 10 {rotation}) {mirror} (unit 1) (property "Reference" "Z1" (at 10 8 0)))"#
        );
        let (sheet, _) = read_one(&sheet_v(20_250_318, lib, &body));
        let directions: Vec<f64> = sheet.symbols[0].pins.iter().map(|p| p.direction).collect();
        let expected: Vec<f64> = [0.0, 90.0, 180.0, 270.0]
            .iter()
            .map(|&a: &f64| {
                let a = a + rotation;
                if mirror.is_empty() { a } else { 180.0 - a }.rem_euclid(360.0)
            })
            .collect();
        for (d, e) in directions.iter().zip(&expected) {
            assert!(
                (d - e).abs() < 1e-6,
                "{rotation} {mirror}: {directions:?} vs {expected:?}"
            );
        }
    }
}

#[test]
fn pin_map_edits_match_the_exported_pads_without_renumbering_the_drawing() {
    // Reduced from our 10.99.0 schematic. In kicad-cli sch export netlist --format kicadxml
    // CAP+ has pad nodes 9, 6 and 7. Next is on pad 1 but its net still ends in -Pad2.
    let (sheet, diagnostics) = read_one(include_str!("fixtures/pin-map.kicad_sch"));
    let pins = &sheet.symbols[0].pins;
    assert_eq!(pins.len(), 2);
    assert_eq!(pins[0].number, "1");
    assert_eq!(pins[0].pad_numbers(), ["9", "6", "7"]);
    assert_eq!(pins[1].number, "2");
    assert_eq!(pins[1].pad_numbers(), ["1"]);
    assert_eq!(sheet.symbols[1].pins[0].pad_numbers(), ["1"]);
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.contains("pin_map") || d.message.contains("associated_footprints")),
        "{diagnostics:?}"
    );
}

#[test]
fn malformed_mapped_stacks_keep_the_physical_target() {
    // 10.99.0 exports this pad name literally when the range prefixes disagree.
    let source = include_str!("fixtures/pin-map.kicad_sch").replace("[9,6-7]", "[ZZ9-10]");
    let (sheet, diagnostics) = read_one(&source);
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), ["[ZZ9-10]"]);
    assert!(
        diagnostics.iter().any(|d| d.message.contains("stacked")),
        "{diagnostics:?}"
    );
}

#[test]
fn oversized_mapped_stacks_respect_the_pin_expansion_limit() {
    // The same bound applies to comma-separated values as to ranges.
    let stack = format!("[{}1]", "2,".repeat(4096));
    let source = include_str!("fixtures/pin-map.kicad_sch").replace("[9,6-7]", &stack);
    let (sheet, diagnostics) = read_one(&source);
    assert!(
        diagnostics.iter().any(|d| d.message.contains("stacked")),
        "{diagnostics:?}"
    );
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), [stack]);
}

#[test]
fn maps_look_up_the_logical_stack_before_expanding_pad_targets() {
    let source = include_str!("fixtures/pin-map.kicad_sch")
        .replace(r#" (edit "1" "[9,6-7]")"#, "")
        .replace(
            r#"(name "CAP+") (number "1")"#,
            r#"(name "CAP+") (number "[1,4]")"#,
        );
    // A mapping for "1" does not apply to the distinct logical pin "[1,4]".
    let (sheet, _) = read_one(&source);
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), ["1"]);
    assert_eq!(sheet.symbols[0].pins[1].pad_numbers(), ["4"]);
    let (sheet, _) = read_one(&source.replace(r#"(entry "1" "2")"#, r#"(entry "[1,4]" "2")"#));
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), ["2"]);
    assert_eq!(sheet.symbols[0].pins.len(), 2);
}

#[test]
fn footprint_associations_and_override_modes_choose_the_active_map() {
    let source = include_str!("fixtures/pin-map.kicad_sch");
    let override_node = r#"(pin_map_override (mode named_map) (map "ALT") (edit "1" "[9,6-7]"))"#;
    for (mode, first, second) in [
        ("", "2", "1"),
        (
            r#"(pin_map_override (mode library_default) (edit "1" "9"))"#,
            "9",
            "1",
        ),
        (
            r#"(pin_map_override (mode identity) (edit "1" "9"))"#,
            "1",
            "2",
        ),
        (
            r#"(pin_map_override (mode named_map) (map "missing"))"#,
            "2",
            "1",
        ),
    ] {
        let (sheet, _) = read_one(&source.replace(override_node, mode));
        let pins = &sheet.symbols[0].pins;
        assert_eq!(pins[0].pad_numbers(), [first], "{mode}");
        assert_eq!(pins[1].pad_numbers(), [second], "{mode}");
    }
    let unmatched = source.replace(r#"(footprint "Test:U2""#, r#"(footprint "Test:u2""#);
    let (sheet, _) = read_one(&unmatched.replace(override_node, ""));
    assert_eq!(sheet.symbols[0].pins[0].pad_numbers(), ["1"]);
    let (sheet, _) = read_one(&unmatched);
    assert_eq!(sheet.symbols[0].pins[1].pad_numbers(), ["1"]);
}

#[test]
fn nested_sheet_reuse_reports_hierarchy_limits() {
    let parent = |id: &str, child: &str| {
        let body: String = (0..256)
            .map(|i| {
                let key = format!("sheet-{i}");
                sheet_symbol(&key, &key, child)
            })
            .collect();
        sheet(id, &body)
    };
    let d = read_files(
        "root.kicad_sch",
        &HashMap::from([
            ("root.kicad_sch", parent("R", "middle.kicad_sch")),
            ("middle.kicad_sch", parent("M", "child.kicad_sch")),
            ("child.kicad_sch", sheet("C", "")),
        ]),
    );
    assert!(
        d.diagnostics
            .iter()
            .any(|d| d.code == "kicad.sch.instance-limit")
    );
    let sch = d.schematic.unwrap();
    assert_eq!(sch.instances.len(), 3);
    assert!(sch.instances.iter().all(|i| i.parent.is_none()));
}
