//! Clearances, track widths and via sizes from the files of a project.

use std::collections::BTreeMap;

use ecad_model::Diagnostic;
use ecad_model::geometry::Coord;
use ecad_model::rules::{NetRule, PairRule, Rules};

use super::{INVALID_RULES, UNSUPPORTED, Value, predicate, value, wrapped};
use crate::common;
use crate::json::Json;
use crate::sexpr::{self, Node};

/// The class of the nets that have no other.
const DEFAULT: &str = "Default";

/// Diagnostic code for a project without a net class that has sizes.
const NO_CLASSES: &str = "kicad.project.no-net-classes";

/// The sizes that a net class or the board setup states.
#[derive(Clone, Copy, Default)]
struct Sizes {
    clearance: Option<Coord>,
    track_width: Option<Coord>,
    via_diameter: Option<Coord>,
    via_drill: Option<Coord>,
    pair_width: Option<Coord>,
    pair_gap: Option<Coord>,
}

impl Sizes {
    fn over(self, base: NetRule) -> NetRule {
        NetRule {
            clearance: self.clearance.unwrap_or(base.clearance),
            track_width: self.track_width.unwrap_or(base.track_width),
            via_diameter: self.via_diameter.unwrap_or(base.via_diameter),
            via_drill: self.via_drill.unwrap_or(base.via_drill),
            pair: self
                .pair_width
                .or(base.pair.map(|pair| pair.width))
                .zip(self.pair_gap.or(base.pair.map(|pair| pair.gap)))
                .map(|(width, gap)| PairRule { width, gap }),
        }
    }

    fn is_empty(&self) -> bool {
        let sizes = [self.track_width, self.via_diameter, self.via_drill];
        self.clearance.is_none() && sizes.iter().all(Option::is_none)
    }
}

/// What the files state before the custom rules.
#[derive(Default)]
struct Setup {
    classes: BTreeMap<String, Sizes>,
    least: Sizes,
    edge_clearance: Option<Coord>,
    hole_to_hole: Option<Coord>,
}

/// The clearances, track widths, pair sizes and via sizes that new copper has to keep, from the texts of a `.kicad_pro`, a
/// `.kicad_pcb` and a `.kicad_dru` file.
///
/// Net classes and minimums come from the project, or from the board, where KiCad 5 kept them, when the project has
/// no classes. What a class leaves out is as in `Default`, and nothing is below the minimums of the board setup. Of the custom rules,
/// those for all nets or for one net class are applied. The diagnostics say what was not used, and when no file has a
/// net class with sizes.
///
/// The classes of the nets themselves are in the board that [`read_project`](crate::read_project) gives.
///
/// ```
/// let project = std::fs::read_to_string("docs/samples/sensor-module.kicad_pro")?;
/// let (rules, diagnostics) = kicad_tools::design_rules(Some(&project), None, None);
/// assert!(diagnostics.is_empty());
/// assert_eq!(rules.default.clearance, 150_000);
/// assert_eq!(rules.classes["Power"].track_width, 400_000);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn design_rules(
    project: Option<&str>,
    board: Option<&str>,
    custom: Option<&str>,
) -> (Rules, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let json = project.and_then(|text| {
        let json = Json::parse(text);
        if json.is_none() {
            diagnostics.push(Diagnostic::warning(
                "kicad.project.invalid-project-file",
                "the project file is not valid JSON; its net classes and minimums are ignored",
            ));
        }
        json
    });
    let mut setup = json.as_ref().map(of_project).unwrap_or_default();
    if setup.classes.is_empty()
        && let Some(text) = board
    {
        match sexpr::parse(text) {
            Ok(root) => {
                let own = of_board(&root);
                if json.is_none() || !own.classes.is_empty() {
                    setup = own;
                }
            }
            Err(e) => diagnostics.push(Diagnostic::warning(
                "kicad.pcb.unreadable",
                format!("the net classes of the board cannot be read ({e})"),
            )),
        }
    }
    if setup.classes.values().all(Sizes::is_empty) {
        diagnostics.push(Diagnostic::warning(
            NO_CLASSES,
            "no file has a net class with sizes; the usual clearance, track width and via size are used",
        ));
    }

    let start = NetRule::default();
    let default = setup.classes.remove(DEFAULT).unwrap_or_default();
    let default = default.over(start);
    let classes = setup.classes.into_iter();
    let mut rules = Rules {
        default,
        classes: classes.map(|(name, s)| (name, s.over(default))).collect(),
        ..Rules::default()
    };
    if let Some(edge) = setup.edge_clearance {
        rules.edge_clearance = edge;
    }
    if let Some(distance) = setup.hole_to_hole {
        rules.hole_to_hole = distance;
    }
    if let Some(text) = custom {
        apply_custom(text, &mut rules, &mut diagnostics);
    }

    // KiCad's check reports whatever is below these, also what a class or a custom rule asks for.
    let least = setup.least;
    for rule in rules.classes.values_mut().chain([&mut rules.default]) {
        rule.clearance = rule.clearance.max(least.clearance.unwrap_or(0));
        rule.track_width = rule.track_width.max(least.track_width.unwrap_or(0));
        rule.via_diameter = rule.via_diameter.max(least.via_diameter.unwrap_or(0));
        rule.via_drill = rule.via_drill.max(least.via_drill.unwrap_or(0));
        if let Some(pair) = &mut rule.pair {
            pair.width = pair.width.max(least.track_width.unwrap_or(0));
            pair.gap = pair.gap.max(least.clearance.unwrap_or(0));
        }
    }
    let edge = setup.edge_clearance.unwrap_or(0);
    rules.edge_clearance = rules.edge_clearance.max(edge);
    let distance = setup.hole_to_hole.unwrap_or(0);
    rules.hole_to_hole = rules.hole_to_hole.max(distance);
    (rules, diagnostics)
}

/// A distance; a negative one is no setting.
fn distance(mm: Option<f64>) -> Option<Coord> {
    mm.filter(|v| *v >= 0.0).map(common::board_mm)
}

/// The width of something, which is more than nothing.
fn size(mm: Option<f64>) -> Option<Coord> {
    distance(mm).filter(|v| *v > 0)
}

fn of_project(project: &Json) -> Setup {
    let number = |of: &Json, key: &str| of.get(key).and_then(Json::as_f64);
    let classes = project.path(&["net_settings", "classes"]);
    let classes = classes.map_or(&[][..], Json::as_array).iter();
    let classes = classes.filter_map(|class| {
        let sizes = Sizes {
            clearance: distance(number(class, "clearance")),
            track_width: size(number(class, "track_width")),
            via_diameter: size(number(class, "via_diameter")),
            via_drill: size(number(class, "via_drill")),
            pair_width: size(number(class, "diff_pair_width")),
            pair_gap: size(number(class, "diff_pair_gap")),
        };
        Some((class.get("name")?.as_str()?.to_owned(), sizes))
    });
    let least = project.path(&["board", "design_settings", "rules"]);
    let least = |key: &str| distance(least.and_then(|rules| number(rules, key)));
    Setup {
        classes: classes.collect(),
        least: Sizes {
            clearance: least("min_clearance"),
            track_width: least("min_track_width"),
            via_diameter: least("min_via_diameter"),
            via_drill: least("min_through_hole_diameter"),
            ..Sizes::default()
        },
        edge_clearance: least("min_copper_edge_clearance"),
        hole_to_hole: least("min_hole_to_hole"),
    }
}

/// The settings of a board of KiCad 5.
fn of_board(root: &Node) -> Setup {
    let classes = root.children("net_class").filter_map(|class| {
        let sizes = Sizes {
            clearance: distance(class.number("clearance")),
            track_width: size(class.number("trace_width")),
            via_diameter: size(class.number("via_dia")),
            via_drill: size(class.number("via_drill")),
            pair_width: size(class.number("diff_pair_width")),
            pair_gap: size(class.number("diff_pair_gap")),
        };
        Some((class.arg_str(0)?.to_owned(), sizes))
    });
    let setup = root.child("setup");
    let least = |key: &str| distance(setup.and_then(|s| s.number(key)));
    Setup {
        classes: classes.collect(),
        least: Sizes {
            clearance: None,
            track_width: least("trace_min"),
            via_diameter: least("via_min_size"),
            via_drill: least("via_min_drill"),
            ..Sizes::default()
        },
        ..Setup::default()
    }
}

/// What a rule is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope<'a> {
    All,
    /// The nets of one class.
    Class(&'a str),
    Tracks,
    Vias,
    Other,
}

fn scope(condition: &str) -> Scope<'_> {
    if condition.trim().is_empty() {
        return Scope::All;
    }
    match predicate(condition) {
        Some((Some("NetClass"), _, name) | (_, Some("hasNetclass"), name))
            if !name.contains(['*', '?']) =>
        {
            Scope::Class(name)
        }
        Some((Some("Type"), _, kind)) if kind.eq_ignore_ascii_case("track") => Scope::Tracks,
        Some((Some("Type"), _, kind)) if kind.eq_ignore_ascii_case("via") => Scope::Vias,
        _ => Scope::Other,
    }
}

/// The three limits of a constraint.
struct Limits {
    min: Option<Coord>,
    opt: Option<Coord>,
    max: Option<Coord>,
}

impl Limits {
    /// `None` when the constraint has none that can be read.
    fn of(constraint: &Node) -> Option<Self> {
        let limit = |key: &str| match constraint.child(key).map(value) {
            None => Some(None),
            Some(Some(Value::Length(length))) if length >= 0 => Some(Some(length)),
            Some(_) => None,
        };
        let limits = Self {
            min: limit("min")?,
            opt: limit("opt")?,
            max: limit("max")?,
        };
        let any = limits.min.or(limits.opt).or(limits.max);
        any.map(|_| limits)
    }

    /// The preferred size where `now` was preferred before.
    fn preferred(&self, now: Coord) -> Coord {
        let now = self.opt.unwrap_or(now);
        let now = self.max.map_or(now, |max| now.min(max));
        self.min.map_or(now, |min| now.max(min))
    }
}

/// Applies the rules in the order of the file, as a later one goes before an earlier one.
fn apply_custom(text: &str, rules: &mut Rules, diagnostics: &mut Vec<Diagnostic>) {
    let wrapped = wrapped(text);
    let root = match sexpr::parse_with_rest(&wrapped) {
        Ok((root, None)) => root,
        // What is after a `)` too many is not used, as for the length rules.
        Ok((root, Some(_))) => {
            diagnostics.push(Diagnostic::warning(
                INVALID_RULES,
                "the custom rules file has a `)` too many; the rules after it are not used",
            ));
            root
        }
        Err(e) => {
            diagnostics.push(Diagnostic::warning(
                INVALID_RULES,
                format!(
                    "the custom rules file cannot be read and is not used ({})",
                    e.message
                ),
            ));
            return;
        }
    };
    let mut unused: Vec<&str> = Vec::new();
    for rule in root.children("rule") {
        if rule.value("severity") == Some("ignore") {
            continue;
        }
        let scope = match rule.child("layer") {
            Some(_) => Scope::Other,
            None => scope(rule.value("condition").unwrap_or("")),
        };
        for constraint in rule.children("constraint") {
            let kind = constraint.arg_str(0).unwrap_or("");
            // These are in `Board::length_rules`.
            if matches!(kind, "length" | "skew") {
                continue;
            }
            if apply(kind, constraint, scope, rules).is_none() {
                unused.push(kind);
            }
        }
    }
    if unused.is_empty() {
        return;
    }
    let count = unused.len();
    unused.sort_unstable();
    unused.dedup();
    let message = format!(
        "{count} constraint(s) of the custom rules are not used for clearances and sizes ({})",
        unused.join(", ")
    );
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    diagnostics.push(Diagnostic::warning(UNSUPPORTED, message).times(count));
}

/// Applies one constraint. `None` when [`Rules`] has no place for it.
fn apply(kind: &str, constraint: &Node, scope: Scope<'_>, rules: &mut Rules) -> Option<()> {
    let limits = Limits::of(constraint)?;
    let for_items = |own: Scope<'_>| matches!(scope, Scope::All | Scope::Class(_)) || scope == own;
    let field: fn(&mut NetRule) -> &mut Coord = match kind {
        "edge_clearance" => {
            rules.edge_clearance = limits.min.filter(|_| scope == Scope::All)?;
            return Some(());
        }
        "hole_to_hole" => {
            rules.hole_to_hole = limits.min.filter(|_| scope == Scope::All)?;
            return Some(());
        }
        "clearance" if limits.min.is_some() && for_items(Scope::All) => |rule| &mut rule.clearance,
        "track_width" if for_items(Scope::Tracks) => |rule| &mut rule.track_width,
        "via_diameter" if for_items(Scope::Vias) => |rule| &mut rule.via_diameter,
        "hole_size" if for_items(Scope::Vias) => |rule| &mut rule.via_drill,
        _ => return None,
    };
    let change = |rule: &mut NetRule| {
        let size = field(rule);
        *size = match limits.min {
            Some(min) if kind == "clearance" => min,
            _ => limits.preferred(*size),
        };
    };
    match scope {
        Scope::Class(DEFAULT) => change(&mut rules.default),
        Scope::Class(name) => {
            let rule = rules.classes.entry(name.to_owned());
            change(rule.or_insert(rules.default));
        }
        Scope::All | Scope::Tracks | Scope::Vias | Scope::Other => {
            for rule in rules.classes.values_mut().chain([&mut rules.default]) {
                change(rule);
            }
        }
    }
    Some(())
}
