//! Paths as KiCad writes them, with variables such as `${KIPRJMOD}` and `$(KICAD8_3DMODEL_DIR)`.
//!
//! These functions work on text, so they serve files in memory too.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::json::Json;

/// How often a variable may stand for a text with variables. More is one that names itself.
const MAX_ROUNDS: usize = 8;

/// The variable that a path starts with, and the path below it.
///
/// ```
/// use kicad_tools::paths::split_variable;
///
/// assert_eq!(split_variable("${PARTS}/r/0603.step"), (Some("PARTS"), "r/0603.step"));
/// assert_eq!(split_variable("$(PARTS)/0603.step"), (Some("PARTS"), "0603.step"));
/// assert_eq!(split_variable("r/0603.step"), (None, "r/0603.step"));
/// ```
pub fn split_variable(path: &str) -> (Option<&str>, &str) {
    let split = [("${", '}'), ("$(", ')')]
        .into_iter()
        .find_map(|(open, close)| {
            let (name, rest) = path.strip_prefix(open)?.split_once(close)?;
            Some((name, rest.strip_prefix(['/', '\\'])?))
        });
    split.map_or((None, path), |(name, rest)| (Some(name), rest))
}

/// `text` with every `${NAME}` and `$(NAME)` replaced by what `value` gives for it, which may have variables
/// itself. `None` when one is not known.
///
/// ```
/// use kicad_tools::paths::expand;
///
/// let value = |name: &str| match name {
///     "PARTS" => Some("${KIPRJMOD}/parts".to_owned()),
///     "KIPRJMOD" => Some("/work/demo".to_owned()),
///     _ => None,
/// };
/// assert_eq!(expand("$(PARTS)/a.step", value).as_deref(), Some("/work/demo/parts/a.step"));
/// assert_eq!(expand("${OTHER}/a.step", value), None);
/// ```
pub fn expand(text: &str, value: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut text = text.to_owned();
    for _ in 0..MAX_ROUNDS {
        let mut out = String::new();
        let mut rest = text.as_str();
        let mut found = false;
        while let Some(at) = rest.find("${").into_iter().chain(rest.find("$(")).min() {
            let close = if rest[at..].starts_with("${") {
                '}'
            } else {
                ')'
            };
            let (name, after) = rest[at + 2..].split_once(close)?;
            out.push_str(&rest[..at]);
            out.push_str(&value(name)?);
            rest = after;
            found = true;
        }
        if !found {
            return Some(text);
        }
        out.push_str(rest);
        text = out;
    }
    None
}

/// The text variables that the `.kicad_pro` file `project` sets. Values that are no text are left out, and a
/// file that is not valid JSON has none.
///
/// ```
/// let project = r#"{"text_variables": {"PARTS": "${KIPRJMOD}/parts", "COUNT": 3}}"#;
/// let variables = kicad_tools::paths::text_variables(project);
/// assert_eq!(variables.len(), 1);
/// assert_eq!(variables["PARTS"], "${KIPRJMOD}/parts");
/// ```
pub fn text_variables(project: &str) -> BTreeMap<String, String> {
    text_variables_of(Json::parse(project).as_ref())
        .into_iter()
        .collect()
}

pub(crate) fn text_variables_of(project: Option<&Json>) -> Vec<(String, String)> {
    project
        .and_then(|p| p.get("text_variables"))
        .map(Json::members)
        .unwrap_or_default()
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect()
}

/// The KiCad version whose variable for the library of 3D models `name` is: 8 for `KICAD8_3DMODEL_DIR`, 0 for
/// one that names none (`KISYS3DMOD` of KiCad 5, `KICAD_3DMODEL_DIR`). `None` for any other variable.
///
/// KiCad keeps these names when a board is saved by a newer version, and lets each stand for the library it
/// has.
pub fn model_library_version(name: &str) -> Option<u32> {
    if name == "KISYS3DMOD" {
        return Some(0);
    }
    let version = name.strip_prefix("KICAD")?.strip_suffix("_3DMODEL_DIR")?;
    if version.is_empty() {
        return Some(0);
    }
    let digits = version.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| version.parse().ok()).flatten()
}

/// `path` without the prefix `\\?\` that Windows gives a path when its links are followed. Programs with
/// a window, KiCad among them, do not take that form.
///
/// ```
/// use kicad_tools::paths::without_prefix;
///
/// assert_eq!(without_prefix(r"\\?\C:\demo\a.kicad_pcb"), r"C:\demo\a.kicad_pcb");
/// assert_eq!(without_prefix(r"\\?\UNC\server\share\a.kicad_pcb"), r"\\server\share\a.kicad_pcb");
/// ```
pub fn without_prefix(path: &str) -> Cow<'_, str> {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}").into();
    }
    let inner = path.strip_prefix(r"\\?\");
    // Others, such as a volume by its number, have no other form.
    let inner = inner.filter(|p| {
        let start = p.as_bytes();
        start.first().is_some_and(u8::is_ascii_alphabetic) && start.get(1..3) == Some(br":\")
    });
    inner.unwrap_or(path).into()
}

/// Whether a path with `/` starts at the root of a file system.
pub(crate) fn is_full(path: &str) -> bool {
    path.starts_with('/') || path.as_bytes().get(1) == Some(&b':')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KT-PATHS-1.1
    #[test]
    fn variables_are_expanded_in_both_spellings() {
        let value = |name: &str| match name {
            "A" => Some("a".to_owned()),
            "LOOP" => Some("x${LOOP}".to_owned()),
            _ => None,
        };
        assert_eq!(expand("$(A)/${A}$/b", value).as_deref(), Some("a/a$/b"));
        for unknown in ["${B}", "${A", "$(A}", "${LOOP}"] {
            assert_eq!(expand(unknown, value), None, "{unknown}");
        }
        assert_eq!(split_variable("${A}"), (None, "${A}"));
    }

    /// KT-PATHS-1.2
    #[test]
    fn model_variables_of_every_version_are_known() {
        for (name, version) in [
            ("KICAD8_3DMODEL_DIR", Some(8)),
            ("KICAD10_3DMODEL_DIR", Some(10)),
            ("KICAD_3DMODEL_DIR", Some(0)),
            ("KISYS3DMOD", Some(0)),
            ("KICAD_BAD_3DMODEL_DIR", None),
            ("KICAD8_SYMBOL_DIR", None),
            ("HOME", None),
        ] {
            assert_eq!(model_library_version(name), version, "{name}");
        }
    }

    /// KT-PATHS-1.3
    #[test]
    fn only_the_extended_prefix_goes() {
        for same in [
            r"C:\a",
            r"\\server\share\a",
            "/work/a",
            r"\\?\Volume{b75e2c83}\a",
            r"\\.\pipe\x",
        ] {
            assert_eq!(without_prefix(same), same);
        }
    }
}
