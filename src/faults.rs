//! Finds the values in a document that the readers replace, because they are no KiCad values: numbers that do
//! not parse or are too large, and unknown kinds of pads and pins.
//!
//! One pass over the tree, so that a symbol that is placed a hundred times counts once and no reader has to
//! carry a list through its helpers.

use crate::common::BOARD_LIMIT_MM;
use crate::pcb::pad_kind;
use crate::sch::{label_shape, pin_decoration, pin_electrical};
use crate::sexpr::Node;

/// What is wrong with a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    /// A number that is missing, malformed or past the limit.
    Number,
    /// A word that is none of those KiCad has there.
    Value,
}

/// Lists of numbers the readers use.
#[derive(Clone, Copy)]
enum Numbers {
    /// Two coordinates.
    Point,
    /// One or more lengths.
    Lengths,
    /// One or more numbers without a limit.
    Plain,
    /// `drill`: a length, or `oval` and one or two.
    Drill,
}

fn numbers(head: &str) -> Option<Numbers> {
    Some(match head {
        "at" | "start" | "mid" | "end" | "center" | "xy" => Numbers::Point,
        "size" | "width" | "length" | "radius" | "diameter" | "thickness" | "min_thickness"
        | "margins" | "major_radius" | "minor_radius" => Numbers::Lengths,
        "angle" | "rotation_angle" | "start_angle" | "end_angle" | "xyz" => Numbers::Plain,
        "drill" => Numbers::Drill,
        _ => return None,
    })
}

/// Reports the faults in `node` and below it. `report` gets the node with the fault and one line on it.
pub(crate) fn find<'n, 'a>(node: &'n Node<'a>, report: &mut dyn FnMut(Fault, &str, &'n Node<'a>)) {
    let head = node.head().unwrap_or("");
    match head {
        // Bytes of other files, and plot settings that no reader uses.
        "embedded_files" | "data" | "pcbplotparams" => return,
        "pad" => {
            let kind = node.arg_str(1).unwrap_or("");
            if pad_kind(kind).is_none() {
                report(
                    Fault::Value,
                    &format!("pad of the unknown kind `{kind}` (read as smd)"),
                    node,
                );
            }
        }
        "pin" => pin(node, report),
        _ => {}
    }
    if let Some(kind) = numbers(head)
        && let Some(what) = number_fault(node, head, kind)
    {
        report(Fault::Number, &what, node);
    }
    for list in node.lists() {
        find(list, report);
    }
}

/// `(pin <type> <shape> …)` of a library symbol, or `(pin "<name>" <direction> …)` of a sheet. A placed symbol
/// has `(pin "<number>" …)`.
fn pin<'n, 'a>(node: &'n Node<'a>, report: &mut dyn FnMut(Fault, &str, &'n Node<'a>)) {
    let mut types = |kind: Option<&str>, shape: Option<&str>, node: &'n Node<'a>| {
        let kind = kind.unwrap_or("");
        if pin_electrical(kind).is_none() {
            report(
                Fault::Value,
                &format!("pin of the unknown type `{kind}` (read as passive)"),
                node,
            );
        }
        let shape = shape.unwrap_or("line");
        if pin_decoration(shape).is_none() {
            report(
                Fault::Value,
                &format!("pin of the unknown shape `{shape}` (drawn as a line)"),
                node,
            );
        }
    };
    if let Some(Node::Atom(kind)) = node.arg(0) {
        types(Some(kind), node.arg_str(1), node);
        for other in node.children("alternate") {
            types(other.arg_str(1), other.arg_str(2), other);
        }
    } else if let Some(Node::Atom(shape)) = node.arg(1)
        && label_shape(Some(shape)).is_none()
    {
        report(
            Fault::Value,
            &format!("sheet pin of the unknown direction `{shape}` (read as passive)"),
            node,
        );
    }
}

const NO_NUMBER: &str = "`{}` with a value that is no number (0 or a default used)";

fn number_fault(node: &Node<'_>, head: &str, kind: Numbers) -> Option<String> {
    let values = node.items().get(1..).unwrap_or_default();
    // Models have `(at (xyz …))`, and arcs of KiCad 6 `(radius (at …) (length …))`.
    if matches!(values.first(), Some(Node::List(_))) {
        return None;
    }
    let angle = values
        .get(2)
        .filter(|_| head == "at")
        .and_then(Node::as_str);
    if angle.is_some_and(|a| a != "unlocked" && values.get(2).and_then(Node::as_f64).is_none()) {
        return Some(NO_NUMBER.replace("{}", head));
    }
    let (needed, checked) = match kind {
        Numbers::Point => (2, 2),
        Numbers::Lengths => match head {
            "size" => (1, 2),
            "margins" => (1, 4),
            _ => (1, 1),
        },
        Numbers::Plain => (1, usize::MAX),
        Numbers::Drill => match values.first() {
            None => (0, 0),
            Some(first) if first.as_str() == Some("oval") => (0, usize::MAX),
            Some(_) => (1, 1),
        },
    };
    let words = values.iter().skip_while(|v| v.as_str() == Some("oval"));
    let mut found = 0;
    for value in words
        .take_while(|v| !matches!(v, Node::List(_)))
        .take(checked)
    {
        let Some(number) = value.as_f64() else {
            return Some(NO_NUMBER.replace("{}", head));
        };
        if !matches!(kind, Numbers::Plain) && number.abs() > BOARD_LIMIT_MM {
            return Some(format!("`{head}` beyond the largest coordinate (clamped)"));
        }
        found += 1;
    }
    (found < needed).then(|| format!("`{head}` without its numbers (0 or a default used)"))
}
