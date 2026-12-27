//! How a caller names parts: by reference, by identifier or by a pattern.

use super::super::ApiError;

/// Whether `text` fits a pattern with `*` and `?`, or holds it when it has neither; case does not
/// count.
pub(in super::super) fn fits(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());
    if !pattern.contains(['*', '?']) {
        return text.contains(&pattern);
    }
    let (p, t): (Vec<_>, Vec<_>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    // The last star, and where in the text its part ends so far.
    let mut star = None;
    while j < t.len() {
        if p.get(i) == Some(&'*') {
            star = Some((i, j));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == '?' || *c == t[j]) {
            i += 1;
            j += 1;
        } else if let Some((at, end)) = star {
            star = Some((at, end + 1));
            i = at + 1;
            j = end + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The places in `all` of what `name` names, where `all` gives references with identifiers. A reference
/// that is there is no pattern, such as the `R?` and `REF**` of parts without a number.
pub(in super::super) fn named<'a>(
    all: impl Iterator<Item = (&'a str, &'a str)>,
    name: &str,
) -> Vec<usize> {
    let is_pattern = name.contains(['*', '?']);
    let (mut same, mut like) = (Vec::new(), Vec::new());
    for (at, (reference, id)) in all.enumerate() {
        if reference == name || id == name {
            same.push(at);
        } else if is_pattern && fits(name, reference) {
            like.push(at);
        }
    }
    if same.is_empty() { like } else { same }
}

/// Says that `name` is to name one of `things` and names several.
pub(in super::super) fn several(things: &str, name: &str, ids: &[&str]) -> ApiError {
    ApiError::Invalid(format!(
        "{} {things} are called {name}; give an id: {}",
        ids.len(),
        ids.join(", ")
    ))
}
