//! Library symbols whose change was lost, put in the wrong place or taken twice.

use ecad_model::geometry::{Color, Contour, Fill, Point, Polygon, Shape, Stroke, Text, mm};
use ecad_model::schematic::{Field, Pin, SchGraphic, SchSymbol};
use kicad_tools::library::{LibraryError, put_symbol, symbol_names, update_symbol};
use kicad_tools::read_symbol_library;
use kicad_tools::write::{SYMBOL_VERSION, symbol};

const EFFECTS: &str = "(effects (font (size 1.27 1.27)))";

fn library(version: &str, body: &str) -> String {
    format!(
        "(kicad_symbol_lib {version} (generator \"x\")
\t(symbol \"A\"
\t\t(property \"Reference\" \"U\" (at 0 0 0) {EFFECTS})
\t\t(property \"Value\" \"A\" (at 0 0 0) {EFFECTS})
{body}
\t)
)
"
    )
}

fn new_library(body: &str) -> String {
    library("(version 20241209)", body)
}

fn pin(number: &str, name: &str, x: f64, more: &str) -> String {
    format!(
        "(pin input line (at {x} 0 0) (length 2.54) (name \"{name}\" {EFFECTS}) (number \"{number}\" {EFFECTS}){more})"
    )
}

fn read(text: &str, name: &str) -> SchSymbol {
    let d = read_symbol_library("l.kicad_sym", text).unwrap_or_else(|e| panic!("{e}: {text}"));
    let mut symbols = d.symbols.into_iter();
    symbols
        .find(|s| s.lib_id == name)
        .unwrap_or_else(|| panic!("no {name} in {text}"))
}

fn a(text: &str) -> SchSymbol {
    read(text, "A")
}

/// The part of `text` about the pin called `name`.
fn of_pin<'t>(text: &'t str, name: &str) -> &'t str {
    let start = text.find(&format!("(name \"{name}\"")).unwrap();
    let rest = &text[start..];
    &rest[..rest.find("(pin ").unwrap_or(rest.len())]
}

#[test]
fn pins_that_exchange_their_numbers_keep_their_functions() {
    let text = new_library(&format!(
        "(symbol \"A_1_1\"\n{}\n{}\n{})",
        pin("1", "SDA", 0.0, " (alternate \"UART_TX\" output line)"),
        pin("2", "SCL", 5.0, " (alternate \"UART_RX\" input line)"),
        pin("3", "EN", 9.0, ""),
    ));
    let mut s = a(&text);
    s.pins[0].number = "2".into();
    s.pins[1].number = "1".into();
    let check = |new: &str| {
        assert_eq!(a(new).pins, s.pins);
        let (sda, scl) = (of_pin(new, "SDA"), of_pin(new, "SCL"));
        assert!(sda.contains("UART_TX") && !sda.contains("UART_RX"), "{new}");
        assert!(scl.contains("UART_RX") && !scl.contains("UART_TX"), "{new}");
    };
    check(&update_symbol(&text, "A", &s).unwrap().text);
    let w = put_symbol(Some(&text), &s, true).unwrap();
    assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
    check(&w.text);

    // A pin without other functions takes none from the one whose number it gets.
    let mut s = a(&text);
    s.pins[0].number = "3".into();
    s.pins[2].number = "1".into();
    for new in [
        update_symbol(&text, "A", &s).unwrap().text,
        put_symbol(Some(&text), &s, true).unwrap().text,
    ] {
        assert!(of_pin(&new, "SDA").contains("UART_TX"), "{new}");
        assert!(!of_pin(&new, "EN").contains("alternate"), "{new}");
    }

    // One that only moves is still itself, and one with another name too.
    let mut s = a(&text);
    s.pins[0].position.x = mm(20.0);
    s.pins[1].name = "CLK".into();
    for new in [
        update_symbol(&text, "A", &s).unwrap().text,
        put_symbol(Some(&text), &s, true).unwrap().text,
    ] {
        assert!(of_pin(&new, "SDA").contains("UART_TX"), "{new}");
        assert!(of_pin(&new, "CLK").contains("UART_RX"), "{new}");
    }
}

#[test]
fn stacked_pins_all_keep_their_functions() {
    let text = new_library(&format!(
        "(symbol \"A_1_1\"\n{})",
        pin("[1,2,3]", "GND", 0.0, " (alternate \"X\" output line)")
    ));
    let s = a(&text);
    assert_eq!(s.pins.len(), 3);
    let w = put_symbol(Some(&text), &s, true).unwrap();
    assert_eq!(w.text.matches("(alternate \"X\"").count(), 3, "{}", w.text);
    assert!(w.diagnostics.is_empty(), "{:?}", w.diagnostics);
}

#[test]
fn a_library_without_a_version_has_the_newest_rules() {
    let body = format!("(symbol \"A_1_1\" {})", pin("1", "X", 0.0, ""));
    for version in ["", "(version x)"] {
        let text = library(version, &body);
        let mut s = a(&text);
        s.pins[0].name = String::new();
        let new = update_symbol(&text, "A", &s).unwrap().text;
        assert_eq!(a(&new).pins[0].name, "");
    }
}

#[test]
fn new_fields_have_ids_of_their_own() {
    let field = |name: &str, id: u32| {
        format!("(property \"{name}\" \"\" (id {id}) (at 0 0 0) (effects (font (size 1 1))))")
    };
    let fields: Vec<String> = ["Reference", "Value", "Footprint", "Datasheet"]
        .into_iter()
        .zip(0..)
        .map(|(name, id)| field(name, id))
        .collect();
    let text = format!(
        "(kicad_symbol_lib (version 20211014) (generator x)\n(symbol \"A\"\n{}\n(symbol \"A_1_1\")\n))\n",
        fields.join("\n")
    );
    for count in [2, 3] {
        let mut s = a(&text);
        for name in ["MPN", "Maker", "Rating"].into_iter().take(count) {
            s.properties.insert(name.into(), "x".into());
        }
        let new = update_symbol(&text, "A", &s).unwrap().text;
        for id in 0..4 + count {
            assert_eq!(new.matches(&format!("(id {id})")).count(), 1, "{id} {new}");
        }
    }
}

/// A change to a symbol, and a check of the result.
type Case = (&'static str, fn(&mut SchSymbol), fn(&SchSymbol) -> bool);

fn field<'s>(s: &'s SchSymbol, name: &str) -> &'s str {
    let field = s.fields.iter().find(|f| f.name == name);
    field.map_or("", |f| &f.text.text)
}

fn set_field(s: &mut SchSymbol, name: &str, text: &str) {
    let mut fields = s.fields.iter_mut();
    fields.find(|f| f.name == name).unwrap().text.text = text.into();
}

#[test]
fn a_change_made_in_one_place_holds_in_all() {
    let property = |name: &str, value: &str| {
        format!("\t\t(property \"{name}\" \"{value}\" (at 0 0 0) {EFFECTS})\n")
    };
    let text = new_library(&format!(
        "{}{}{}{}\t\t(symbol \"A_1_1\" {})",
        property("Footprint", "L:F"),
        property("Datasheet", "d.pdf"),
        property("Description", "old"),
        property("MPN", "m"),
        pin("1", "a", 0.0, "")
    ));
    let cases: [Case; 14] = [
        (
            "cleared description",
            |s| drop(s.properties.insert("Description".into(), String::new())),
            |s| s.properties["Description"].is_empty() && !s.properties.contains_key("description"),
        ),
        (
            "removed description",
            |s| drop(s.properties.remove("description")),
            |s| s.properties["Description"].is_empty(),
        ),
        (
            "description by its own name",
            |s| drop(s.properties.insert("Description".into(), "new".into())),
            |s| s.properties["description"] == "new" && field(s, "Description") == "new",
        ),
        (
            "description by the model's key",
            |s| drop(s.properties.insert("description".into(), "new".into())),
            |s| s.properties["Description"] == "new",
        ),
        (
            "text of the description",
            |s| set_field(s, "Description", "new"),
            |s| s.properties["description"] == "new",
        ),
        (
            "data sheet",
            |s| drop(s.properties.insert("Datasheet".into(), "e.pdf".into())),
            |s| s.properties["datasheet"] == "e.pdf",
        ),
        (
            "removed property",
            |s| drop(s.properties.remove("MPN")),
            |s| !s.properties.contains_key("MPN") && !s.fields.iter().any(|f| f.name == "MPN"),
        ),
        (
            "property",
            |s| drop(s.properties.insert("MPN".into(), "new".into())),
            |s| field(s, "MPN") == "new",
        ),
        (
            "text of a field",
            |s| set_field(s, "MPN", "new"),
            |s| s.properties["MPN"] == "new",
        ),
        (
            "value as a property",
            |s| drop(s.properties.insert("Value".into(), "new".into())),
            |s| s.value == "new",
        ),
        (
            "value as a text",
            |s| set_field(s, "Value", "new"),
            |s| s.value == "new",
        ),
        ("value", |s| s.value = "new".into(), |s| s.value == "new"),
        (
            "footprint as a property",
            |s| drop(s.properties.insert("Footprint".into(), String::new())),
            |s| s.footprint.is_none(),
        ),
        (
            "designator as a text",
            |s| set_field(s, "Reference", "Q"),
            |s| s.designator == "Q",
        ),
    ];
    for (what, change, holds) in cases {
        let mut s = a(&text);
        change(&mut s);
        let new = update_symbol(&text, "A", &s)
            .unwrap_or_else(|e| panic!("{what}: {e}"))
            .text;
        assert!(holds(&a(&new)), "{what}: {new}");
        assert_eq!(
            new.lines().count(),
            if what == "removed property" { 10 } else { 11 }
        );
    }
}

#[test]
fn a_change_without_a_form_is_an_error() {
    let text = new_library(&format!("(symbol \"A_1_1\" {})", pin("1", "a", 0.0, "")));
    let changes: [fn(&mut SchSymbol); 6] = [
        |s| s.pins[0].color = Some(Color::rgb(1, 2, 3)),
        |s| s.pins[0].decoration_width = Some(5),
        |s| s.pins[0].direction = f64::NAN,
        |s| s.fields[0].text.rotation = f64::INFINITY,
        |s| s.do_not_populate = true,
        |s| s.position = Point::new(100, 0),
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut s = a(&text);
        change(&mut s);
        // Beside a change that has one.
        s.pins[0].name = "b".into();
        let result = update_symbol(&text, "A", &s);
        assert!(
            matches!(result, Err(LibraryError::Unsupported(_))),
            "{i} {result:?}"
        );
        if i < 4 {
            let lost = symbol(&s, SYMBOL_VERSION).diagnostics;
            assert_eq!(lost.len(), 1, "{i} {lost:?}");
        }
    }
}

#[test]
fn a_symbol_has_no_number_that_is_not_finite() {
    let mut s = a(&new_library(&format!(
        "(symbol \"A_1_1\" (text \"T\" (at 0 0 0) {EFFECTS}) {})",
        pin("1", "a", 0.0, "")
    )));
    s.pins[0].direction = f64::NAN;
    for f in &mut s.fields {
        f.text.rotation = f64::NEG_INFINITY;
    }
    s.graphics.push(SchGraphic {
        shape: Shape::Arc {
            center: Point::ZERO,
            radius: mm(1.0),
            start_angle: f64::NAN,
            sweep: 90.0,
        },
        stroke: Stroke::default(),
        fill: Fill::None,
    });
    let w = symbol(&s, SYMBOL_VERSION);
    assert!(
        !w.text.contains("NaN") && !w.text.contains("inf"),
        "{}",
        w.text
    );
    assert_eq!(
        w.diagnostics.len(),
        2 + s.fields.len(),
        "{:?}",
        w.diagnostics
    );
}

#[test]
fn new_pins_of_a_unit_share_its_body() {
    let units = "(symbol \"A_0_1\" (rectangle (start -1 1) (end 1 -1) (stroke (width 0) (type default)) (fill (type none)))) (symbol \"A_2_0\" (text \"t\" (at 0 0 0)))";
    for (text, end) in [
        (new_library(units), "\n"),
        (new_library(units).replace('\n', "\r\n"), "\r\n"),
    ] {
        let mut s = a(&text);
        assert_eq!(s.other_units.len(), 1);
        let new_pins = |numbers: [&str; 2]| -> Vec<Pin> {
            let [one, two] = numbers;
            let body = format!(
                "(symbol \"A_1_1\" {} {})",
                pin(one, "a", 0.0, ""),
                pin(two, "b", 5.0, "")
            );
            a(&new_library(&body)).pins
        };
        s.pins = new_pins(["1", "2"]);
        s.other_units[0].pins = new_pins(["3", "4"]);
        let new = update_symbol(&text, "A", &s).unwrap().text;
        for unit in ["\"A_1_1\"", "\"A_2_1\""] {
            assert_eq!(new.matches(unit).count(), 1, "{new}");
        }
        assert_eq!(a(&new).pins, s.pins);
        assert_eq!(a(&new).other_units[0].pins, s.other_units[0].pins);
        assert_eq!(
            new.matches('\n').count(),
            new.matches(end).count(),
            "{new:?}"
        );
    }
}

#[test]
fn a_new_field_keeps_the_line_ends() {
    let text = new_library(&format!(
        "\t\t(symbol \"A_1_1\"\n{})",
        pin("1", "a", 0.0, "")
    ))
    .replace('\n', "\r\n");
    let mut s = a(&text);
    s.properties.insert("MPN".into(), "x".into());
    let mut second = s.pins[0].clone();
    second.number = "2".into();
    s.pins.push(second);
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert_eq!(
        new.matches('\n').count(),
        new.matches("\r\n").count(),
        "{new:?}"
    );
}

#[test]
fn a_pin_text_of_size_zero_stays() {
    let zero = pin("1", "a", 0.0, "").replace("1.27 1.27", "0 0");
    let text = new_library(&format!(
        "(symbol \"A_1_1\" {zero} {})",
        pin("2", "b", 5.0, "")
    ));
    let mut s = a(&text);
    assert_eq!((s.pins[0].name_size, s.pins[0].number_size), (0, 0));
    let new = put_symbol(Some(&text), &s, true).unwrap().text;
    assert_eq!(a(&new).pins, s.pins);
    s.pins[0].position.x = mm(1.0);
    s.pins[0].name_size = mm(1.0);
    s.pins[1].name_size = 0;
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert_eq!(a(&new).pins, s.pins);
    // Moved and numbered anew at once.
    s = a(&text);
    s.pins[0].position.x = mm(1.0);
    s.pins[0].number = "7".into();
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert!(a(&new).pins.contains(&s.pins[0]), "{new}");
    // A pin made in code without a size gets the default one.
    s.pins = vec![Pin::default()];
    let new = put_symbol(None, &s, false).unwrap().text;
    assert_eq!(a(&new).pins[0].name_size, 1_270_000);
}

#[test]
fn a_symbol_derived_from_itself_is_renamed() {
    let text = r#"(kicad_symbol_lib (version 20241209) (symbol "LED" (extends "LED") (property "Value" "LED")) (symbol "RED" (extends "LED")))"#;
    let mut s = read(text, "LED");
    s.lib_id = "NEW".into();
    let new = update_symbol(text, "LED", &s).unwrap().text;
    assert_eq!(symbol_names(&new).unwrap(), ["NEW", "RED"]);
    assert_eq!(new.matches("(extends \"NEW\")").count(), 2, "{new}");
}

#[test]
fn renaming_a_symbol_defined_twice_leaves_none_behind() {
    let text = "(kicad_symbol_lib (version 20241209)\n  (symbol \"D\" (property \"Value\" \"a\"))\n  (symbol \"D\" (property \"Value\" \"b\"))\n  (symbol \"E\"))";
    let mut s = read(text, "D");
    assert_eq!(s.value, "b");
    s.lib_id = "F".into();
    let new = update_symbol(text, "D", &s).unwrap().text;
    assert_eq!(symbol_names(&new).unwrap(), ["F", "E"]);
    assert_eq!(read(&new, "F").value, "b");
}

#[test]
fn a_full_turn_is_a_circle() {
    for (version, most) in [(20_220_914, 180.0), (SYMBOL_VERSION, 359.0)] {
        for sweep in [360.0, -360.0, 359.5, 400.0] {
            let mut s = a(&new_library(""));
            s.graphics = vec![SchGraphic {
                shape: Shape::Arc {
                    center: Point::ZERO,
                    radius: mm(1.0),
                    start_angle: 0.0,
                    sweep,
                },
                stroke: Stroke::default(),
                fill: Fill::None,
            }];
            let entry = symbol(&s, version).text;
            let back = a(&format!("(kicad_symbol_lib (version {version})\n{entry})"));
            let round: f64 = back
                .graphics
                .iter()
                .map(|g| match g.shape {
                    Shape::Circle { radius, .. } => {
                        assert_eq!(radius, mm(1.0));
                        360.0
                    }
                    Shape::Arc { sweep, .. } => {
                        assert!(sweep.abs() <= most, "{sweep}");
                        sweep.abs()
                    }
                    _ => 0.0,
                })
                .sum();
            assert!(
                (round - sweep.abs().min(360.0)).abs() < 0.01,
                "{version} {sweep}: {round}"
            );
        }
    }
}

#[test]
fn lower_case_fields_that_go_are_reported() {
    let mut s = a(&new_library(""));
    for (key, value) in [
        ("Description", "a"),
        ("description", "b"),
        ("Datasheet", "a.pdf"),
        ("datasheet", "b.pdf"),
        ("value", "v"),
    ] {
        s.properties.insert(key.into(), value.into());
    }
    let lost = put_symbol(None, &s, false).unwrap().diagnostics;
    for key in ["\"description\"", "\"datasheet\"", "\"value\""] {
        assert_eq!(
            lost.iter().filter(|l| l.message.contains(key)).count(),
            1,
            "{lost:?}"
        );
    }
    assert_eq!(lost.len(), 3, "{lost:?}");
    s.properties.insert("description".into(), "a".into());
    s.properties.remove("datasheet");
    s.properties.remove("value");
    let lost = put_symbol(None, &s, false).unwrap().diagnostics;
    assert!(lost.is_empty(), "{lost:?}");
}

#[test]
fn old_libraries_get_old_overbars() {
    let body = format!("(symbol \"A_1_1\" {})", pin("1", "CS", 0.0, ""));
    let text = library("(version 20201005)", &body);
    for (name, stored) in [
        ("~{CS}", "~CS~"),
        ("WR/~{RD}", "WR/~RD~"),
        ("~{A}/~{B}", "~A~/~B~"),
        ("plain", "plain"),
    ] {
        let mut s = a(&text);
        s.pins[0].name = name.into();
        s.value = name.into();
        for new in [
            update_symbol(&text, "A", &s).unwrap().text,
            put_symbol(Some(&text), &s, true).unwrap().text,
        ] {
            assert!(new.contains(&format!("(name \"{stored}\"")), "{new}");
            assert!(
                new.contains(&format!("(property \"Value\" \"{stored}\"")),
                "{new}"
            );
        }
        // The next version has the new notation.
        let later = text.replace("20201005", "20210606");
        let new = update_symbol(&later, "A", &s).unwrap().text;
        assert!(new.contains(&format!("(name \"{name}\"")), "{new}");
    }
    let mut s = a(&text);
    s.pins[0].name = "~{A B}".into();
    let w = put_symbol(Some(&text), &s, true).unwrap();
    assert_eq!(w.diagnostics.len(), 1, "{:?}", w.diagnostics);
}

#[test]
fn a_field_given_as_a_text_is_added() {
    let text = new_library("");
    let mut s = a(&text);
    for name in ["Description", "Maker"] {
        s.fields.push(Field {
            name: name.into(),
            text: Text {
                text: "x".into(),
                position: Point::new(mm(1.0), 0),
                ..s.fields[0].text.clone()
            },
            ..s.fields[0].clone()
        });
    }
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert_eq!(a(&new).properties["Description"], "x");
    assert_eq!(a(&new).properties["Maker"], "x");
}

/// One of every shape a user can draw, away from the origin, some of them filled.
fn artwork() -> Vec<SchGraphic> {
    let at = Point::from_mm;
    let shape = |shape, fill| SchGraphic {
        shape,
        fill,
        stroke: Stroke {
            width: mm(0.2),
            ..Stroke::default()
        },
    };
    let triangle = [at(10.0, 1.0), at(12.0, 1.0), at(11.0, 3.0)];
    vec![
        shape(
            Shape::Rect {
                min: at(5.0, 5.0),
                max: at(9.0, 8.0),
                corner_radius: 0,
            },
            Fill::Background,
        ),
        shape(
            Shape::Rect {
                min: at(-9.0, 5.0),
                max: at(-5.0, 8.0),
                corner_radius: mm(0.5),
            },
            Fill::Outline,
        ),
        shape(
            Shape::Circle {
                center: at(-4.0, -7.0),
                radius: mm(1.0),
            },
            Fill::Outline,
        ),
        shape(
            Shape::Polygon(Polygon::simple(Contour::from_points(&triangle))),
            Fill::Outline,
        ),
        shape(
            Shape::Polyline {
                points: vec![at(3.0, 3.0), at(4.0, 5.0), at(5.0, 3.0)],
            },
            Fill::None,
        ),
        shape(
            Shape::Arc {
                center: at(2.0, -6.0),
                radius: mm(2.0),
                start_angle: 10.0,
                sweep: 200.0,
            },
            Fill::None,
        ),
    ]
}

/// KT-WSYM-5.4: drawings are added, changed and removed, and the rest keeps its bytes.
#[test]
fn drawings_change_in_place() {
    let rect = "(rectangle (start -2 3) (end 2.0 -3) (stroke (width 0.254) (type default)) (fill (type background)) (uuid \"kept\"))";
    let pin = pin("1", "a", 0.0, " (alternate \"x\" input line)");
    let hidden = "(circle private (center 0 0) (radius 1) (stroke (width 0) (type default)) (fill (type none)))";
    for version in ["(version 20241209)", "(version 20251024)"] {
        let text = library(
            version,
            &format!("\t\t(symbol \"A_1_1\"\n\t\t\t{hidden}\n\t\t\t{rect}\n\t\t\t{pin}\n\t\t)"),
        );
        let before = a(&text);
        assert_eq!(before.graphics.len(), 1);
        let mut s = before.clone();
        s.graphics.extend(artwork());
        let drawn = update_symbol(&text, "A", &s).unwrap().text;
        for kept in [rect, &pin, hidden] {
            assert!(drawn.contains(kept), "{drawn}");
        }
        let read = a(&drawn);
        assert_eq!(read.graphics.len(), 7, "{drawn}");
        let fills: Vec<Fill> = read.graphics.iter().map(|g| g.fill).collect();
        let (none, full, back) = (Fill::None, Fill::Outline, Fill::Background);
        assert_eq!(fills, [back, back, full, full, full, none, none]);
        assert_eq!(read.graphics[1], s.graphics[1]);
        // The new ones lie over the body and before the pins.
        assert!(drawn.find("(start 5 5)") > drawn.find("(uuid \"kept\")"));
        assert!(drawn.find("(start 5 5)") < drawn.find("(pin input"));

        // Another shape in the place of one, and all others gone.
        let mut s = read;
        s.graphics.truncate(4);
        s.graphics.remove(1);
        s.graphics[2].fill = Fill::None;
        if let Shape::Circle { center, .. } = &mut s.graphics[2].shape {
            *center = Point::from_mm(20.0, 0.0);
        }
        let changed = update_symbol(&drawn, "A", &s).unwrap().text;
        assert_eq!(a(&changed).graphics, s.graphics, "{changed}");
        assert!(changed.contains("(uuid \"kept\")"));

        // Nothing is left of the drawings when all go.
        s.graphics = before.graphics;
        assert_eq!(update_symbol(&changed, "A", &s).unwrap().text, text);
        s.graphics.clear();
        let bare = update_symbol(&text, "A", &s).unwrap().text;
        assert_eq!(a(&bare).graphics, []);
        assert!(bare.contains(hidden) && bare.contains(&pin), "{bare}");
        // And one can be drawn there again.
        s.graphics = artwork().split_off(2);
        let again = update_symbol(&bare, "A", &s).unwrap().text;
        assert_eq!(a(&again).graphics.len(), 4, "{again}");
        assert!(again.contains(&pin), "{again}");
    }
}

/// KT-WSYM-5.4: a unit that has no items in the file gets a place for its drawings and pins.
#[test]
fn a_unit_without_a_body_gets_its_drawings() {
    let text = new_library("");
    let mut s = a(&text);
    s.graphics = artwork();
    s.pins = a(&new_library(&format!(
        "(symbol \"A_1_1\" {})",
        pin("1", "a", 0.0, "")
    )))
    .pins;
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert_eq!(new.matches("\"A_1_1\"").count(), 1, "{new}");
    assert_eq!(a(&new).graphics.len(), 6, "{new}");
    assert_eq!(a(&new).pins, s.pins, "{new}");
}

/// KT-WSYM-5.5: a drawing of all units goes or changes in all of them, and one of a unit in that unit.
#[test]
fn drawings_belong_to_their_units() {
    let line = |x: u32| {
        format!(
            "(polyline (pts (xy {x} 0) (xy {x} 5)) (stroke (width 0.1) (type default)) (fill (type none)))"
        )
    };
    let text = new_library(&format!(
        "\t\t(symbol \"A_0_1\"\n\t\t\t{}\n\t\t)\n\t\t(symbol \"A_1_1\"\n\t\t\t{}\n\t\t)\n\t\t(symbol \"A_2_1\"\n\t\t\t{}\n\t\t)",
        line(1),
        line(2),
        line(3)
    ));
    let before = a(&text);
    assert_eq!(before.graphics.len(), 2);
    let mut s = before.clone();
    s.graphics.remove(0);
    let error = update_symbol(&text, "A", &s).unwrap_err().to_string();
    assert!(error.contains("several units share"), "{error}");
    s.other_units[0].graphics.remove(0);
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert!(
        !new.contains("(xy 1 0)") && new.contains("(xy 2 0)"),
        "{new}"
    );

    let mut s = before.clone();
    s.other_units[0].graphics.extend(artwork());
    let new = update_symbol(&text, "A", &s).unwrap().text;
    assert_eq!(a(&new).graphics, before.graphics);
    assert_eq!(a(&new).other_units[0].graphics.len(), 8, "{new}");
}
