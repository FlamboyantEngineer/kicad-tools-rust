//! Net classes from the `.kicad_pro` project and length rules from the `.kicad_dru` file.

use std::collections::{HashMap, HashSet};

use ecad_model::board::{LengthRule, LengthRuleKind, NetId};
use ecad_model::geometry::Coord;
use ecad_model::{Board, Diagnostic};

use crate::common;
use crate::json::Json;
use crate::notes;
use crate::pcb::Project;
use crate::sexpr;

mod design;

pub use design::design_rules;

/// Applies the project's classes, infers the pairs and resolves the rules, in this order. `file` is the board.
pub(crate) fn finish_board(
    board: &mut Board,
    file: &str,
    project: &Project<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let stem = file.strip_suffix(".kicad_pcb").unwrap_or(file);
    if let Some(settings) = project.settings.and_then(|p| p.get("net_settings")) {
        let regex_like = apply_net_classes(board, settings);
        if regex_like > 0 {
            diagnostics.push(
                Diagnostic::warning(
                    UNSUPPORTED,
                    format!("{regex_like} net class pattern(s) look like regular expressions; only wildcard patterns are applied"),
                )
                .in_file(format!("{stem}.kicad_pro"))
                .times(count(regex_like)),
            );
        }
        crate::pcb::ratsnest::read_net_colors(board, settings);
    }
    board.diff_pairs = ecad_model::length::infer_diff_pairs(board);
    let Some(dru) = project.rules else { return };
    let first = diagnostics.len();
    match read_dru(dru, board) {
        Ok(read) => {
            board.length_rules = read.rules;
            diagnostics.extend(read.unreadable.diagnostic(
                "length or skew limit(s) of the custom rules cannot be read and are not used",
            ));
            diagnostics.extend(
                read.preferred
                    .diagnostic("preferred delay(s) of the custom rules are not kept"),
            );
            diagnostics.extend(read.pairless.diagnostic(
                "skew limit(s) of the custom rules are for differential pairs, and none is among their nets",
            ));
            if let Some(line) = read.stopped {
                diagnostics.push(
                    Diagnostic::warning(
                        INVALID_RULES,
                        "the custom rules file has a `)` too many; the rules after it are not used",
                    )
                    .on_line(line),
                );
            }
        }
        Err(e) => {
            let message = format!(
                "the custom rules file cannot be read and is not used ({})",
                e.message
            );
            // An error at the end can lie in the wrapping.
            let offset = e.offset.saturating_sub(WRAP.len()).min(dru.len());
            let line = sexpr::line_at(dru, offset);
            diagnostics.push(Diagnostic::warning(INVALID_RULES, message).on_line(line));
        }
    }
    let rules_file = format!("{stem}.kicad_dru");
    notes::in_file(
        &rules_file,
        diagnostics.get_mut(first..).unwrap_or_default(),
    );
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Diagnostic code for a `.kicad_dru` file that is not well-formed.
const INVALID_RULES: &str = "kicad.project.invalid-rules-file";

/// Diagnostic code for settings of a project that are not applied.
const UNSUPPORTED: &str = "kicad.project.unsupported";

/// Most rules that the diagnostic about unreadable values names.
const MAX_NAMED_RULES: usize = 5;

/// Limits of the same fault, by the names of their rules.
#[derive(Default)]
struct Faulty {
    rules: Vec<String>,
    line: Option<u32>,
}

impl Faulty {
    /// Adds a limit of `rule`, whose node is in the wrapped text `text`.
    fn add(&mut self, rule: &str, node: &sexpr::Node<'_>, text: &str) {
        if self.rules.is_empty() {
            self.line = line_in(text, node);
        }
        self.rules.push(rule.to_owned());
    }

    fn diagnostic(self, what: &str) -> Option<Diagnostic> {
        if self.rules.is_empty() {
            return None;
        }
        let total = self.rules.len();
        let mut names: Vec<String> = Vec::new();
        for rule in self.rules {
            if names.len() <= MAX_NAMED_RULES && !names.contains(&rule) {
                names.push(rule);
            }
        }
        let more = names.len() > MAX_NAMED_RULES;
        names.truncate(MAX_NAMED_RULES);
        let mut quoted: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
        if more {
            quoted.push("others".to_owned());
        }
        let message = format!("{total} {what} (rules {})", quoted.join(", "));
        let mut note = Diagnostic::warning(UNSUPPORTED, message).times(count(total));
        note.items = names;
        note.line = self.line;
        Some(note)
    }
}

/// The line of `node` in the rules file whose wrapped text is `text`.
fn line_in(text: &str, node: &sexpr::Node<'_>) -> Option<u32> {
    let offset = node.address()?.checked_sub(text.as_ptr().addr())?;
    // The wrapping has a line of its own before the first.
    Some(sexpr::line_at(text, offset).saturating_sub(1).max(1))
}

/// The length and skew limits of custom rules in the text of a `.kicad_dru` file, for a board whose nets have
/// their classes. Rules that cannot be read are left out.
#[cfg(feature = "live")]
pub(crate) fn length_rules(board: &Board, dru: &str) -> Vec<LengthRule> {
    read_dru(dru, board).map_or_else(|_| Vec::new(), |read| read.rules)
}

/// What a `.kicad_dru` file gives.
struct Dru {
    rules: Vec<LengthRule>,
    /// The line of a `)` too many, after which nothing was read.
    stopped: Option<u32>,
    /// The limits that could not be read.
    unreadable: Faulty,
    /// The preferred delays, for which [`LengthRule`] has no place.
    preferred: Faulty,
    /// The limits within pairs that select no pair.
    pairless: Faulty,
}

/// Gives each net its classes: the board's own, then the explicit assignments, then those of the matching
/// wildcards, then a KiCad 6 member list. `Default` is a fallback for nets without another. Net names are
/// compared without their escapes, which the names of the board have lost. Returns how many patterns look like
/// regular expressions and match nothing.
fn apply_net_classes(board: &mut Board, settings: &Json) -> usize {
    let mut assignments: HashMap<String, Vec<&str>> = HashMap::new();
    for (net, value) in settings
        .get("netclass_assignments")
        .map_or(&[][..], Json::members)
    {
        assignments
            .entry(common::unescape_text(net))
            .or_default()
            .extend(
                value
                    .as_str()
                    .into_iter()
                    .chain(value.as_array().iter().filter_map(Json::as_str)),
            );
    }
    let mut legacy: HashMap<String, &str> = HashMap::new();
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
            legacy.entry(common::unescape_text(net)).or_insert(name);
        }
    }
    let mut patterns: Vec<_> = settings
        .get("netclass_patterns")
        .map_or(&[][..], Json::as_array)
        .iter()
        .filter_map(|p| {
            Some((
                common::unescape_text(p.get("pattern")?.as_str()?),
                p.get("netclass")?.as_str()?,
                false,
            ))
        })
        .collect();
    for net in &mut board.nets {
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
        let mut classes: Vec<String> = net.all_classes().map(str::to_owned).collect();
        let mut fallback = false;
        for class in direct.chain(matched).chain(legacy.get(name).copied()) {
            if class == "Default" {
                fallback = true;
            } else if !class.is_empty() && !classes.iter().any(|c| c == class) {
                classes.push(class.to_owned());
            }
        }
        if fallback && classes.is_empty() {
            classes.push("Default".to_owned());
        }
        net.class = classes.first().cloned();
        // One class needs no list.
        net.classes = if classes.len() > 1 {
            classes
        } else {
            Vec::new()
        };
    }
    patterns
        .iter()
        .filter(|(pattern, _, hit)| {
            !hit && pattern.contains(['.', '[', '(', '|', '^', '$', '\\', '{'])
        })
        .count()
}

/// What stands before the text of a rules file to make it one list.
const WRAP: &str = "(dru\n";

/// The text of a `.kicad_dru` file as one list.
fn wrapped(text: &str) -> String {
    // The parser takes a byte order mark at the start only, where it is not after wrapping.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    format!("{WRAP}{text}\n)")
}

/// Reads the `length` and `skew` constraints of a `.kicad_dru` file. Lengths are millimetres
/// unless they carry `mm`, `mil`, `in` or `um`; a value in `ps` makes the rule a delay rule.
/// A later rule overrides an earlier one, so the last has priority 1.
fn read_dru(text: &str, board: &Board) -> Result<Dru, sexpr::ParseError> {
    let wrapped = wrapped(text);
    let (root, rest) = sexpr::parse_with_rest(&wrapped)?;
    let mut out: Vec<LengthRule> = Vec::new();
    let mut unreadable = Faulty::default();
    let mut preferred = Faulty::default();
    let mut pairless = Faulty::default();
    let mut read_rules = 0;
    for rule in root.children("rule") {
        let name = rule.arg_str(0).unwrap_or("");
        let condition = rule.value("condition").unwrap_or("");
        // All constraints of this rule have the same net selection.
        let mut selected: Option<Vec<NetId>> = None;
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
                    unreadable.add(name, node, &wrapped);
                }
                value
            };
            let (min, opt, max) = (field("min"), field("opt"), field("max"));
            let is_time = [min, opt, max]
                .iter()
                .any(|v| matches!(v, Some(Value::Time(_))));
            if let Some(Value::Time(_)) = opt {
                preferred.add(name, c, &wrapped);
            }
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
                nets: selected
                    .get_or_insert_with(|| resolve(condition, board))
                    .clone(),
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
            r.within_pairs =
                kind == "skew" && (c.has_atom(WITHIN_PAIRS) || c.child(WITHIN_PAIRS).is_some());
            // `(within_diff_pairs)` compares the two nets of each pair, not those of the whole selection.
            if r.within_pairs {
                let chosen: HashSet<NetId> = std::mem::take(&mut r.nets).into_iter().collect();
                let pairs = board.diff_pairs.iter().map(|p| [p.positive, p.negative]);
                let before = out.len();
                out.extend(
                    pairs
                        .filter(|pair| pair.iter().all(|net| chosen.contains(net)))
                        .map(|pair| LengthRule {
                            nets: pair.to_vec(),
                            ..r.clone()
                        }),
                );
                if out.len() > before {
                    continue;
                }
                pairless.add(name, c, &wrapped);
            }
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
        stopped: rest.map(|offset| sexpr::line_at(&wrapped, offset).saturating_sub(1).max(1)),
        unreadable,
        preferred,
        pairless,
    })
}

const WITHIN_PAIRS: &str = "within_diff_pairs";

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

/// The property that a condition compares or the function that it calls, and the text for that. `None` for anything
/// but exactly one complete comparison or call. Operators in a quoted net name are ordinary characters, while
/// trailing expressions must remain unresolved.
fn predicate(condition: &str) -> Option<(Option<&str>, Option<&str>, &str)> {
    let c = condition.trim().strip_prefix('A')?;
    let c = c.trim_start().strip_prefix('.')?.trim_start();
    let start = c.find(['\'', '"'])?;
    let quote = char::from(c.as_bytes()[start]);
    let (arg, rest) = c[start + 1..].split_once(quote)?;
    let prefix = c[..start].trim_end();
    let property = prefix
        .strip_suffix("==")
        .filter(|_| rest.is_empty())
        .map(str::trim_end);
    let call = prefix
        .strip_suffix('(')
        .filter(|_| rest.trim_start() == ")")
        .map(str::trim_end);
    Some((property, call, arg))
}

/// The nets a simple condition selects, all of them without one: `A.NetClass == 'X'`, `A.hasNetclass('X')`,
/// `A.NetName == 'X'` (wildcards allowed) or `A.inDiffPair('X')`. Anything more complex
/// (`&&`, `||`, other properties) resolves to nothing; the expression stays in `scope`.
fn resolve(condition: &str, board: &Board) -> Vec<NetId> {
    if condition.trim().is_empty() {
        return (0..board.nets.len()).collect();
    }
    let Some((property, call, arg)) = predicate(condition) else {
        return Vec::new();
    };
    let nets = board.nets.iter().enumerate();
    if property == Some("NetClass") || call == Some("hasNetclass") {
        nets.filter(|(_, n)| {
            let mut classes = n.all_classes().peekable();
            let unassigned = classes.peek().is_none();
            classes.any(|k| wildcard(arg, k)) || unassigned && wildcard(arg, "Default")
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

/// Matches a whole name, including any sheet path, with case preserved.
/// A question mark matches one Unicode character and a star matches any number.
/// Wildcards in the name itself are ordinary characters.
pub fn wildcard(mut pattern: &str, mut text: &str) -> bool {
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
                class: c.map(str::to_owned),
                ..Net::new(n)
            });
        }
        board.diff_pairs = ecad_model::length::infer_diff_pairs(&board);
        let rules = read_dru(
            "(version 1)\n(rule HS (condition \"A.NetClass == 'HS'\")\n  (constraint length (min 10mm) (max 400mil)))\n(rule DP (condition \"A.inDiffPair('/D')\") (constraint skew (max 0.1) (within_diff_pairs)))\n(rule T (condition \"A.hasNetclass('HS')\") (constraint length (min 29.83ps) (max 29.85ps)))",
            &board,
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
            class: Some("High speed".into()),
            ..Net::new("/BUS!A")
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
