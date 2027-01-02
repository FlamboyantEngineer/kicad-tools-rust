//! Texts of a schematic that is not open in KiCad, such as the directives of a circuit simulation (KT-EDIT-7).

use kicad_tools::edit::{
    EditError, SheetText, TextChange, TextConflict, TextsChanged, change_texts, read_texts,
};

const SHEET: &str = "(kicad_sch\n\t(version 20260306)\n\t(generator \"eeschema\")\n\t(uuid \"r\")\n\t(paper \"A4\")\n\t(lib_symbols)\n\
    \t(text \".tran 1u 10m\\n* slow\"\n\t\t(exclude_from_sim no)\n\t\t(at 50 40 0)\n\t\t(uuid \"t1\")\n\t)\n\
    \t(text_box \"A {slash} B\"\n\t\t(exclude_from_sim yes)\n\t\t(at 50.8 60 0)\n\t\t(size 10 10)\n\t\t(uuid \"t2\")\n\t)\n\
    \t(sheet_instances\n\t\t(path \"/\"\n\t\t\t(page \"1\")\n\t\t)\n\t)\n)\n";

fn change(id: Option<&str>, was: Option<&str>, text: Option<&str>) -> TextChange {
    TextChange {
        id: id.map(str::to_owned),
        was: was.map(str::to_owned),
        text: text.map(str::to_owned),
        place: None,
    }
}

fn done(text: &str, changes: &[TextChange]) -> TextsChanged {
    change_texts(text, changes).unwrap()
}

fn texts(text: &str) -> Vec<(String, bool)> {
    let all: Vec<SheetText> = read_texts(text).unwrap();
    let all = all.into_iter();
    all.map(|t| (t.text, t.exclude_from_simulation)).collect()
}

/// KT-EDIT-7.1: texts and boxes are read with what they say, and only the changed string is another one.
#[test]
fn a_text_changes_and_the_rest_stays() {
    assert_eq!(
        texts(SHEET),
        [
            (".tran 1u 10m\n* slow".to_owned(), false),
            ("A / B".to_owned(), true)
        ]
    );
    let new = ".tran 1u 20m\n.param a=\"b\"";
    let result = done(SHEET, &[change(Some("t1"), None, Some(new))]);
    let expected = SHEET.replace(".tran 1u 10m\\n* slow", ".tran 1u 20m\\n.param a=\\\"b\\\"");
    assert_eq!((result.text, result.changed), (expected, vec![0]));
}

/// KT-EDIT-7.2: a text goes with its lines, and a new one comes after the others, above the drawing.
#[test]
fn texts_come_and_go() {
    let result = done(
        SHEET,
        &[
            change(Some("t2"), None, None),
            change(None, None, Some(".op")),
        ],
    );
    let [(place, id)] = result.added.as_slice() else {
        panic!("one text is new: {:?}", result.added);
    };
    assert_eq!((*place, result.changed), (1, vec![0, 1]));
    assert!(!result.text.contains("t2") && result.text.contains(id));
    assert!(
        result.text.contains("(at 49.53 26.67 0)"),
        "{}",
        result.text
    );
    let back = done(&result.text, &[change(Some(id), Some(".op"), None)]);
    let without = done(SHEET, &[change(Some("t2"), None, None)]);
    assert_eq!(back.text, without.text);
}

/// KT-EDIT-7.3: what was changed meanwhile stays, and the others are made.
#[test]
fn a_change_that_does_not_fit_is_a_conflict() {
    let changes = [
        change(Some("t1"), Some(".op"), Some(".ac dec 10 1 1k")),
        change(Some("gone"), None, None),
        change(Some("t2"), None, Some("A / B")),
    ];
    let result = done(SHEET, &changes);
    let now = ".tran 1u 10m\n* slow".to_owned();
    assert_eq!(
        result.conflicts,
        [
            (0, TextConflict::Changed { now }),
            (1, TextConflict::NoText)
        ]
    );
    assert_eq!((result.already, result.text.as_str()), (vec![2], SHEET));
}

/// KT-EDIT-7.3: each change sees the result of the preceding one, even when a text is removed.
#[test]
fn repeated_changes_write_one_patch_per_text() {
    let result = done(
        SHEET,
        &[
            change(Some("t2"), Some("A / B"), Some("updated")),
            change(Some("t1"), None, Some(".op")),
            change(Some("t2"), Some("updated"), None),
            change(Some("t1"), Some(".op"), Some(".dc")),
            change(Some("t1"), None, Some(".dc")),
            change(Some("t2"), None, Some("gone")),
            change(Some("t1"), Some(".op"), None),
        ],
    );
    assert_eq!(result.changed, [0, 1, 2, 3]);
    assert_eq!(result.already, [4]);
    assert_eq!(
        result.conflicts,
        [
            (5, TextConflict::NoText),
            (6, TextConflict::Changed { now: ".dc".into() }),
        ]
    );
    assert_eq!(texts(&result.text), [(".dc".to_owned(), false)]);
}

/// KT-EDIT-7.4: nothing is written when one of the texts cannot be.
#[test]
fn what_is_no_text_is_refused() {
    for bad in [change(None, None, None), change(None, None, Some(" \n"))] {
        let result = change_texts(SHEET, &[bad]);
        assert!(matches!(result, Err(EditError::Refused(_))), "{result:?}");
    }
    assert!(matches!(
        change_texts("(kicad_pcb)", &[]),
        Err(EditError::Read(_))
    ));
}
