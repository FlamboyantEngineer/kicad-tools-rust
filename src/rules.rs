//! Net classes from the `.kicad_pro` project and length rules from the `.kicad_dru` file.

use std::collections::HashMap;

use ecad_model::board::{LengthRule, LengthRuleKind, NetId};
use ecad_model::geometry::Coord;
use ecad_model::{Board, Diagnostic};

use crate::common;
use crate::json::Json;
use crate::sexpr;

/// Apply the project's classes before inferring pairs, resolving rules or measuring lengths.
/// The model has one display class per net. Keep extra memberships until rules are resolved.
pub(crate) fn finish_board(
    board: &mut Board,
    project: Option<&Json>,
    dru: Option<&str>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut extra = HashMap::new();
    if let Some(settings) = project.and_then(|p| p.get("net_settings")) {
        apply_net_classes(board, settings, dru.map(|_| &mut extra), diagnostics);
        crate::pcb::ratsnest::read_net_colors(board, settings);
    }
    board.diff_pairs = ecad_model::length::infer_diff_pairs(board);
    if let Some(dru) = dru {
        match read_dru(dru, board, &extra) {
            Ok(read) => {
                board.length_rules = read.rules;
                if !read.unreadable.is_empty() {
                    diagnostics.push(unreadable_values(&read.unreadable));
                }
                if !read.complete {
                    diagnostics.push(Diagnostic::warning(
                        INVALID_RULES,
                        "the custom rules file has a `)` too many; the rules after it are not used",
                    ));
                }
            }
            Err(e) => diagnostics.push(Diagnostic::warning(
                INVALID_RULES,
                format!(
                    "the custom rules file cannot be read and is not used ({})",
                    e.message
                ),
            )),
        }
    }
    board.update_lengths();
}

/// Diagnostic code for a `.kicad_dru` file that is not well-formed.
const INVALID_RULES: &str = "kicad.project.invalid-rules-file";

/// Diagnostic code for settings of a project that are not applied.
const UNSUPPORTED: &str = "kicad.project.unsupported";

/// Most rules that the diagnostic about unreadable values names.
const MAX_NAMED_RULES: usize = 5;

/// Reports the length and skew limits that could not be read, by the names of their rules.
fn unreadable_values(rules: &[String]) -> Diagnostic {
    let mut names: Vec<String> = Vec::new();
    for rule in rules {
        let name = format!("`{rule}`");
        if names.len() <= MAX_NAMED_RULES && !names.contains(&name) {
            names.push(name);
        }
    }
    if names.len() > MAX_NAMED_RULES {
        names.truncate(MAX_NAMED_RULES);
        names.push("others".to_owned());
    }
    Diagnostic::warning(
        UNSUPPORTED,
        format!(
            "{} length or skew limit(s) of the custom rules cannot be read and are not used (rules {})",
            rules.len(),
            names.join(", ")
        ),
    )
}

/// The length and skew limits of custom rules in the text of a `.kicad_dru` file, for a board whose nets have
/// their classes. `several` has the classes of nets with more than one. Rules that cannot be read are left out.
#[cfg(feature = "live")]
pub(crate) fn length_rules(
    board: &Board,
    several: &HashMap<NetId, Vec<String>>,
    dru: &str,
) -> Vec<LengthRule> {
    let extra = several.iter();
    let extra = extra.map(|(&net, names)| (net, names.iter().map(String::as_str).collect()));
    read_dru(dru, board, &extra.collect()).map_or_else(|_| Vec::new(), |read| read.rules)
}

/// What a `.kicad_dru` file gives.
struct Dru {
    rules: Vec<LengthRule>,
    /// Whether the whole text was read.
    complete: bool,
    /// The rule of every limit that could not be read.
    unreadable: Vec<String>,
}

type ExtraClasses<'a> = HashMap<NetId, Vec<&'a str>>;

/// Preserve a board's class. Otherwise use the first explicit assignment, then the first
/// matching wildcard, then a KiCad 6 member list. Default is a fallback for unassigned nets.
fn apply_net_classes<'a>(
    board: &mut Board,
    settings: &'a Json,
    mut extra: Option<&mut ExtraClasses<'a>>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut assignments: HashMap<&str, Vec<&str>> = HashMap::new();
    for (net, value) in settings
        .get("netclass_assignments")
        .map_or(&[][..], Json::members)
    {
        assignments.entry(net).or_default().extend(
            value
                .as_str()
                .into_iter()
                .chain(value.as_array().iter().filter_map(Json::as_str)),
        );
    }
    let mut legacy = HashMap::new();
    for class in settings.get("classes").map_or(&[][..], Json::as_array) {
        let Some(name) = class.get("name").and_then(Json::as_str) else {
            continue;
        };
        for net in class
            .get("nets")
            .map_or(&[][..], Json::as_array)
            .iter()
            .filter_map(Json::as_str)
        {
            legacy.entry(net).or_insert(name);
        }
    }
    let mut patterns: Vec<_> = settings
        .get("netclass_patterns")
        .map_or(&[][..], Json::as_array)
        .iter()
        .filter_map(|p| {
            Some((
                p.get("pattern")?.as_str()?,
                p.get("netclass")?.as_str()?,
                false,
            ))
        })
        .collect();
    for (id, net) in board.nets.iter_mut().enumerate() {
        let name = net.name.as_str();
        let direct = assignments.get(name).into_iter().flatten().copied();
        let matched = patterns.iter_mut().filter_map(|(pattern, class, hit)| {
            if wildcard(pattern, name) {
                *hit = true;
                Some(*class)
            } else {
                None
            }
        });
        let mut fallback = false;
        for class in direct.chain(matched).chain(legacy.get(name).copied()) {
            if class.is_empty() {
                continue;
            }
            if class == "Default" {
                fallback = true;
            } else if net.class.is_none() {
                net.class = Some(class.to_owned());
            } else if let Some(extra) = extra.as_deref_mut()
                && net.class.as_deref() != Some(class)
            {
                extra.entry(id).or_default().push(class);
            }
        }
        if fallback && net.class.is_none() {
            net.class = Some("Default".to_owned());
        }
    }
    let regex_like = patterns
        .iter()
        .filter(|(pattern, _, hit)| {
            !hit && pattern.contains(['.', '[', '(', '|', '^', '$', '\\', '{'])
        })
        .count();
    if regex_like > 0 {
        diagnostics.push(Diagnostic::warning(
            UNSUPPORTED,
            format!("{regex_like} net class pattern(s) look like regular expressions; only wildcard patterns are applied"),
        ));
    }
}

/// Reads the `length` and `skew` constraints of a `.kicad_dru` file. Lengths are millimetres
/// unless they carry `mm`, `mil`, `in` or `um`; a value in `ps` makes the rule a delay rule.
/// A later rule overrides an earlier one, so the last has priority 1.
fn read_dru(text: &str, board: &Board, extra: &ExtraClasses) -> Result<Dru, sexpr::ParseError> {
    // The parser takes a byte order mark at the start only, where it is not after wrapping.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let wrapped = format!("(dru\n{text}\n)");
    let (root, rest) = sexpr::parse_with_rest(&wrapped)?;
    let mut out: Vec<LengthRule> = Vec::new();
    let mut unreadable = Vec::new();
    let mut read_rules = 0;
    for rule in root.children("rule") {
        let name = rule.arg_str(0).unwrap_or("");
        let condition = rule.value("condition").unwrap_or("");
        // All constraints of this rule have the same net selection.
        let first = out.len();
        for c in rule.children("constraint") {
            let Some(kind) = c.arg_str(0) else { continue };
            if kind != "length" && kind != "skew" {
                continue;
            }
            let mut field = |k: &str| {
                let node = c.child(k)?;
                let value = value(node);
                if value.is_none() {
                    unreadable.push(name.to_owned());
                }
                value
            };
            let (min, opt, max) = (field("min"), field("opt"), field("max"));
            let is_time = [min, opt, max]
                .iter()
                .any(|v| matches!(v, Some(Value::Time(_))));
            let len = |v: Option<Value>| match v {
                Some(Value::Length(l)) => Some(l),
                _ => None,
            };
            let ps = |v: Option<Value>| match v {
                Some(Value::Time(t)) => Some(t),
                _ => None,
            };
            let mut r = LengthRule {
                name: name.to_owned(),
                scope: condition.to_owned(),
                nets: out
                    .get(first)
                    .map_or_else(|| resolve(condition, board, extra), |r| r.nets.clone()),
                enabled: rule.value("severity") != Some("ignore"),
                // The place in the file, turned round below.
                priority: Some(read_rules),
                ..LengthRule::default()
            };
            match (kind, is_time) {
                ("length", false) => {
                    r.kind = LengthRuleKind::Length;
                    (r.min, r.target, r.max) = (len(min), len(opt), len(max));
                }
                ("length", true) => {
                    r.kind = LengthRuleKind::Delay;
                    (r.min_delay_ps, r.max_delay_ps) = (ps(min), ps(max));
                }
                ("skew", false) => {
                    r.kind = LengthRuleKind::Skew;
                    r.tolerance = len(max);
                }
                _ => {
                    r.kind = LengthRuleKind::Skew;
                    r.max_delay_ps = ps(max);
                }
            }
            r.within_pairs = c.child("within_diff_pairs").is_some();
            out.push(r);
        }
        if out.len() > first {
            read_rules += 1;
        }
    }
    for r in &mut out {
        r.priority = r.priority.map(|place| read_rules - place);
    }
    Ok(Dru {
        rules: out,
        complete: rest.is_none(),
        unreadable,
    })
}

#[derive(Clone, Copy)]
enum Value {
    Length(Coord),
    Time(f64),
}

/// The value of `(max 2000mil)` or `(max 2000 mil)`: one item, or a number and its unit.
fn value(node: &sexpr::Node) -> Option<Value> {
    let number = node.arg(0)?.as_str()?.trim();
    let text = match (node.arg(1), node.arg(2)) {
        (None, _) => std::borrow::Cow::Borrowed(number),
        (Some(unit), None) if number.parse::<f64>().is_ok() => {
            let unit = unit.as_str()?.trim();
            // A second number is no unit.
            if !unit.starts_with(|c: char| c.is_alphabetic() || c == '"') {
                return None;
            }
            std::borrow::Cow::Owned(format!("{number}{unit}"))
        }
        _ => return None,
    };
    let s = text.as_ref();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(s.len());
    // `e` may start a unit (none of KiCad's do); keep it simple.
    let (num, unit) = s.split_at(split);
    let v: f64 = num.parse().ok().filter(|v: &f64| v.is_finite())?;
    let nm = |scale: f64| {
        Some(Value::Length(common::board_coord(
            (v * scale).round() as Coord
        )))
    };
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "mm" => nm(1e6),
        "um" | "µm" => nm(1e3),
        "mil" | "mils" | "th" => nm(25_400.0),
        "in" | "\"" => nm(25_400_000.0),
        "ps" => Some(Value::Time(v)),
        "fs" => Some(Value::Time(v / 1e3)),
        "ns" if (v * 1e3).is_finite() => Some(Value::Time(v * 1e3)),
        _ => None,
    }
}

/// The nets a simple condition selects, all of them without one: `A.NetClass == 'X'`, `A.hasNetclass('X')`,
/// `A.NetName == 'X'` (wildcards allowed) or `A.inDiffPair('X')`. Anything more complex
/// (`&&`, `||`, other properties) resolves to nothing; the expression stays in `scope`.
fn resolve(condition: &str, board: &Board, extra: &ExtraClasses) -> Vec<NetId> {
    if condition.trim().is_empty() {
        return (0..board.nets.len()).collect();
    }
    // Require exactly one complete comparison or call. Operators in a quoted net
    // name are ordinary characters, while trailing expressions must remain unresolved.
    let Some(c) = condition
        .trim()
        .strip_prefix('A')
        .and_then(|s| s.trim_start().strip_prefix('.'))
        .map(str::trim_start)
    else {
        return Vec::new();
    };
    let Some(start) = c.find(['\'', '"']) else {
        return Vec::new();
    };
    let quote = char::from(c.as_bytes()[start]);
    let Some((arg, rest)) = c[start + 1..].split_once(quote) else {
        return Vec::new();
    };
    let prefix = c[..start].trim_end();
    let property = prefix
        .strip_suffix("==")
        .filter(|_| rest.is_empty())
        .map(str::trim_end);
    let call = prefix
        .strip_suffix('(')
        .filter(|_| rest.trim_start() == ")")
        .map(str::trim_end);
    let nets = board.nets.iter().enumerate();
    if property == Some("NetClass") || call == Some("hasNetclass") {
        nets.filter(|(id, n)| {
            wildcard(arg, n.class.as_deref().unwrap_or("Default"))
                || extra
                    .get(id)
                    .is_some_and(|classes| classes.iter().any(|k| wildcard(arg, k)))
        })
        .map(|(i, _)| i)
        .collect()
    } else if property == Some("NetName") {
        nets.filter(|(_, n)| wildcard(arg, &n.name))
            .map(|(i, _)| i)
            .collect()
    } else if call == Some("inDiffPair") {
        let mut out: Vec<NetId> = board
            .diff_pairs
            .iter()
            .filter(|p| {
                [p.positive, p.negative].iter().any(|&n| {
                    let name = &board.nets[n].name;
                    let stem = name.strip_suffix(['+', '-', 'P', 'N']).unwrap_or(name);
                    wildcard(arg, stem)
                        || wildcard(arg, stem.trim_end_matches(['_', '-', '.']))
                        || wildcard(arg, &p.name)
                })
            })
            .flat_map(|p| [p.positive, p.negative])
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    } else {
        Vec::new()
    }
}

/// Whole-name match. Slice backtracking needs no per-net allocations, and a question mark
/// advances one Unicode character. A star in the net name is treated as data.
fn wildcard(mut pattern: &str, mut text: &str) -> bool {
    if !pattern.contains(['*', '?']) {
        return pattern == text;
    }
    let mut star = None;
    while let Some(first) = text.chars().next() {
        match pattern.chars().next() {
            Some('*') => {
                pattern = &pattern[1..];
                star = Some((pattern, text));
            }
            Some(c) if c == '?' || c == first => {
                pattern = &pattern[c.len_utf8()..];
                text = &text[first.len_utf8()..];
            }
            _ => {
                let Some((suffix, mark)) = star else {
                    return false;
                };
                pattern = suffix;
                let mut rest = mark.chars();
                rest.next();
                text = rest.as_str();
                star = Some((suffix, text));
            }
        }
    }
    pattern.bytes().all(|c| c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use ecad_model::board::Net;

    #[test]
    fn dru_length_skew_and_delay() {
        let mut board = Board::default();
        for (n, c) in [("/CLK", Some("HS")), ("/D+", None), ("/D-", None)] {
            board.nets.push(Net {
                name: n.into(),
                class: c.map(str::to_owned),
            });
        }
        board.diff_pairs = ecad_model::length::infer_diff_pairs(&board);
        let rules = read_dru(
            "(version 1)\n(rule HS (condition \"A.NetClass == 'HS'\")\n  (constraint length (min 10mm) (max 400mil)))\n(rule DP (condition \"A.inDiffPair('/D')\") (constraint skew (max 0.1) (within_diff_pairs)))\n(rule T (condition \"A.hasNetclass('HS')\") (constraint length (min 29.83ps) (max 29.85ps)))",
            &board,
            &HashMap::new(),
        )
        .unwrap()
        .rules;
        assert_eq!(rules.len(), 3);
        assert!(rules[1].within_pairs && !rules[0].within_pairs);
        assert_eq!(rules[0].nets, vec![0]);
        assert_eq!(
            (rules[0].min, rules[0].max),
            (Some(10_000_000), Some(10_160_000))
        );
        assert_eq!(rules[1].kind, LengthRuleKind::Skew);
        assert_eq!(rules[1].nets, vec![1, 2]);
        assert_eq!(rules[1].tolerance, Some(100_000));
        assert_eq!(rules[2].kind, LengthRuleKind::Delay);
        assert_eq!(rules[2].max_delay_ps, Some(29.85));
    }

    #[test]
    fn dru_conditions_match_complete_predicates_and_allow_punctuation_in_net_names() {
        let mut board = Board::default();
        board.nets.push(Net {
            name: "/BUS!A".into(),
            class: Some("High speed".into()),
        });
        let rules = read_dru(
            r#"
            (rule literal (condition " A.NetName == '/BUS!A' ")
                (constraint length (max 1mm)) (constraint skew (max 1ns)))
            (rule spaced (condition "A.hasNetclass ( 'High speed' )") (constraint length (min 1mm)))
            (rule extra (condition "A.NetName == '*' + 'other'") (constraint length (max 2mm)))
            (rule compound (condition "A.hasNetclass('High speed') && A.NetName == '*'") (constraint length (min 1mm)))
            (rule invalid (condition "A.hasNetclass('High speed'") (constraint length (max 1mm)))"#,
            &board,
            &HashMap::new(),
        )
        .unwrap()
        .rules;
        assert_eq!(rules.len(), 6);
        assert!(rules[..3].iter().all(|r| r.nets == [0]));
        assert!(
            rules[3..]
                .iter()
                .all(|r| r.nets.is_empty() && !r.scope.is_empty())
        );
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("GND", "GND"));
        assert!(!wildcard("GND", "AGND"));
        assert!(!wildcard("gnd", "GND"));
        assert!(wildcard("*GND", "AGND"));
        assert!(wildcard("a*b*c", "aXbYbZc"));
        assert!(wildcard("*", ""));
        assert!(!wildcard("?", ""));
        assert!(wildcard("*", "*123"));
        assert!(wildcard("Ω*?", "Ωµλ"));
        assert!(wildcard("/USB*", "/USB_D+"));
        assert!(wildcard("D?", "D1"));
        assert!(!wildcard("D?", "D12"));
    }
}
