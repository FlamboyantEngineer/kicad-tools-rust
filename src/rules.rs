//! Net classes from the `.kicad_pro` project and length rules from the `.kicad_dru` file.

use ecad_model::Board;
use ecad_model::board::{LengthRule, LengthRuleKind, NetId};
use ecad_model::geometry::Coord;

use crate::json::Json;
use crate::sexpr;

/// Fills `Net.class` from the project's `net_settings`: `netclass_assignments` (KiCad 7+, net →
/// class or classes; the first wins), then `netclass_patterns` (wildcards), then KiCad 6
/// `classes[].nets`. A class already read from the board is kept.
pub(crate) fn apply_net_classes(board: &mut Board, project: &Json) {
    let Some(settings) = project.get("net_settings") else {
        return;
    };
    let assign = |board: &mut Board, net: NetId, class: &str| {
        let n = &mut board.nets[net];
        if n.class.is_none() && !class.is_empty() && class != "Default" {
            n.class = Some(class.to_owned());
        }
    };
    if let Some(map) = settings.get("netclass_assignments") {
        for (name, value) in map.members() {
            let class = value
                .as_str()
                .or_else(|| value.as_array().first().and_then(Json::as_str));
            if let (Some(net), Some(class)) = (board.net_by_name(name), class) {
                assign(board, net, class);
            }
        }
    }
    for p in settings
        .get("netclass_patterns")
        .map(Json::as_array)
        .unwrap_or_default()
    {
        let (Some(pattern), Some(class)) = (
            p.get("pattern").and_then(Json::as_str),
            p.get("netclass").and_then(Json::as_str),
        ) else {
            continue;
        };
        for net in 0..board.nets.len() {
            if wildcard(pattern, &board.nets[net].name) {
                assign(board, net, class);
            }
        }
    }
    for c in settings
        .get("classes")
        .map(Json::as_array)
        .unwrap_or_default()
    {
        let Some(class) = c.get("name").and_then(Json::as_str) else {
            continue;
        };
        for name in c
            .get("nets")
            .map(Json::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(Json::as_str)
        {
            if let Some(net) = board.net_by_name(name) {
                assign(board, net, class);
            }
        }
    }
}

/// Reads the `length` and `skew` constraints of a `.kicad_dru` file. Lengths are millimetres
/// unless they carry `mm`, `mil`, `in` or `um`; a value in `ps` makes the rule a delay rule.
pub(crate) fn read_dru(text: &str, board: &Board) -> Vec<LengthRule> {
    let wrapped = format!("(dru {text}\n)");
    let Ok(root) = sexpr::parse(&wrapped) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rule in root.children("rule") {
        let name = rule.arg_str(0).unwrap_or("").to_owned();
        let condition = rule.value("condition").unwrap_or("").to_owned();
        for c in rule.children("constraint") {
            let Some(kind) = c.arg_str(0) else { continue };
            if kind != "length" && kind != "skew" {
                continue;
            }
            let field = |k: &str| c.child(k).and_then(|v| v.arg(0)).and_then(value);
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
                name: name.clone(),
                scope: condition.clone(),
                nets: resolve(&condition, board),
                enabled: true,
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
            out.push(r);
        }
    }
    out
}

#[derive(Clone, Copy)]
enum Value {
    Length(Coord),
    Time(f64),
}

fn value(n: &sexpr::Node) -> Option<Value> {
    let s = n.as_str()?.trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(s.len());
    // `e` may start a unit (none of KiCad's do); keep it simple.
    let (num, unit) = s.split_at(split);
    let v: f64 = num.parse().ok().filter(|v: &f64| v.is_finite())?;
    let nm = |scale: f64| Some(Value::Length((v * scale).round() as Coord));
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "mm" => nm(1e6),
        "um" | "µm" => nm(1e3),
        "mil" | "mils" | "th" => nm(25_400.0),
        "in" | "\"" => nm(25_400_000.0),
        "ps" => Some(Value::Time(v)),
        "fs" => Some(Value::Time(v / 1e3)),
        "ns" => Some(Value::Time(v * 1e3)),
        _ => None,
    }
}

/// The nets a simple condition selects: `A.NetClass == 'X'`, `A.hasNetclass('X')`,
/// `A.NetName == 'X'` (wildcards allowed) or `A.inDiffPair('X')`. Anything more complex
/// (`&&`, `||`, other properties) resolves to nothing; the expression stays in `scope`.
fn resolve(condition: &str, board: &Board) -> Vec<NetId> {
    let c = condition.trim();
    if c.contains("&&") || c.contains("||") || c.contains('!') {
        return Vec::new();
    }
    let quoted = |s: &str| -> Option<String> {
        let start = s.find(['\'', '"'])?;
        let q = s[start..].chars().next()?;
        let rest = &s[start + 1..];
        Some(rest[..rest.find(q)?].to_owned())
    };
    let compact: String = c.chars().filter(|ch| !ch.is_whitespace()).collect();
    let Some(arg) = quoted(c) else {
        return Vec::new();
    };
    let nets = board.nets.iter().enumerate();
    if compact.starts_with("A.NetClass==") || compact.starts_with("A.hasNetclass(") {
        nets.filter(|(_, n)| n.class.as_deref().is_some_and(|k| wildcard(&arg, k)))
            .map(|(i, _)| i)
            .collect()
    } else if compact.starts_with("A.NetName==") {
        nets.filter(|(_, n)| wildcard(&arg, &n.name))
            .map(|(i, _)| i)
            .collect()
    } else if compact.starts_with("A.inDiffPair(") {
        let mut out: Vec<NetId> = board
            .diff_pairs
            .iter()
            .filter(|p| {
                [p.positive, p.negative].iter().any(|&n| {
                    let name = &board.nets[n].name;
                    let stem = &name[..name.len().saturating_sub(1)];
                    wildcard(&arg, stem) || wildcard(&arg, &p.name)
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

/// `*` and `?` wildcard match, case-sensitive like KiCad.
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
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
            "(version 1)\n(rule HS (condition \"A.NetClass == 'HS'\")\n  (constraint length (min 10mm) (max 400mil)))\n(rule DP (condition \"A.inDiffPair('/D')\") (constraint skew (max 0.1)))\n(rule T (condition \"A.hasNetclass('HS')\") (constraint length (min 29.83ps) (max 29.85ps)))",
            &board,
        );
        assert_eq!(rules.len(), 3);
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
    fn wildcards() {
        assert!(wildcard("/USB*", "/USB_D+"));
        assert!(wildcard("D?", "D1"));
        assert!(!wildcard("D?", "D12"));
    }
}
