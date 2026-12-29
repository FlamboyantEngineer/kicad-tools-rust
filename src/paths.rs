//! Paths as KiCad writes them, with variables such as `${KIPRJMOD}` and `$(KICAD8_3DMODEL_DIR)`.
//!
//! These functions work on text, so they serve files in memory too.

use std::borrow::Cow;

/// How often a variable may stand for a text with variables. More is one that names itself.
const MAX_ROUNDS: usize = 8;

/// `text` with every `${NAME}` and `$(NAME)` replaced by what `value` gives for it, which may have variables
/// itself. `None` when one is not known or needs more than eight rounds of expansion.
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
    let start = |s: &str| s.find("${").into_iter().chain(s.find("$(")).min();
    let mut text = text.to_owned();
    for _ in 0..MAX_ROUNDS {
        let mut out = String::new();
        let mut rest = text.as_str();
        let mut found = false;
        while let Some(at) = start(rest) {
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
    start(&text).is_none().then_some(text)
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
    }

    /// KT-PATHS-1.1
    #[test]
    fn the_eighth_expansion_can_finish_a_path() {
        let value = |name: &str| match name.parse::<usize>().ok()? {
            1 => Some("parts".to_owned()),
            n => Some(format!("$({})", n - 1)),
        };
        assert_eq!(expand("$(8)/x", value).as_deref(), Some("parts/x"));
        assert_eq!(expand("$(9)/x", value), None);
    }

    /// KT-PATHS-1.2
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
