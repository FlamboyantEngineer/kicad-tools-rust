//! Symbols and footprints taken out of sheets and boards (KT-TABLE-6).

use ecad_model::geometry::Shape;
use kicad_tools::library::{
    BoardParts, ExtractOptions, Extracted, FootprintFolder, LibraryError, Pick, SheetParts,
    SymbolCopy, copy_symbol, extract_footprint, extract_symbol, put_extracted_symbol, read_symbol,
    replace_symbol,
};
use kicad_tools::{read_board, read_footprint};

const PLAIN: ExtractOptions<'_> = ExtractOptions {
    name: None,
    keep_fields: false,
    project: None,
    root_sheet: None,
    generator: None,
};

fn messages(taken: &Extracted) -> String {
    let messages = taken.diagnostics.iter().map(|d| d.message.as_str());
    messages.collect::<Vec<_>>().join("\n")
}

fn board(version: u32, more: &str) -> String {
    format!(
        r#"(kicad_pcb (version {version}) (generator "pcbnew")
  (layers (0 "F.Cu" signal) (4 "In1.Cu" signal) (6 "In2.Cu" signal) (2 "B.Cu" signal))
  (net 0 "") (net 1 "GND")
  {more})"#
    )
}

fn sheet(symbols: &str, placed: &str) -> String {
    format!(
        r#"(kicad_sch (version 20250114) (generator "eeschema") (uuid "root") (paper "A4")
  (lib_symbols {symbols}) {placed})"#
    )
}

fn kept(id: &str, unit: &str, pin: &str) -> String {
    format!(
        r#"(symbol "{id}" (property "Reference" "U" (at 0 0 0)) (property "Value" "{unit}" (at 0 0 0))
          (property "Footprint" "" (at 0 0 0)) (property "Datasheet" "" (at 0 0 0))
          (symbol "{unit}_1_1" (pin input line (at 0 0 0) (length 2.54) (name "{pin}") (number "1"))))"#
    )
}

fn placed(id: &str, reference: &str, more: &str) -> String {
    format!(
        r#"(symbol (lib_id "{id}") (at 10 10 0) (unit 1) (uuid "id-{reference}")
          (property "Reference" "{reference}" (at 0 0 0)) (property "Value" "10k" (at 0 0 0))
          (property "Footprint" "Lib:R" (at 0 0 0)) (property "MPN" "RC-1" (at 0 0 0)) {more})"#
    )
}

fn footprint(text: &str, pick: &str) -> Extracted {
    extract_footprint(text, Pick::Reference(pick), &PLAIN).unwrap()
}

/// The text on one line, with single spaces, for a look at what is in it.
fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `text` has each of `parts`.
fn assert_has(text: &str, parts: &[&str]) {
    let text = flat(text).replace(" )", ")");
    for part in parts {
        assert!(text.contains(part), "no {part} in {text}");
    }
}

/// KT-TABLE-6.1
#[test]
fn a_symbol_comes_as_the_sheet_has_it() {
    let text = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("R_1", "R_1", "CHANGED")),
        &(placed("Lib:R", "R1", "") + &placed("Lib:R", "R2", r#"(lib_name "R_1")"#)),
    );
    let pin = |reference: &str, name| {
        let options = ExtractOptions { name, ..PLAIN };
        let taken = extract_symbol(&text, Pick::Reference(reference), &options).unwrap();
        let symbol = read_symbol(&taken.text, &taken.name).unwrap().item;
        (taken.name, symbol.pins[0].name.clone())
    };
    assert_eq!(pin("R1", None), ("R".into(), "IN".into()));
    assert_eq!(pin("R2", None), ("R".into(), "CHANGED".into()));
    assert_eq!(pin("R2", Some("R_new")), ("R_new".into(), "CHANGED".into()));
}

/// KT-TABLE-6.1
#[test]
fn a_sheet_copy_matches_both_spellings_of_a_slash() {
    let text = sheet(
        &kept("L:Copy/IO", "Copy/IO", "IN"),
        &placed("Lib:R{slash}A", "R1", r#"(lib_name "L:Copy{slash}IO")"#),
    );
    let options = ExtractOptions {
        name: Some("R_A"),
        ..PLAIN
    };
    for pick in [
        Pick::Name("Lib:R/A"),
        Pick::Name("R/A"),
        Pick::Reference("R1"),
    ] {
        let taken = extract_symbol(&text, pick, &options).unwrap();
        let symbol = read_symbol(&taken.text, "R_A").unwrap().item;
        assert_eq!(symbol.pins[0].name, "IN");
    }
    let taken = extract_symbol(&text, Pick::Name("Lib:R{slash}A"), &PLAIN).unwrap();
    assert_eq!(taken.name, "R{slash}A");
    let text = text.replace("R{slash}A", "R/A");
    let invalid = extract_symbol(&text, Pick::Name("R/A"), &PLAIN);
    assert!(matches!(invalid, Err(LibraryError::Unsupported(_))));
}

/// KT-TABLE-6.1: also one that is not placed any more, by its name.
#[test]
fn a_symbol_is_found_by_reference_id_or_name() {
    let text = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("Lib:Gone", "Gone", "OLD")),
        &placed("Lib:R", "R1", ""),
    );
    let name = |pick| extract_symbol(&text, pick, &PLAIN).map(|t| (t.name, t.reference));
    let r1 = Ok(("R".to_owned(), "R1".to_owned()));
    assert_eq!(name(Pick::Reference("R1")), r1);
    assert_eq!(name(Pick::Id("id-R1")), r1);
    assert_eq!(name(Pick::Name("Lib:R")), r1);
    assert_eq!(name(Pick::Name("R")), r1);
    assert_eq!(name(Pick::Name("Gone")), Ok(("Gone".into(), String::new())));
    for pick in [Pick::Reference("R9"), Pick::Id("R1"), Pick::Name("Other:R")] {
        assert!(
            matches!(name(pick), Err(LibraryError::Missing(_))),
            "{pick:?}"
        );
    }
}

#[test]
fn short_names_must_identify_one_library_item() {
    let copies = kept("A:R", "R", "A") + &kept("B:R", "R", "B");
    let first = placed("A:R", "R1", "");
    let both = format!("{first}{}", placed("B:R", "R2", ""));
    for placed in ["", first.as_str(), both.as_str()] {
        let text = sheet(&copies, placed);
        let take = |name| extract_symbol(&text, Pick::Name(name), &PLAIN);
        assert!(matches!(take("R"), Err(LibraryError::Unsupported(_))));
        let taken = take("B:R").unwrap();
        assert_eq!(
            read_symbol(&taken.text, "R").unwrap().item.pins[0].name,
            "B"
        );
    }
    let text = board(
        20_241_229,
        r#"(footprint "A:R" (property "Reference" "R1"))
        (footprint "B:R" (property "Reference" "R2"))
        (footprint "B:R" (property "Reference" "R3"))"#,
    );
    let take = |name| extract_footprint(&text, Pick::Name(name), &PLAIN);
    assert!(matches!(take("R"), Err(LibraryError::Unsupported(_))));
    assert_eq!(take("B:R").unwrap().reference, "R2");
}

#[test]
fn distinct_sheet_copies_need_a_placement_to_choose_between_them() {
    let text = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("R_1", "R_1", "CHANGED")),
        &(placed("Lib:R", "R1", "") + &placed("Lib:R", "R2", r#"(lib_name "R_1")"#)),
    );
    assert!(matches!(
        extract_symbol(&text, Pick::Name("Lib:R"), &PLAIN),
        Err(LibraryError::Unsupported(_))
    ));
    let edited = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("R_1", "R_1", "CHANGED")),
        &placed("Lib:R", "R2", r#"(lib_name "R_1")"#),
    );
    let taken = extract_symbol(&edited, Pick::Name("R"), &PLAIN).unwrap();
    assert_eq!(
        read_symbol(&taken.text, "R").unwrap().item.pins[0].name,
        "CHANGED"
    );
}

#[test]
fn references_kept_only_by_other_projects_cannot_select_a_part() {
    let other = r#"(instances (project "other" (path "/b" (reference "R2"))))"#;
    let text = sheet(&kept("Lib:R", "R", "IN"), &placed("Lib:R", "R1", other));
    let options = ExtractOptions {
        project: Some("own"),
        ..PLAIN
    };
    for reference in ["R1", "R2"] {
        assert!(matches!(
            extract_symbol(&text, Pick::Reference(reference), &options),
            Err(LibraryError::Missing(_))
        ));
    }
    let older = sheet(&kept("Lib:R", "R", "IN"), &placed("Lib:R", "R1", ""));
    let taken = extract_symbol(&older, Pick::Reference("R1"), &options).unwrap();
    assert_eq!(taken.name, "R");
}

/// KT-TABLE-6.1: a sheet used twice has a reference for each use, and keeps those of other projects.
#[test]
fn references_of_other_projects_do_not_count() {
    let uses = |own: &str, other: &str| {
        format!(
            r#"(instances (project "own" (path "/a" (reference "{own}") (unit 1)))
               (project "other" (path "/b" (reference "{other}") (unit 1))))"#
        )
    };
    let text = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("Lib:C", "C", "IN")),
        &(placed("Lib:R", "X1", &uses("X1", "X2")) + &placed("Lib:C", "X9", &uses("X2", "X1"))),
    );
    let of = |project, reference| {
        let options = ExtractOptions { project, ..PLAIN };
        extract_symbol(&text, Pick::Reference(reference), &options).map(|t| t.name)
    };
    assert_eq!(of(Some("own"), "X1"), Ok("R".into()));
    assert_eq!(of(Some("own"), "X2"), Ok("C".into()));
    assert_eq!(of(Some("other"), "X1"), Ok("C".into()));
    // Without the project, two different parts have it.
    assert!(matches!(of(None, "X1"), Err(LibraryError::Unsupported(_))));
}

/// KT-TABLE-6.2
#[test]
fn fields_of_the_part_come_when_asked_for() {
    let text = sheet(&kept("Lib:R", "R", "IN"), &placed("Lib:R", "R1", ""));
    let fields = |keep_fields| {
        let options = ExtractOptions {
            keep_fields,
            ..PLAIN
        };
        let taken = extract_symbol(&text, Pick::Reference("R1"), &options).unwrap();
        let symbol = read_symbol(&taken.text, "R").unwrap().item;
        ["Reference", "Value", "Footprint", "MPN"]
            .map(|key| symbol.properties.get(key).cloned().unwrap_or_default())
    };
    assert_eq!(fields(false), ["U", "R", "", ""]);
    assert_eq!(fields(true), ["U", "10k", "Lib:R", "RC-1"]);
}

/// KT-TABLE-6.2
#[test]
fn keeping_placed_fields_decodes_each_sheet_value_once() {
    let more = r#"(property private "Source" "A{brace}slash}B" (at 0 0 0))"#;
    let placed = placed("Lib:R", "R1", more)
        .replace("10k", "1{slash}4")
        .replace("RC-1", "R{space}1");
    let text = sheet(&kept("Lib:R", "R", "IN"), &placed);
    let options = ExtractOptions {
        keep_fields: true,
        ..PLAIN
    };
    let taken = extract_symbol(&text, Pick::Reference("R1"), &options).unwrap();
    let symbol = read_symbol(&taken.text, "R").unwrap().item;
    assert_eq!(symbol.value, "1/4");
    assert_eq!(symbol.properties["MPN"], "R 1");
    assert_eq!(symbol.properties["Source"], "A{slash}B");
    assert!(!symbol.properties.contains_key("private"));
}

/// KT-TABLE-6.3: a library states a version of its own format, not that of the sheet.
#[test]
fn an_extracted_symbol_goes_into_a_library() {
    let text = sheet(&kept("Lib:R", "R", "IN"), &placed("Lib:R", "R1", ""));
    let taken = extract_symbol(&text, Pick::Reference("R1"), &PLAIN).unwrap();
    assert_has(&taken.text, &["(version 20241209)"]);
    let library = r#"(kicad_symbol_lib (version 20241209) (generator "x")
  (symbol "First" (property "Value" "First" (at 0 0 0)))
  (symbol "R" (property "Value" "old" (at 0 0 0)))
  (symbol "Last" (property "Value" "Last" (at 0 0 0))))"#;
    let copy = SymbolCopy {
        from: &taken.text,
        name: "R",
        into: Some(library),
        new_name: "R",
    };
    assert_eq!(copy_symbol(&copy), Err(LibraryError::Exists("R".into())));
    let new = replace_symbol(&copy).unwrap();
    assert_eq!(read_symbol(&new, "R").unwrap().item.pins[0].name, "IN");
    assert!(!new.contains("\"old\""));
    let (start, end) = library.split_once("(symbol \"R\"").unwrap();
    let end = end.split_once("(symbol \"Last\"").unwrap().1;
    assert!(new.starts_with(start) && new.ends_with(end), "{new}");
}

/// KT-TABLE-6.3: the library stays readable for the KiCad that made it.
#[test]
fn an_older_library_keeps_its_format() {
    let kept = kept("Lib:R", "R", "IN").replace(
        "(number \"1\")",
        "(number \"1\") (alternate \"SDA\" bidirectional line)",
    );
    let text = sheet(&kept, &placed("Lib:R", "R1", ""));
    let taken = extract_symbol(&text, Pick::Reference("R1"), &PLAIN).unwrap();
    let library = "(kicad_symbol_lib (version 20211014) (generator x)\n)\n";
    let new = put_extracted_symbol(Some(library), &taken, false).unwrap();
    assert!(new.text.starts_with("(kicad_symbol_lib (version 20211014)"));
    assert_eq!(read_symbol(&new.text, "R").unwrap().item.pins[0].name, "IN");
    assert_eq!(new.diagnostics.len(), 1);
    assert_eq!(new.diagnostics[0].code, "kicad.lib.not-written");
    assert!(
        new.diagnostics[0]
            .message
            .contains("alternate functions of pins")
    );
    let again = put_extracted_symbol(Some(&new.text), &taken, false);
    assert_eq!(again, Err(LibraryError::Exists("R".into())));
    let again = put_extracted_symbol(Some(&new.text), &taken, true).unwrap();
    assert_eq!(again.text, new.text);
    // A program that kept only the name and the text gets the same.
    let kept = Extracted::new(taken.name.as_str(), taken.text.as_str());
    let from_kept = put_extracted_symbol(Some(library), &kept, false).unwrap();
    assert_eq!(from_kept, new);
    let whole = put_extracted_symbol(None, &taken, false).unwrap();
    assert!(whole.text.contains("SDA") && whole.diagnostics.is_empty());
}

/// KT-TABLE-6.4: at the origin, not turned, without what belongs to the board.
#[test]
fn a_turned_footprint_comes_home() {
    let text = board(
        20_241_229,
        r#"(footprint "Lib:SOT" (locked yes) (layer "F.Cu") (uuid "u") (at 100 50 90)
          (descr "Small") (property "Reference" "Q1" (at 0 -2 90) (layer "F.SilkS") (effects (font (size 1 1))))
          (property "Value" "BC847" (at 0 2 90) (layer "F.Fab") (effects (font (size 1 1))))
          (property "MPN" "BC847B" (at 0 0 90) (layer "F.Fab") (effects (font (size 1 1))))
          (path "/x") (sheetname "S") (attr smd dnp)
          (fp_line (start -1 0) (end 1 0) (stroke (width 0.1) (type solid)) (layer "F.SilkS"))
          (pad "1" smd rect (at -1 0 90) (size 0.6 1) (layers "F.Cu" "F.Mask") (net 1 "GND") (pinfunction "B"))
          (pad "2" smd rect (at 1 0 135) (size 0.6 1) (layers "F.Cu" "F.Mask"))
          (zone (net 1) (net_name "GND") (layer "F.Cu") (polygon (pts (xy 101 50) (xy 100 49) (xy 102 49)))))"#,
    );
    let taken = footprint(&text, "Q1");
    assert_eq!(
        (taken.name.as_str(), taken.reference.as_str()),
        ("SOT", "Q1")
    );
    assert_has(
        &taken.text,
        &[
            "(footprint \"SOT\" (version 20241229)",
            "\"REF**\"",
            "(property \"Value\" \"SOT\"",
            "(attr smd)",
            "(descr \"Small\")",
            "(start -1 0)",
            // A turn by 90 degrees puts the board's +X on the footprint's +Y.
            "(xy 0 1) (xy 1 0) (xy 1 2)",
        ],
    );
    for gone in [
        "GND",
        "pinfunction",
        "locked",
        "sheetname",
        "BC847",
        "path",
        "uuid \"u\"",
        "dnp",
    ] {
        assert!(!taken.text.contains(gone), "{gone} in {}", taken.text);
    }
    assert!(
        taken.diagnostics.iter().any(|d| d.items == ["MPN"]),
        "{:?}",
        taken.diagnostics
    );
    let read = read_footprint("SOT.kicad_mod", &taken.text).unwrap();
    let pads = &read.footprints[0].pads;
    let angles: Vec<_> = pads.iter().map(|p| p.rotation.rem_euclid(360.0)).collect();
    assert_eq!(angles, [0.0, 45.0]);
}

/// KT-TABLE-6.4: newer boards have zones in the frame of the footprint.
#[test]
fn zones_move_only_where_they_are_on_the_board() {
    let text = |version| {
        board(
            version,
            r#"(footprint "Z" (layer "F.Cu") (at 100 50) (property "Reference" "Z1" (at 0 0) (layer "F.SilkS"))
              (zone (layer "F.Cu") (polygon (pts (xy 1 2) (xy 3 4) (xy 5 6)))))"#,
        )
    };
    assert_has(
        &footprint(&text(20_260_616), "Z1").text,
        &["(xy 1 2) (xy 3 4)"],
    );
    assert_has(
        &footprint(&text(20_241_229), "Z1").text,
        &["(xy -99 -48) (xy -97 -46)"],
    );
}

/// KT-TABLE-6.5: a footprint on the bottom comes as it is on the front.
#[test]
fn a_footprint_on_the_bottom_is_turned_over() {
    let text = board(
        20_241_229,
        r#"(footprint "Lib:J" (layer "B.Cu") (at 10 20 180)
          (property "Reference" "J1" (at 1 2 0) (layer "B.SilkS") (effects (font (size 1 1)) (justify mirror)))
          (fp_line (start 0 1) (end 3 1) (stroke (width 0.1) (type solid)) (layer "B.SilkS"))
          (pad "1" smd roundrect (at 1 0.5 210) (size 1 2) (layers "B.Cu" "B.Mask") (roundrect_rratio 0) (chamfer_ratio 0.2) (chamfer top_left))
          (pad "2" thru_hole circle (at -1 0 180) (size 2 2) (drill 1 (offset 0 0.25)) (layers "*.Cu" "*.Mask"))
          (zone (layer "In1.Cu") (polygon (pts (xy 10 20) (xy 11 20) (xy 10 21))))
          (model "${KICAD9_3DMODEL_DIR}/J.step" (offset (xyz 1 2 3)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0))))"#,
    );
    let taken = footprint(&text, "J1").text;
    assert_has(
        &taken,
        &[
            "(layer \"F.Cu\")",
            "(at 1 -2 0) (layer \"F.SilkS\")",
            "(start 0 -1) (end 3 -1)",
            "(at 1 -0.5 -30)",
            "(layers \"F.Cu\" \"F.Mask\")",
            "(chamfer bottom_left)",
            "(offset 0 -0.25)",
            "(layers \"*.Cu\" \"*.Mask\")",
            "(layer \"In2.Cu\")",
            "(xyz 1 2 3)",
        ],
    );
    assert!(
        !taken.contains("mirror") && !taken.contains("\"B."),
        "{taken}"
    );
}

/// KT-TABLE-6.5
#[test]
fn what_cannot_be_turned_over_is_refused() {
    let text = |side: &str| {
        board(
            20_241_229,
            &format!(
                r#"(footprint "P" (layer "{side}.Cu") (at 0 0) (property "Reference" "P1" (at 0 0) (layer "F.SilkS"))
                  (pad "7" thru_hole circle (at 0 0) (size 2 2) (drill 1) (layers "*.Cu")
                    (padstack (mode front_inner_back) (layer "Inner" (shape circle) (size 1 1)))))"#
            ),
        )
    };
    let taken = |side| extract_footprint(&text(side), Pick::Reference("P1"), &PLAIN);
    assert_has(&taken("F").unwrap().text, &["(padstack"]);
    let Err(LibraryError::Unsupported(why)) = taken("B") else {
        panic!("turned over");
    };
    assert!(why.contains("pad 7"), "{why}");
}

/// KT-TABLE-6.6: a board keeps the data of embedded files once, for all footprints.
#[test]
fn embedded_files_come_along() {
    let text = board(
        20_241_229,
        r#"(footprint "M" (layer "F.Cu") (at 0 0) (property "Reference" "M1" (at 0 0) (layer "F.SilkS"))
            (embedded_files (file (name "m.step") (type model)) (file (name "lost.step") (type model)))
            (model "kicad-embed://m.step") (model "${KIPRJMOD}/own.step"))
          (embedded_files (file (name "m.step") (type model) (data |AAAA|) (checksum "1"))
            (file (name "other.step") (type model) (data |BBBB|) (checksum "2")))"#,
    );
    let taken = footprint(&text, "M1");
    assert_has(&taken.text, &["(data |AAAA|)", "(checksum \"1\")"]);
    assert!(!taken.text.contains("other.step"));
    let notes = messages(&taken);
    assert!(
        notes.contains("lost.step") && notes.contains("own.step"),
        "{notes}"
    );
}

/// KT-TABLE-6.6: the root sheet has the files of all sheets.
#[test]
fn a_symbol_takes_files_from_the_root_sheet() {
    let symbol = kept("Lib:R", "R", "IN").replacen(
        r#""Datasheet" """#,
        r#""Datasheet" "kicad-embed://r.pdf""#,
        1,
    );
    let text = sheet(&symbol, &placed("Lib:R", "R1", ""));
    let root = sheet(
        "",
        r#"(embedded_files (file (name "r.pdf") (type datasheet) (data |CCCC|) (checksum "3")))"#,
    );
    let taken = |root_sheet| {
        let options = ExtractOptions {
            root_sheet,
            ..PLAIN
        };
        extract_symbol(&text, Pick::Reference("R1"), &options).unwrap()
    };
    assert!(messages(&taken(None)).contains("r.pdf"));
    let whole = taken(Some(root.as_str()));
    assert_has(&whole.text, &["(data |CCCC|)"]);
    assert_eq!(whole.diagnostics, []);
}

/// KT-TABLE-6.7
#[test]
fn an_extracted_footprint_goes_into_a_folder() {
    let text = board(
        20_241_229,
        r#"(footprint "Lib:A" (layer "F.Cu") (at 5 5) (property "Reference" "A1" (at 0 0) (layer "F.SilkS")))
           (footprint "Lib:B" (layer "F.Cu") (at 5 5) (property "Reference" "A1" (at 0 0) (layer "F.SilkS")))"#,
    );
    let by_name = extract_footprint(&text, Pick::Name("A"), &PLAIN).unwrap();
    // Two different footprints have the reference.
    let both = extract_footprint(&text, Pick::Reference("A1"), &PLAIN);
    assert!(matches!(both, Err(LibraryError::Unsupported(_))));
    let options = ExtractOptions {
        name: Some("a/b"),
        ..PLAIN
    };
    assert!(extract_footprint(&text, Pick::Name("A"), &options).is_err());

    let folder = FootprintFolder::new(["A.kicad_mod"]);
    let refused = folder.put_text(&by_name.text, false);
    assert_eq!(refused, Err(LibraryError::Exists("A".into())));
    let change = folder.put_text(&by_name.text, true).unwrap();
    assert_eq!(
        change.files,
        [("A.kicad_mod".to_owned(), Some(by_name.text))]
    );
}

/// KT-TABLE-6.8
#[test]
fn a_design_read_once_gives_the_same_parts() {
    let text = std::fs::read_to_string("docs/samples/sensor-module.kicad_pcb").unwrap();
    let design = read_board("", &text).unwrap().board.unwrap();
    let parts = BoardParts::new(&text).unwrap();
    assert!(design.components.len() > 3);
    for component in &design.components {
        let pick = Pick::Reference(&component.designator);
        assert_eq!(
            parts.extract(pick, &PLAIN),
            extract_footprint(&text, pick, &PLAIN)
        );
    }
    let text = sheet(
        &(kept("Lib:R", "R", "IN") + &kept("Lib:C", "C", "A")),
        &(placed("Lib:R", "R1", "") + &placed("Lib:C", "C1", "")),
    );
    let parts = SheetParts::new(&text).unwrap();
    for pick in [Pick::Reference("R1"), Pick::Name("C"), Pick::Name("X")] {
        assert_eq!(
            parts.extract(pick, &PLAIN),
            extract_symbol(&text, pick, &PLAIN)
        );
    }
    assert!(BoardParts::new(&text).is_err());
}

/// KT-TABLE-6.9
#[test]
fn an_extracted_item_names_the_program_that_took_it() {
    let options = ExtractOptions {
        generator: Some("part server"),
        ..PLAIN
    };
    let text = board(20_241_229, r#"(footprint "Lib:A" (layer "F.Cu") (at 5 5))"#);
    let taken = extract_footprint(&text, Pick::Name("A"), &options).unwrap();
    assert_has(&taken.text, &[r#"(generator "part server")"#]);
    let text = sheet(&kept("Lib:R", "R", "IN"), "");
    let taken = extract_symbol(&text, Pick::Name("R"), &options).unwrap();
    assert_has(&taken.text, &[r#"(generator "part server")"#]);
}

/// The longest line of a drawing: its two ends, mm.
fn bar<'a>(shapes: impl Iterator<Item = &'a Shape>, about: f64) -> [[f64; 2]; 2] {
    let mm = |p: ecad_model::geometry::Point| [p.x as f64 / 1e6, p.y as f64 / 1e6];
    let mut lines = shapes.filter_map(|s| match s {
        Shape::Line { start, end } => Some([mm(*start), mm(*end)]),
        _ => None,
    });
    let long = |l: &[[f64; 2]; 2]| (l[0][0] - l[1][0]).hypot(l[0][1] - l[1][1]);
    let mut found = lines.find(|l| (long(l) - about).abs() < 1e-4).unwrap();
    found.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    found
}

/// KT-TABLE-6.10
#[test]
fn a_dimension_of_a_turned_part_keeps_its_value() {
    for (orientation, height) in [(0, 5), (0, -5), (1, 5), (1, -5)] {
        for side in ["F", "B"] {
            let text = board(
                20_241_229,
                &format!(
                    r#"(footprint "Lib:A" (layer "{side}.Cu") (at 20 20 37)
                     (dimension (type orthogonal) (layer "{side}.Fab")
                       (pts (xy 20 20) (xy 23 23)) (height {height}) (orientation {orientation})
                       (style (thickness 0.1) (arrow_length 0.5) (extension_height 0.2) (extension_offset 0))))"#
                ),
            );
            let taken = extract_footprint(&text, Pick::Name("A"), &PLAIN).unwrap();
            let codes: Vec<_> = taken.diagnostics.iter().map(|d| d.code.as_str()).collect();
            assert_eq!(codes, ["kicad.lib.dimension-changed"]);
            let footprint = read_footprint("A.kicad_mod", &taken.text).unwrap();
            let shapes = &footprint.footprints[0].graphics;
            let now = bar(shapes.iter().map(|g| &g.shape), 3.0);
            // Where the board has the bar, seen from the part. A part at the bottom is turned over.
            let design = read_board("b.kicad_pcb", &text).unwrap().board.unwrap();
            let (sin, cos) = (-37.0_f64).to_radians().sin_cos();
            let mut was = bar(design.graphics.iter().map(|g| &g.shape), 3.0).map(|[x, y]| {
                let (x, y) = (x - 20.0, y + 20.0);
                let turned = [x * cos - y * sin, x * sin + y * cos];
                [turned[0], if side == "B" { -turned[1] } else { turned[1] }]
            });
            was.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
            for (a, b) in now.iter().flatten().zip(was.iter().flatten()) {
                assert!(
                    (a - b).abs() < 1e-4,
                    "{side} {orientation} {height}: {now:?} {was:?}"
                );
            }
        }
    }
}
