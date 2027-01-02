//! Electrical properties in schematics and symbol libraries (KT-EM-1 to KT-EM-3). `tests/fixtures/electrical` holds an
//! invented design that KiCad 11.0.0-rc1 saved.
#![cfg(feature = "edit")]

mod scratch;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use ecad_model::electrical::{
    Annotations, Band, Confidence, FaultKind, Level, Meta, Origin, Property, Role, Source,
    SourceKind, Target, Value, resolve,
};
use ecad_model::schematic::{CustomProperties, LabelKind, NetLabel, Pin, SchSymbol};
use ecad_model::{Design, Schematic};

use kicad_tools::edit::{
    EditError, ElectricalChange, ElectricalConflict, Keep, PropertyOwner, change_electrical,
    change_electrical_in_file, change_electrical_of,
};
use kicad_tools::library::{ExtractOptions, Pick, extract_symbol, put_symbol, update_symbol};
use kicad_tools::{read_schematic_with, read_symbol_library};

const MAIN: &str = include_str!("fixtures/electrical/main.kicad_sch");
const CHANNEL: &str = include_str!("fixtures/electrical/channel.kicad_sch");
const LIBRARY: &str = include_str!("fixtures/electrical/demo.kicad_sym");
/// The id of unit 1 of U1.
const U1A: &str = "00000000-0000-4000-8000-000000000301";
const U1B: &str = "00000000-0000-4000-8000-000000000302";
const U1C: &str = "00000000-0000-4000-8000-000000000303";
const SHEET_PIN: &str = "00000000-0000-4000-8000-000000000411";
const LABEL: &str = "00000000-0000-4000-8000-000000000101";
const DIRECTIVE: &str = "00000000-0000-4000-8000-000000000102";
/// The label whose properties are wrong on purpose.
const BAD: &str = "00000000-0000-4000-8000-000000000105";

fn sheet(text: &str) -> Design {
    read_schematic_with("main.kicad_sch", text, |name| {
        (name == "channel.kicad_sch").then(|| CHANNEL.to_owned())
    })
    .unwrap()
}

fn schematic(design: &Design) -> &Schematic {
    design.schematic.as_ref().unwrap()
}

fn symbol<'d>(design: &'d Design, uid: &str) -> &'d SchSymbol {
    let sheets = schematic(design).sheets.iter();
    let mut all = sheets.flat_map(|s| &s.symbols);
    all.find(|s| s.uid.as_deref() == Some(uid)).unwrap()
}

fn pin<'s>(symbol: &'s SchSymbol, number: &str) -> &'s Pin {
    symbol.pins.iter().find(|p| p.number == number).unwrap()
}

fn label<'d>(design: &'d Design, uid: &str) -> &'d NetLabel {
    let sheets = schematic(design).sheets.iter();
    let mut all = sheets.flat_map(|s| &s.labels);
    all.find(|l| l.uid.as_deref() == Some(uid)).unwrap()
}

fn sides(pin: &Pin) -> CustomProperties {
    pin.custom.as_deref().cloned().unwrap_or_default()
}

fn on_pin(symbol: &str, pin: &str) -> PropertyOwner {
    PropertyOwner::Pin {
        symbol: symbol.into(),
        pin: pin.into(),
    }
}

fn library_pin(symbol: &str, pin: &str) -> PropertyOwner {
    PropertyOwner::LibraryPin {
        symbol: symbol.into(),
        pin: pin.into(),
    }
}

fn on_label(id: &str) -> PropertyOwner {
    PropertyOwner::Label { id: id.into() }
}

fn on_symbol(symbol: &str) -> PropertyOwner {
    PropertyOwner::Symbol {
        symbol: symbol.into(),
    }
}

fn set(owner: PropertyOwner, property: Property, value: Value) -> ElectricalChange {
    ElectricalChange {
        value: Some(value),
        ..reset(owner, property)
    }
}

fn reset(owner: PropertyOwner, property: Property) -> ElectricalChange {
    ElectricalChange {
        owner,
        property,
        value: None,
        meta: None,
        was: None,
    }
}

/// The lines of `new` that `old` does not have, and those that are gone.
fn differences<'t>(old: &'t str, new: &'t str) -> (Vec<&'t str>, Vec<&'t str>) {
    let count = |text: &'t str| {
        let mut lines: BTreeMap<&str, i32> = BTreeMap::new();
        for line in text.split_inclusive('\n') {
            *lines.entry(line).or_default() += 1;
        }
        lines
    };
    let (a, b) = (count(old), count(new));
    let more = |a: &BTreeMap<&'t str, i32>, b: &BTreeMap<&'t str, i32>| {
        let extra = b
            .iter()
            .filter(|(l, n)| **n > a.get(*l).copied().unwrap_or(0));
        extra.map(|(l, _)| l.trim()).collect()
    };
    (more(&a, &b), more(&b, &a))
}

#[test]
fn library_defaults_and_own_values_are_told_apart() {
    // KT-EM-2.1: KiCad repeats the properties of library pins at the placed pins. They are no values of the part.
    let design = sheet(MAIN);
    let u1 = symbol(&design, U1A);
    let own = &u1.custom.as_ref().unwrap().own;
    assert_eq!(own["em.v1.supply_voltage_v"], "3.3");
    assert_eq!(own["vendor.note"], "part");
    let output = sides(pin(u1, "2"));
    assert!(output.own.is_empty(), "{:?}", output.own);
    assert_eq!(output.library["em.v1.rise_time_s"], "2e-9");
    let input = sides(pin(u1, "1"));
    assert_eq!(input.library["vendor.note"], "kept \"as is\" \\ Ω 漢");
    // The alternate function is another name for the same pin.
    assert_eq!(pin(u1, "1").name, "OE");

    // Each unit has its own pins, and both numbers of a stacked pin have what it states.
    let power = symbol(&design, U1C);
    for number in ["5", "6"] {
        assert_eq!(sides(pin(power, number)).library["em.v1.role"], "\"power\"");
    }
    assert_eq!(pin(power, "7").custom, None);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
}

#[test]
fn a_library_has_the_defaults() {
    let design = read_symbol_library("demo.kicad_sym", LIBRARY).unwrap();
    let buffer = &design.symbols[0];
    assert_eq!(buffer.custom, None);
    let output = sides(pin(buffer, "2"));
    assert!(output.own.is_empty());
    let read = Annotations::read(&output.library);
    assert_eq!(read.faults, []);
    let Value::Spectrum(bands) = &read.values[&Property::Spectrum].value else {
        panic!("no spectrum");
    };
    // KT-EM-1.4: a tone, an interval and a tone inside it, with a stated and with the usual weight.
    let expected = [(20e3, 20e3, 1.0), (10e6, 350e6, 1.0), (80e6, 80e6, 0.25)];
    let found: Vec<_> = bands
        .iter()
        .map(|b| (b.f_min_hz, b.f_max_hz, b.level()))
        .collect();
    assert_eq!(found, expected);
    let rise = read.values[&Property::RiseTimeS].meta.as_ref().unwrap();
    assert_eq!(rise.source_kind, Some(SourceKind::Datasheet));
}

#[test]
fn labels_directives_and_sheet_pins_have_ids_and_properties() {
    let design = sheet(MAIN);
    let clock = label(&design, LABEL);
    assert_eq!(clock.kind, LabelKind::Local);
    assert_eq!(clock.custom["em.v1.allowable_noise_v"], "0.2");
    let directive = label(&design, DIRECTIVE);
    assert_eq!(directive.kind, LabelKind::Directive);
    assert_eq!(directive.parameters["Netclass"], "HighSpeed");
    assert_eq!(directive.custom["em.v1.target_impedance_ohm"], "50");
    let pins = &schematic(&design).sheets[0].sheet_symbols[0].pins;
    assert_eq!(pins[0].uid.as_deref(), Some(SHEET_PIN));

    // KT-EM-1.5, KT-EM-3.1: zero is a value, and the rest is told and kept.
    let bad = Annotations::read(&label(&design, BAD).custom);
    let zero = &bad.values[&Property::Aggressiveness].value;
    assert_eq!(zero.number(), Some(0.0));
    let kinds: BTreeSet<_> = bad.faults.iter().map(|f| f.kind).collect();
    let expected = [
        FaultKind::Invalid,
        FaultKind::UnknownVersion,
        FaultKind::OrphanMeta,
    ];
    assert_eq!(kinds, BTreeSet::from(expected));
}

#[test]
fn a_sheet_that_is_used_twice_has_one_set_of_values() {
    let design = sheet(MAIN);
    let buffer = symbol(&design, "00000000-0000-4000-8000-000000000305");
    let names: Vec<&str> = buffer
        .instance_designators
        .values()
        .map(String::as_str)
        .collect();
    assert_eq!(names, ["U2", "U3"]);
    assert_eq!(
        sides(pin(buffer, "1")).library["em.v1.role"],
        "\"receiver\""
    );

    let change = set(
        on_pin("U3", "2"),
        Property::VoltageSwingV,
        Value::Number(1.8),
    );
    let result = change_electrical(CHANNEL, &[change]).unwrap();
    assert_eq!(result.changed, [0]);
    let shared = |d: &&ecad_model::Diagnostic| d.code == "kicad.edit.shared-part";
    let told = result.diagnostics.iter().find(shared).unwrap();
    assert_eq!(told.items, ["U2", "U3"]);
}

#[test]
fn electrical_edits_follow_the_design_that_names_the_part() {
    // KT-EDIT-6.3, 6.9. The project that saved the sheet last has R1 and R2 reversed.
    let text = r#"(kicad_sch (version 20261130) (uuid "sheet")
        (lib_symbols (symbol "demo:R" (symbol "R_1_1" (pin passive line (number "1")))))
        (symbol (lib_id "demo:R") (uuid "a") (property "Reference" "R1") (pin "1")
            (instances
                (project "old" (path "/root-1/s" (reference "R1") (unit 1)))
                (project "new" (path "/root-2/s" (reference "R2") (unit 1)))))
        (symbol (lib_id "demo:R") (uuid "b") (property "Reference" "R2") (pin "1")
            (instances
                (project "old" (path "/root-1/s" (reference "R2") (unit 1)))
                (project "new" (path "/root-2/s" (reference "R1") (unit 1)))))
    )"#;
    let load = Property::LoadImpedanceOhm;
    let changes = |name: &str| {
        [
            set(on_symbol(name), Property::VoltageSwingV, Value::Number(2.5)),
            set(on_pin(name, "1"), load, Value::Number(75.0)),
        ]
    };
    let by_id = |id| change_electrical(text, &changes(id)).unwrap().text;
    let named = changes("R1");
    let unscoped = change_electrical(text, &named).unwrap();
    assert_eq!(unscoped.text, by_id("a"));
    let copied = change_electrical_of(text, &named, &["unknown".into()]).unwrap();
    assert_eq!(copied, unscoped);

    let designs = ["root-2".to_owned()];
    let result = change_electrical_of(text, &named, &designs).unwrap();
    assert_eq!(result.changed, [0, 1]);
    assert_eq!(result.text, by_id("b"));
    assert_ne!(result.text, unscoped.text);
    assert_eq!(result.diagnostics[0].items, ["R1"]);

    let default = set(library_pin("demo:R", "1"), load, Value::Number(50.0));
    let mixed = [default, reset(on_symbol("R1"), Property::VoltageSwingV)];
    let updated = change_electrical_of(&result.text, &mixed, &designs).unwrap();
    assert_eq!(updated.changed, [0, 1]);
    assert_eq!(updated.diagnostics[0].items, ["R1"]);
    assert!(!updated.text.contains("em.v1.voltage_swing_v"));
}

#[test]
fn a_pin_with_a_value_of_its_own_gets_a_symbol_of_its_own() {
    // KT-EM-2.1: the form that KiCad 11 writes and reads.
    let change = ElectricalChange {
        meta: Some(Meta {
            source_kind: Some(SourceKind::Measurement),
            confidence: Some(Confidence::Medium),
            ..Meta::default()
        }),
        was: Some("2e-9".into()),
        ..set(on_pin("U1", "2"), Property::RiseTimeS, Value::Number(8e-10))
    };
    let result = change_electrical(MAIN, &[change]).unwrap();
    assert_eq!((&result.changed[..], result.conflicts.len()), (&[0][..], 0));
    let codes: Vec<_> = result.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["kicad.edit.own-symbol"]);

    let design = sheet(&result.text);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let output = sides(pin(symbol(&design, U1A), "2"));
    let evidence = r#"{"source_kind":"measurement","confidence":"medium"}"#;
    let own = [
        ("em.v1.rise_time_s", "8e-10"),
        ("em.v1.rise_time_s__meta", evidence),
    ];
    let own = own.map(|(k, v)| (k.to_owned(), v.to_owned()));
    assert_eq!(output.own, BTreeMap::from(own));
    assert_eq!(output.library["em.v1.rise_time_s"], "2e-9");
    // The other parts of the library symbol stay, and so does the library link.
    let other = symbol(&design, U1B);
    assert!(sides(pin(other, "4")).own.is_empty());
    assert_eq!(symbol(&design, U1A).lib_id, "demo:BUF2");

    // A second value goes to the same copy.
    let change = set(
        on_pin(U1A, "1"),
        Property::AllowableNoiseV,
        Value::Number(0.3),
    );
    let second = change_electrical(&result.text, &[change]).unwrap();
    assert!(second.diagnostics.is_empty(), "{:?}", second.diagnostics);
    assert_eq!(second.text.matches("(lib_name ").count(), 1);
    let (new, gone) = differences(&result.text, &second.text);
    assert_eq!(
        new, [r#"(custom_property "em.v1.allowable_noise_v" "0.3")"#; 2],
        "at the placed pin and in the copy"
    );
    let line = r#"(custom_property "em.v1.allowable_noise_v" "0.4")"#;
    assert_eq!(gone, [line; 2]);

    // Without its own value the library's counts again.
    let back = change_electrical(
        &second.text,
        &[reset(on_pin("U1", "2"), Property::RiseTimeS)],
    );
    let design = sheet(&back.unwrap().text);
    let output = sides(pin(symbol(&design, U1A), "2"));
    assert!(output.own.is_empty(), "{:?}", output.own);
    assert_eq!(output.library["em.v1.rise_time_s"], "2e-9");
}

#[test]
fn an_override_without_evidence_can_restore_the_library_source() {
    let output = |text: &str| sides(pin(symbol(&sheet(text), U1A), "2"));
    let original = output(MAIN);
    let field = Property::RiseTimeS;
    assert!(original.library.contains_key(&field.meta_key()));
    // The evidence alone can distinguish two measurements of the same value.
    for time in [1e-9, 2e-9] {
        let change = set(on_pin(U1A, "2"), field, Value::Number(time));
        let changed = change_electrical(MAIN, &[change]).unwrap();
        let custom = output(&changed.text);
        assert_eq!(custom.library, original.library);
        assert_eq!(
            custom.own,
            BTreeMap::from([(field.key(), Value::Number(time).text())])
        );
        let back = change_electrical(&changed.text, &[reset(on_pin(U1A, "2"), field)]).unwrap();
        assert_eq!(back.changed, [0]);
        assert_eq!(output(&back.text), original);
        assert_eq!(
            back.text.matches("rise_time_s__meta").count(),
            changed.text.matches("rise_time_s__meta").count() + 2
        );
    }
}

#[test]
fn only_what_changes_is_written() {
    // KT-EM-2.4
    let note = Property::AllowableNoiseV;
    let changes = [
        ElectricalChange {
            was: Some("0.2".into()),
            ..set(on_label(LABEL), note, Value::Number(0.15))
        },
        set(
            on_symbol(U1A),
            Property::OperatingMode,
            Value::Text("fast \"A\" \\ Ω".into()),
        ),
        reset(on_label(DIRECTIVE), Property::TargetImpedanceOhm),
    ];
    let result = change_electrical(MAIN, &changes).unwrap();
    assert_eq!(result.changed, [0, 1, 2]);
    let (new, gone) = differences(MAIN, &result.text);
    assert_eq!(
        new,
        [
            r#"(custom_property "em.v1.allowable_noise_v" "0.15")"#,
            r#"(custom_property "em.v1.operating_mode" "\"fast \\\"A\\\" \\\\ Ω\"")"#,
        ]
    );
    assert_eq!(gone.len(), 2, "{gone:?}");
    let design = sheet(&result.text);
    let own = &symbol(&design, U1A).custom.as_ref().unwrap().own;
    let read = Annotations::read(own);
    let mode = &read.values[&Property::OperatingMode].value;
    assert_eq!(*mode, Value::Text("fast \"A\" \\ Ω".into()));
    assert_eq!(own["vendor.note"], "part");

    // The same with the line ends of Windows.
    let windows = MAIN.replace('\n', "\r\n");
    let result = change_electrical(&windows, &changes).unwrap();
    assert!(!result.text.replace("\r\n", "").contains('\n'));

    // A second time there is nothing to do.
    let again = change_electrical(&result.text, &changes).unwrap();
    assert_eq!((again.changed.len(), again.already), (0, vec![0, 1, 2]));
    assert_eq!(again.text, result.text);
}

#[test]
fn reset_removes_shadowed_values_and_evidence_together() {
    let before = r#"(kicad_sch (version 20261130)
  (label "CLK" (uuid "clock")
    (custom_property "em.v1.allowable_noise_v" "0.1")
    (custom_property "em.v1.allowable_noise_v__meta" "{}")
    (custom_property "vendor.other" "untouched")
    (custom_property "em.v1.allowable_noise_v" "0.2")
    (custom_property "em.v1.allowable_noise_v__meta" "{}")))"#;
    let change = ElectricalChange {
        was: Some("0.2".into()),
        ..reset(on_label("clock"), Property::AllowableNoiseV)
    };
    let result = change_electrical(before, &[change]).unwrap();
    assert_eq!(result.changed, [0]);
    assert_eq!(
        result.text,
        r#"(kicad_sch (version 20261130)
  (label "CLK" (uuid "clock")
    (custom_property "vendor.other" "untouched")))"#
    );
}

#[test]
fn every_property_survives_a_round_trip() {
    // KT-EM-1.2, KT-EM-3.3: all kinds of values, on a pin.
    let value = |p: Property| {
        use ecad_model::electrical::{EdgeBasis, ValueKind};
        match p.kind() {
            ValueKind::Spectrum => {
                Value::Spectrum(vec![Band::new(0.0, 0.0), Band::new(1e3, 2.5e9)])
            }
            ValueKind::Rails => {
                Value::Rails([("VDD".to_owned(), 1.8), ("V\"B".to_owned(), -5.0)].into())
            }
            ValueKind::EdgeBasis => Value::EdgeBasis(EdgeBasis::From20To80),
            ValueKind::Role => Value::Role(Role::Bidirectional),
            ValueKind::Text => Value::Text(format!("{p}\nsecond line \\n\t{{slash}} ~")),
            _ => Value::Number(1.0 / 3.0 * 1e-9),
        }
    };
    let changes = Property::ALL.map(|p| set(on_pin("U1", "4"), p, value(p)));
    let result = change_electrical(MAIN, &changes).unwrap();
    assert_eq!(result.changed.len(), changes.len());
    let design = sheet(&result.text);
    let part = symbol(&design, U1B);
    let read = Annotations::read(&sides(pin(part, "4")).own);
    for p in Property::ALL {
        assert_eq!(read.values[&p].value, value(p), "{p}");
    }
}

#[test]
fn the_pin_overrides_the_part_and_the_library() {
    // KT-EM-2.2, property by property.
    let changes = [
        set(on_symbol(U1A), Property::VoltageSwingV, Value::Number(2.5)),
        set(on_pin(U1A, "2"), Property::RiseTimeS, Value::Number(1e-9)),
    ];
    let design = sheet(&change_electrical(MAIN, &changes).unwrap().text);
    let part = symbol(&design, U1A);
    let custom = sides(pin(part, "2"));
    let source = |level, properties| Source {
        origin: Origin {
            level,
            object: String::new(),
            sheet: String::new(),
            uid: None,
            pin: None,
        },
        properties,
    };
    let sources = [
        source(Level::LibraryPin, &custom.library),
        source(Level::Symbol, &part.custom.as_ref().unwrap().own),
        source(Level::Pin, &custom.own),
    ];
    let found = resolve(&sources, Target::Endpoint);
    let level = |p: Property| found.values[&p].origins[0].level;
    assert_eq!(found.number(Property::RiseTimeS), Some(1e-9));
    assert_eq!(level(Property::RiseTimeS), Level::Pin);
    assert_eq!(found.number(Property::VoltageSwingV), Some(2.5));
    assert_eq!(level(Property::VoltageSwingV), Level::Symbol);
    assert_eq!(found.number(Property::FallTimeS), Some(2e-9));
    assert_eq!(level(Property::FallTimeS), Level::LibraryPin);
}

#[test]
fn library_pins_change_with_the_copies_that_kicad_keeps() {
    // KT-EM-2.4: values of single parts stay.
    let own = set(on_pin(U1A, "2"), Property::RiseTimeS, Value::Number(1e-9));
    let text = change_electrical(MAIN, &[own]).unwrap().text;
    let changes = [
        set(
            library_pin("demo:BUF2", "2"),
            Property::RiseTimeS,
            Value::Number(3e-9),
        ),
        set(
            library_pin("demo:BUF2", "4"),
            Property::RiseTimeS,
            Value::Number(3e-9),
        ),
    ];
    let result = change_electrical(&text, &changes).unwrap();
    let kept = &result.diagnostics[0];
    assert_eq!(
        (kept.code.as_str(), &kept.items[..]),
        ("kicad.edit.own-values-stay", &["U1".to_owned()][..])
    );
    let design = sheet(&result.text);
    let first = sides(pin(symbol(&design, U1A), "2"));
    assert_eq!(first.own["em.v1.rise_time_s"], "1e-9");
    assert_eq!(first.library["em.v1.rise_time_s"], "3e-9");
    let second = sides(pin(symbol(&design, U1B), "4"));
    assert_eq!(second.library["em.v1.rise_time_s"], "3e-9");
    assert!(second.own.is_empty(), "{:?}", second.own);

    // In a library there is only the symbol.
    let change = set(
        library_pin("BUF2", "5"),
        Property::SupplyVoltageV,
        Value::Number(5.0),
    );
    let result = change_electrical(LIBRARY, &[change]).unwrap();
    let (new, gone) = differences(LIBRARY, &result.text);
    assert_eq!(new, [r#"(custom_property "em.v1.supply_voltage_v" "5")"#]);
    assert_eq!(
        gone,
        [r#"(custom_property "em.v1.supply_voltage_v" "3.3")"#]
    );
}

#[test]
fn a_new_default_reaches_every_placed_copy_with_its_evidence() {
    let owner = library_pin("demo:BUF2", "7");
    let field = Property::VoltageLowV;
    let change = ElectricalChange {
        meta: Some(Meta {
            source_kind: Some(SourceKind::Datasheet),
            ..Meta::default()
        }),
        ..set(owner.clone(), field, Value::Number(0.0))
    };
    let result = change_electrical(MAIN, &[change]).unwrap();
    // One definition and a placed pin for each of the three units.
    for key in [field.key(), field.meta_key()] {
        assert_eq!(result.text.matches(&format!(r#""{key}""#)).count(), 4);
    }
    let design = sheet(&result.text);
    assert!(design.diagnostics.is_empty(), "{:?}", design.diagnostics);
    let custom = sides(pin(symbol(&design, U1C), "7"));
    assert_eq!(custom.library[&field.key()], "0");
    assert!(custom.own.is_empty());
    let back = change_electrical(&result.text, &[reset(owner, field)]).unwrap();
    assert_eq!(back.text, MAIN);
}

#[test]
fn what_kicad_cannot_keep_is_refused() {
    // KT-EM-3.2: no file that KiCad could not open, and no value in the wrong place.
    let refused = |change: ElectricalChange| match change_electrical(MAIN, &[change]) {
        Err(EditError::Refused(why)) => why[0].1.clone(),
        other => panic!("{other:?}"),
    };
    let library = PropertyOwner::LibrarySymbol {
        symbol: "demo:BUF2".into(),
    };
    let why = refused(set(library, Property::SupplyVoltageV, Value::Number(3.3)));
    assert!(why.contains("set them on its pins"), "{why}");
    let why = refused(set(
        on_label(LABEL),
        Property::RiseTimeS,
        Value::Number(1e-9),
    ));
    assert!(why.contains("not to a whole net"), "{why}");
    let why = refused(set(on_symbol(U1A), Property::RiseTimeS, Value::Number(0.0)));
    assert!(why.starts_with("rise_time_s"), "{why}");
    let mut evidence = reset(on_symbol(U1A), Property::RiseTimeS);
    evidence.meta = Some(Meta::default());
    assert!(refused(evidence).contains("needs a value"));

    // Labels and symbols have properties before pins do.
    let net = set(
        on_label(LABEL),
        Property::RoutingPriority,
        Value::Number(3.0),
    );
    let end = set(on_pin("U1", "2"), Property::RiseTimeS, Value::Number(1e-9));
    let between = MAIN.replace("(version 20261130)", "(version 20260830)");
    assert_eq!(
        change_electrical(&between, std::slice::from_ref(&net))
            .unwrap()
            .changed,
        [0]
    );
    let sheet_pin = set(
        on_label(SHEET_PIN),
        Property::RoutingPriority,
        Value::Number(3.0),
    );
    let first = MAIN.replace("(version 20261130)", "(version 20261106)");
    for pin in [end, sheet_pin] {
        let result = change_electrical(&between, std::slice::from_ref(&pin));
        let Err(EditError::TooOld { version, needed }) = result else {
            panic!("{result:?}");
        };
        assert_eq!((version, needed), (20_260_830, 20_261_106));
        assert_eq!(change_electrical(&first, &[pin]).unwrap().changed, [0]);
    }
    let old = include_str!("../docs/samples/sensor-module.kicad_sch");
    let e = change_electrical(old, &[net]).unwrap_err();
    assert!(e.to_string().contains("save it in KiCad 11"), "{e}");
}

#[test]
fn a_change_that_does_not_fit_any_more_is_a_conflict() {
    // KT-EM-3.3
    let property = Property::AllowableNoiseV;
    let changes = [
        ElectricalChange {
            was: Some("0.3".into()),
            ..set(on_label(LABEL), property, Value::Number(0.1))
        },
        // A pin without a value of its own shows that of its library.
        ElectricalChange {
            was: Some(String::new()),
            ..set(on_pin("U1", "2"), Property::RiseTimeS, Value::Number(1e-9))
        },
        set(on_label("no such label"), property, Value::Number(0.1)),
        set(
            on_symbol("U1"),
            Property::SupplyVoltageV,
            Value::Number(5.0),
        ),
        set(on_pin("U1", "99"), property, Value::Number(0.1)),
    ];
    let result = change_electrical(MAIN, &changes).unwrap();
    assert_eq!(result.text, MAIN);
    let now = |text: &str| ElectricalConflict::Changed {
        now: Some(text.to_owned()),
    };
    let units = [301, 302, 303].map(|n| format!("00000000-0000-4000-8000-000000000{n}"));
    let expected = [
        now("0.2"),
        now("2e-9"),
        ElectricalConflict::NoOwner,
        ElectricalConflict::SeveralOwners(units.to_vec()),
        ElectricalConflict::NoOwner,
    ];
    let found: Vec<_> = result.conflicts.into_iter().map(|(_, why)| why).collect();
    assert_eq!(found, expected);
}

#[test]
fn files_are_replaced_only_when_no_kicad_has_them() {
    let dir = scratch::Project::new("electrical");
    let path = dir.join("main.kicad_sch");
    fs::write(&path, MAIN).unwrap();
    let files = fs::read_dir(&*dir).unwrap().count();
    let change = set(
        on_label(LABEL),
        Property::RoutingPriority,
        Value::Number(3.0),
    );
    let run =
        |changes: &[ElectricalChange]| change_electrical_in_file(&path, changes, Keep::Beside);

    // An open schematic is left alone, and nothing is beside it afterwards.
    let lock = dir.join("~main.kicad_sch.lck");
    fs::write(&lock, "{}").unwrap();
    let open = run(std::slice::from_ref(&change));
    assert!(matches!(open, Err(EditError::Open { .. })), "{open:?}");
    fs::remove_file(&lock).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), MAIN);
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), files);

    // Neither does a conflict write anything.
    let stale = ElectricalChange {
        was: Some("7".into()),
        ..change.clone()
    };
    let result = run(&[stale]).unwrap();
    assert_eq!((result.conflicts.len(), result.backup), (1, None));
    assert_eq!(fs::read_dir(&*dir).unwrap().count(), files);

    let result = run(&[change]).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), result.text);
    assert_eq!(fs::read_to_string(result.backup.unwrap()).unwrap(), MAIN);

    // The library of an open schematic is not open itself.
    let library = dir.join("demo.kicad_sym");
    fs::write(&library, LIBRARY).unwrap();
    fs::write(dir.join("main.kicad_pro"), "{}").unwrap();
    fs::write(&lock, "{}").unwrap();
    let pin = library_pin("BUF2", "2");
    let change = set(pin, Property::SourceImpedanceOhm, Value::Number(30.0));
    let result = change_electrical_in_file(&library, &[change], Keep::Nothing).unwrap();
    assert_eq!(result.changed, [0]);
}

#[test]
fn a_placed_pin_that_kicad_would_empty_is_told() {
    // KT-EM-3.2: 11.0.0-rc1 reads the properties of a placed pin from the library symbol alone.
    let stated = "\n\t\t\t(custom_property \"em.v1.role\" \"\\\"driver\\\"\")";
    let odd = MAIN.replacen(stated, &stated.replace("driver", "receiver"), 1);
    let design = sheet(&odd);
    let told = |d: &&ecad_model::Diagnostic| d.code == "kicad.sch.pin-properties-dropped";
    let told = design.diagnostics.iter().find(told).unwrap();
    assert_eq!(told.items, ["U1"]);
    assert_eq!(
        sides(pin(symbol(&design, U1A), "2")).own["em.v1.role"],
        "\"receiver\""
    );
}

#[test]
fn whole_symbols_take_their_pin_properties_along() {
    // KT-EM-3.3: copies and exports.
    let library = read_symbol_library("demo.kicad_sym", LIBRARY).unwrap();
    let buffer = &library.symbols[0];
    let empty = "(kicad_symbol_lib (version 20261130) (generator \"test\"))";
    let written = put_symbol(Some(empty), buffer, false).unwrap();
    assert!(
        written
            .diagnostics
            .iter()
            .all(|d| !d.message.contains("custom"))
    );
    assert_eq!(pin(&written.item, "2").custom, pin(buffer, "2").custom);

    // A version without them says so.
    let old = put_symbol(None, buffer, false).unwrap();
    let lost = |d: &&ecad_model::Diagnostic| d.message.contains("the custom properties of pin 2");
    assert_eq!(old.diagnostics.iter().filter(lost).count(), 1);
    assert!(!old.text.contains("custom_property"));

    // A new symbol that states none keeps those of the one it replaces.
    let mut plain = buffer.clone();
    let others = plain.other_units.iter_mut().flat_map(|u| &mut u.pins);
    for pin in plain.pins.iter_mut().chain(others) {
        pin.custom = None;
    }
    let replaced = put_symbol(Some(LIBRARY), &plain, true).unwrap();
    assert_eq!(pin(&replaced.item, "2").custom, pin(buffer, "2").custom);
    let unchanged = update_symbol(LIBRARY, "BUF2", &plain).unwrap();
    assert_eq!(unchanged.text, LIBRARY);

    // A change in place writes one line.
    let mut changed = buffer.clone();
    let output = changed.pins.iter_mut().find(|p| p.number == "2").unwrap();
    let properties = &mut output.custom.as_mut().unwrap().library;
    properties.insert("vendor.note".into(), "two\nlines".into());
    let result = update_symbol(LIBRARY, "BUF2", &changed).unwrap();
    let (new, gone) = differences(LIBRARY, &result.text);
    assert_eq!(new, [r#"(custom_property "vendor.note" "two\nlines")"#]);
    assert_eq!(gone, Vec::<&str>::new());

    // A part taken off a sheet has what its library symbol has there.
    let taken = extract_symbol(MAIN, Pick::Id(U1A), &ExtractOptions::default()).unwrap();
    let taken = read_symbol_library("", &taken.text).unwrap();
    assert_eq!(pin(&taken.symbols[0], "2").custom, pin(buffer, "2").custom);
}

#[test]
fn files_without_properties_read_as_before() {
    let old = include_str!("../docs/samples/sensor-module.kicad_sch");
    let design = sheet(old);
    let first = &schematic(&design).sheets[0];
    assert!(first.symbols.iter().all(|s| s.custom.is_none()));
    assert!(
        first
            .symbols
            .iter()
            .flat_map(|s| &s.pins)
            .all(|p| p.custom.is_none())
    );
    assert!(first.labels.iter().all(|l| l.custom.is_empty()));
}

#[test]
fn pins_of_one_number_keep_what_else_they_have() {
    // KT-EM-2.4: the pins of two body styles have one number, and properties of others can differ.
    let pin_text = |note: &str| {
        format!(
            "(pin input line (at 0 0 0) (length 2.54) (name \"IN\") (number \"1\") \
             (custom_property \"em.v1.load_impedance_ohm\" \"50\") (custom_property \"note\" \"{note}\"))"
        )
    };
    let text = format!(
        "(kicad_symbol_lib (version 20261130) (symbol \"A\" (symbol \"A_1_1\" {}) (symbol \"A_1_2\" {})))",
        pin_text("plain"),
        pin_text("de morgan")
    );
    let owner = library_pin("A", "1");
    let change = set(owner, Property::LoadImpedanceOhm, Value::Number(75.0));
    let result = change_electrical(&text, &[change]).unwrap();
    assert_eq!(result.text, text.replace("\"50\"", "\"75\""));
}

#[test]
fn parts_of_one_library_symbol_each_get_their_own() {
    // KT-EM-2.1: also in one step, and when two parts share a copy.
    let rise = |symbol: &str, number: &str, time: f64| {
        set(
            on_pin(symbol, number),
            Property::RiseTimeS,
            Value::Number(time),
        )
    };
    let changes = [rise("U1", "2", 1e-9), rise("U1", "4", 3e-9)];
    let result = change_electrical(MAIN, &changes).unwrap();
    let of = |text: &str, id: &str, number: &str| {
        sides(pin(symbol(&sheet(text), id), number)).own["em.v1.rise_time_s"].clone()
    };
    assert_eq!(of(&result.text, U1A, "2"), "1e-9");
    assert_eq!(of(&result.text, U1B, "4"), "3e-9");
    assert_eq!(sheet(&result.text).diagnostics, []);

    let shared = result
        .text
        .replace("(lib_name \"BUF2_2\")", "(lib_name \"BUF2_1\")");
    let result = change_electrical(&shared, &[rise(U1A, "2", 5e-9)]).unwrap();
    assert_eq!(of(&result.text, U1A, "2"), "5e-9");
    assert!(result.text.contains("(lib_name \"BUF2_1\")"));
    assert!(result.text.contains("(lib_name \"BUF2_3\")"));
}
