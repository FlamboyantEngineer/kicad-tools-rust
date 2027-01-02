//! A small reader for KiCad's S-expression files.
//!
//! KiCad writes lists `( … )`, bare atoms (keywords and numbers) and double-quoted strings with
//! backslash escapes. This module turns a file into a tree of [`Node`]s and offers the lookups the
//! board and schematic readers need.
//!
//! ```
//! let root = kicad_tools::sexpr::parse("(net 1 \"GND\" (pad (at 1.5 -2)))").unwrap();
//! assert!(root.is("net"));
//! assert_eq!(root.arg_str(1), Some("GND"));
//! let pad = root.child("pad").unwrap();
//! assert_eq!(pad.child("at").unwrap().arg_f64(1), Some(-2.0));
//! ```
//!
//! Use it for what the model has no place for. Numbers keep KiCad's units and Y-down axis here;
//! [`crate::common`] converts them.

use std::borrow::Cow;
use std::fmt;

use ecad_model::Diagnostic;

/// One element of an S-expression. Atoms, and strings without escapes, borrow from the input
/// text, so reading a file allocates only for lists and escaped strings.
#[derive(Debug, Clone, PartialEq)]
pub enum Node<'a> {
    /// A parenthesised list.
    List(Vec<Node<'a>>),
    /// A bare word or number.
    Atom(&'a str),
    /// A quoted string, unescaped.
    Str(Cow<'a, str>),
}

/// A syntax error with its byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset in the input.
    pub offset: usize,
    /// What went wrong.
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "S-expression error at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// Parses the first S-expression in `input`.
///
/// # Errors
///
/// Returns an error for unbalanced parentheses, an unterminated string or an empty input.
pub fn parse(input: &str) -> Result<Node<'_>, ParseError> {
    let bytes = input.as_bytes();
    let mut pos = first_token(input);
    if pos >= bytes.len() {
        return Err(ParseError {
            offset: pos,
            message: "empty input".into(),
        });
    }
    parse_node(input, bytes, &mut pos, 0)
}

/// [`parse`], and the byte offset of the first thing after the expression that is neither blank
/// nor a comment.
pub(crate) fn parse_with_rest(input: &str) -> Result<(Node<'_>, Option<usize>), ParseError> {
    let mut pos = first_token(input);
    if pos >= input.len() {
        // The error for an empty input.
        return parse(input).map(|n| (n, None));
    }
    let node = parse_node(input, input.as_bytes(), &mut pos, 0)?;
    skip_ws(input.as_bytes(), &mut pos);
    Ok((node, (pos < input.len()).then_some(pos)))
}

/// Diagnostic code for the marks that Git leaves around the two versions of a place that it could not merge.
pub(crate) const MERGE_CONFLICT: &str = "kicad.file.merge-conflict";

/// Where the first unresolved Git conflict in `input` starts, if there is one.
///
/// Git puts the marks on lines of their own. Between lists they read as words that no reader looks at, so a file
/// with them can open and hold both versions of an item.
///
/// ```
/// let text = "(net\n<<<<<<< HEAD\n  (at 1 2)\n=======\n  (at 3 4)\n>>>>>>> other\n)";
/// assert_eq!(kicad_tools::sexpr::merge_conflict(text), Some(5));
/// assert_eq!(kicad_tools::sexpr::merge_conflict("(net (at 1 2))"), None);
/// ```
pub fn merge_conflict(input: &str) -> Option<usize> {
    // Only scan for quoted marks in files that might contain a conflict.
    if !input.contains("<<<<<<<") {
        return None;
    }
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut offset = input.len() - text.len();
    let (mut start, mut middle, mut quoted) = (None, false, false);
    for line in text.split_inclusive(['\r', '\n']) {
        let at = offset;
        offset += line.len();
        if !quoted {
            if line.trim_start_matches([' ', '\t']).starts_with('#') {
                continue;
            }
            let mark = |word: &str| {
                line.strip_prefix(word)
                    .is_some_and(|rest| rest.as_bytes().first().is_none_or(u8::is_ascii_whitespace))
            };
            // A branch label may itself contain a quote.
            if mark("<<<<<<<") {
                start = Some(at);
                middle = false;
                continue;
            }
            if start.is_some() && mark("=======") {
                middle = true;
                continue;
            }
            if middle && mark(">>>>>>>") {
                return start;
            }
        }
        let mut escaped = false;
        for byte in line.bytes() {
            match byte {
                _ if escaped => escaped = false,
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                _ => {}
            }
        }
    }
    None
}

/// Parses the file `name`. Text after its expression is not read, which `code` reports: it is
/// often a second document, or one that a stray `)` ended early. An unresolved Git conflict is reported too.
pub(crate) fn parse_file<'a>(
    name: &str,
    input: &'a str,
    code: &'static str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Node<'a>, ParseError> {
    let conflict = merge_conflict(input);
    let (node, rest) = parse_with_rest(input).map_err(|e| match conflict {
        Some(offset) => ParseError {
            offset,
            message: format!("unresolved Git conflict; {}", e.message),
        },
        None => e,
    })?;
    if let Some(offset) = conflict {
        let message = format!(
            "{name}: the file has an unresolved Git conflict, so it can hold two versions of an item"
        );
        diagnostics.push(
            Diagnostic::error(MERGE_CONFLICT, message)
                .in_file(name)
                .on_line(line_at(input, offset)),
        );
    }
    if let Some(offset) = rest {
        diagnostics.push(
            Diagnostic::error(
                code,
                format!(
                    "{name}: the text after the end of the document (byte {offset}) was not read"
                ),
            )
            .in_file(name)
            .on_line(line_at(input, offset)),
        );
    }
    Ok(node)
}

/// The line of a byte of `input`, counted from 1.
pub(crate) fn line_at(input: &str, offset: usize) -> u32 {
    let ends = input.get(..offset).unwrap_or(input).matches('\n').count();
    u32::try_from(ends).unwrap_or(u32::MAX).saturating_add(1)
}

/// Byte offset of the root expression in `input`.
pub(crate) fn root_start(input: &str) -> usize {
    first_token(input)
}

/// Keep byte offsets relative to the original file, including an optional UTF-8 BOM.
fn first_token(input: &str) -> usize {
    let mut pos = if input.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    skip_ws(input.as_bytes(), &mut pos);
    pos
}

/// Look ahead for the root keyword using the same lexer as the selected reader.
pub(crate) fn root_keyword(input: &str) -> &str {
    let bytes = input.as_bytes();
    let mut pos = first_token(input);
    if bytes.get(pos) != Some(&b'(') {
        return "";
    }
    pos += 1;
    skip_ws(bytes, &mut pos);
    atom(input, &mut pos)
}

/// The first word of a text that is not a list, cut at 40 characters: it says what the text is.
/// Empty for a list.
pub(crate) fn first_word(input: &str) -> String {
    let text = &input[first_token(input)..];
    if text.starts_with('(') {
        return String::new();
    }
    let word = text.split_whitespace().next().unwrap_or("");
    word.chars().take(40).collect()
}

/// The items directly inside the root list with their byte ranges in `input`. For editing a file while leaving the rest of its
/// text alone.
///
/// # Errors
///
/// The same as [`parse`].
pub(crate) fn root_lists(input: &str) -> Result<RootLists<'_>, ParseError> {
    let bytes = input.as_bytes();
    let mut pos = first_token(input);
    if bytes.get(pos) != Some(&b'(') {
        parse(input)?;
        return Err(ParseError {
            offset: pos,
            message: "expected a list".into(),
        });
    }
    pos += 1;
    let (mut lists, mut atoms) = (Vec::new(), Vec::new());
    loop {
        skip_ws(bytes, &mut pos);
        if bytes.get(pos) == Some(&b')') {
            return Ok(RootLists {
                lists,
                atoms,
                end: pos,
            });
        }
        let start = pos;
        let node = parse_node(input, bytes, &mut pos, 1)?;
        if matches!(node, Node::List(_)) {
            lists.push((start..pos, node));
        } else {
            atoms.push((start..pos, node));
        }
    }
}

/// What [`root_lists`] finds.
pub(crate) struct RootLists<'a> {
    /// Each list with its byte range.
    pub lists: Vec<(std::ops::Range<usize>, Node<'a>)>,
    /// Each atom and string with its byte range, the keyword first.
    pub atoms: Vec<(std::ops::Range<usize>, Node<'a>)>,
    /// Byte offset of the root list's closing parenthesis.
    pub end: usize,
}

fn atom<'a>(input: &'a str, pos: &mut usize) -> &'a str {
    let start = *pos;
    while let Some(&c) = input.as_bytes().get(*pos) {
        if c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'"') {
            break;
        }
        *pos += 1;
    }
    &input[start..*pos]
}

/// Skips whitespace and `#` comment lines (a `#` that is the first non-blank character of a
/// line comments out the rest of it, as in KiCad's lexer).
fn skip_ws(bytes: &[u8], pos: &mut usize) {
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'#' && starts_line(bytes, *pos) {
            while *pos < bytes.len() && !matches!(bytes[*pos], b'\r' | b'\n') {
                *pos += 1;
            }
        } else {
            return;
        }
    }
}

/// Whether only blanks precede `pos` on its line.
fn starts_line(bytes: &[u8], pos: usize) -> bool {
    let prefix = &bytes[..pos];
    prefix
        .strip_prefix("\u{feff}".as_bytes())
        .unwrap_or(prefix)
        .iter()
        .rev()
        .find(|&&b| b != b' ' && b != b'\t')
        .is_none_or(|&b| b == b'\n' || b == b'\r')
}

/// Deepest list nesting accepted. Real files stay far below it; the limit keeps the
/// recursive drop of a hostile tree from overflowing the stack.
const MAX_DEPTH: usize = 1_000;

/// Parses the node at `pos`, which lies inside `depth` lists.
fn parse_node<'a>(
    input: &'a str,
    bytes: &[u8],
    pos: &mut usize,
    depth: usize,
) -> Result<Node<'a>, ParseError> {
    // An explicit stack keeps deep files from overflowing the call stack.
    let mut stack: Vec<Vec<Node<'a>>> = Vec::new();
    loop {
        skip_ws(bytes, pos);
        if *pos >= bytes.len() {
            return Err(ParseError {
                offset: *pos,
                message: "unexpected end of input".into(),
            });
        }
        let node = match bytes[*pos] {
            b'(' => {
                if depth + stack.len() >= MAX_DEPTH {
                    return Err(ParseError {
                        offset: *pos,
                        message: format!("lists nested deeper than {MAX_DEPTH} levels"),
                    });
                }
                *pos += 1;
                stack.push(Vec::new());
                continue;
            }
            b')' => {
                *pos += 1;
                let Some(items) = stack.pop() else {
                    return Err(ParseError {
                        offset: *pos - 1,
                        message: "unbalanced ')'".into(),
                    });
                };
                Node::List(items)
            }
            b'"' => Node::Str(parse_string(input, bytes, pos)?),
            _ => {
                let word = atom(input, pos);
                if lacks_parenthesis(stack.last(), word) {
                    stack.push(vec![Node::Atom(word)]);
                    continue;
                }
                Node::Atom(word)
            }
        };
        match stack.last_mut() {
            Some(parent) => parent.push(node),
            None => return Ok(node),
        }
    }
}

/// Whether `word` opens a list although its `(` is not there. KiCad 9.0 wrote the teardrops of a pad or via as
/// `(teardrops … (curved_edges no)filter_ratio 0.9) (enabled yes) …)`, and every KiCad reads that. Taken
/// literally, each such pad ends its footprint early and the board after the first few parts is lost.
fn lacks_parenthesis(list: Option<&Vec<Node<'_>>>, word: &str) -> bool {
    word == "filter_ratio"
        && list.is_some_and(|items| matches!(items.first(), Some(Node::Atom("teardrops"))))
}

fn parse_string<'a>(
    input: &'a str,
    bytes: &[u8],
    pos: &mut usize,
) -> Result<Cow<'a, str>, ParseError> {
    let open = *pos;
    *pos += 1;
    // Most strings have no escapes: borrow them, and only build a copy at the first backslash.
    let mut out = String::new();
    let mut escaped = false;
    let mut run_start = *pos;
    while *pos < bytes.len() {
        match bytes[*pos] {
            b'"' => {
                let run = &input[run_start..*pos];
                *pos += 1;
                if !escaped {
                    return Ok(Cow::Borrowed(run));
                }
                out.push_str(run);
                return Ok(Cow::Owned(out));
            }
            b'\\' => {
                escaped = true;
                out.push_str(&input[run_start..*pos]);
                *pos += 1;
                if *pos < bytes.len() {
                    match bytes[*pos] {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'\\' => out.push('\\'),
                        b'"' => out.push('"'),
                        _ => {
                            // Keep unknown escapes verbatim; the char may be multi-byte.
                            let ch = input[*pos..].chars().next().unwrap_or('\\');
                            out.push('\\');
                            out.push(ch);
                            *pos += ch.len_utf8() - 1;
                        }
                    }
                    *pos += 1;
                }
                run_start = *pos;
            }
            _ => *pos += 1,
        }
    }
    Err(ParseError {
        offset: open,
        message: "unterminated string".into(),
    })
}

impl<'a> Node<'a> {
    /// The items of a list, or an empty slice for atoms and strings.
    pub fn items(&self) -> &[Node<'a>] {
        match self {
            Node::List(items) => items,
            _ => &[],
        }
    }

    /// The text of an atom or string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Node::Atom(s) => Some(s),
            Node::Str(s) => Some(s),
            Node::List(_) => None,
        }
    }

    /// The number in an atom or string. `nan` and infinities are not numbers here: KiCad never
    /// writes them, and they would poison every computation that follows.
    pub fn as_f64(&self) -> Option<f64> {
        self.as_str()?.parse().ok().filter(|v: &f64| v.is_finite())
    }

    /// Where in the memory of the parsed text this starts, or its first word does. `None` for a string with
    /// escapes and an empty list, which borrow nothing.
    pub(crate) fn address(&self) -> Option<usize> {
        match self {
            Node::Atom(text) | Node::Str(Cow::Borrowed(text)) => Some(text.as_ptr().addr()),
            Node::Str(Cow::Owned(_)) => None,
            Node::List(items) => items.first()?.address(),
        }
    }

    /// The keyword at the head of a list, such as `footprint` in `(footprint …)`.
    pub fn head(&self) -> Option<&str> {
        match self.items().first()? {
            Node::Atom(s) => Some(s),
            _ => None,
        }
    }

    /// Whether this is a list headed by `name`.
    pub fn is(&self, name: &str) -> bool {
        self.head() == Some(name)
    }

    /// The `i`-th item after the head.
    pub fn arg(&self, i: usize) -> Option<&Node<'a>> {
        self.items().get(i.checked_add(1)?)
    }

    /// The `i`-th item after the head as text.
    pub fn arg_str(&self, i: usize) -> Option<&str> {
        self.arg(i)?.as_str()
    }

    /// The `i`-th item after the head as a number.
    pub fn arg_f64(&self, i: usize) -> Option<f64> {
        self.arg(i)?.as_f64()
    }

    /// The first child list headed by `name`.
    pub fn child(&self, name: &str) -> Option<&Node<'a>> {
        self.items().iter().skip(1).find(|n| n.is(name))
    }

    /// Every child list headed by `name`.
    pub fn children<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s Node<'a>> + 's {
        self.items().iter().skip(1).filter(move |n| n.is(name))
    }

    /// Every child list.
    pub fn lists(&self) -> impl Iterator<Item = &Node<'a>> {
        self.items()
            .iter()
            .skip(1)
            .filter(|n| matches!(n, Node::List(_)))
    }

    /// The first argument of child `name` as text: `(name "value")` gives `value`.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.child(name)?.arg_str(0)
    }

    /// The first argument of child `name` as a number.
    pub fn number(&self, name: &str) -> Option<f64> {
        self.child(name)?.arg_f64(0)
    }

    /// Whether a flag is set, in any of KiCad's spellings: a bare atom `hide`, `(hide)`,
    /// `(hide yes)`, `(hide true)`. `(hide no)` and `(hide false)` are false.
    pub fn flag(&self, name: &str) -> bool {
        self.items().iter().skip(1).any(|n| match n {
            Node::Atom(a) => *a == name,
            Node::List(_) if n.is(name) => n.arg_str(0).is_none_or(|v| v != "no" && v != "false"),
            _ => false,
        })
    }

    /// Whether a bare atom equal to `word` appears among the arguments.
    pub fn has_atom(&self, word: &str) -> bool {
        self.items()
            .iter()
            .skip(1)
            .any(|n| matches!(n, Node::Atom(a) if *a == word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_lists_and_strings() {
        let n = parse(r#"(a (b 1 2.5) (c "x \"y\"") hide)"#).unwrap();
        assert_eq!(n.head(), Some("a"));
        assert_eq!(n.child("b").unwrap().arg_f64(1), Some(2.5));
        assert_eq!(n.value("c"), Some("x \"y\""));
        assert!(n.flag("hide"));
        assert!(!n.flag("missing"));
    }

    #[test]
    fn flag_spellings() {
        let n = parse("(t (hide yes) (dnp no) (locked false) (bold true))").unwrap();
        assert!(n.flag("hide"));
        assert!(!n.flag("dnp"));
        assert!(!n.flag("locked"));
        assert!(n.flag("bold"));
    }

    #[test]
    fn errors() {
        assert!(parse("(a (b)").is_err());
        assert!(parse("(a \"open)").is_err());
        assert!(parse("   ").is_err());
    }

    #[test]
    fn deep_nesting_is_an_error_not_an_abort() {
        let deep = "(".repeat(100_000);
        assert!(parse(&deep).is_err());
        let ok = format!("{}{}", "(a ".repeat(500), ")".repeat(500));
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn comment_lines_are_skipped() {
        let n = parse("# generated\n  # more\n(footprint \"X\" (layer \"F.Cu\"))").unwrap();
        assert_eq!(n.head(), Some("footprint"));
        // A `#` inside a line is part of an atom.
        let n = parse("(a b#c)").unwrap();
        assert_eq!(n.arg_str(0), Some("b#c"));
    }

    /// KT-SEXPR-1.8
    #[test]
    fn a_quoted_marker_or_a_comment_cannot_hide_a_conflict() {
        let conflict = "<<<<<<< HEAD\r\n(a)\r\n=======\r\n(b)\r\n>>>>>>> other";
        let quoted = format!("(text \"é\\\"\n{conflict}\n\")\n");
        for before in ["\u{feff}", "  # a lone \"\r", &quoted] {
            assert_eq!(
                merge_conflict(&format!("{before}{conflict}")),
                Some(before.len())
            );
        }
        for text in [
            "<<<<<<< HEAD\n(text \"\n=======\n\")\n>>>>>>> other",
            "<<<<<<< HEAD\n=======\n(text \"\n>>>>>>> other\n\")",
            "<<<<<<<< HEAD\n=======\n>>>>>>> other",
        ] {
            assert_eq!(merge_conflict(text), None, "{text}");
        }
    }

    #[test]
    fn non_finite_numbers_are_rejected() {
        let n = parse("(t nan inf -infinity NaN 1e400 2.5)").unwrap();
        for i in 0..5 {
            assert_eq!(n.arg_f64(i), None, "argument {i}");
        }
        assert_eq!(n.arg_f64(5), Some(2.5));
    }

    /// KT-SEXPR-1.7
    #[test]
    fn teardrops_of_kicad_9_lack_a_parenthesis() {
        let text = "(pad \"1\" (teardrops (max_width 2)\n(curved_edges no)filter_ratio 0.9)\n(enabled yes)) (uuid \"a\"))";
        let (pad, rest) = parse_with_rest(text).unwrap();
        assert_eq!(rest, None);
        assert_eq!(pad.value("uuid"), Some("a"));
        let teardrops = pad.child("teardrops").unwrap();
        assert_eq!(teardrops.number("filter_ratio"), Some(0.9));
        assert!(teardrops.flag("enabled"));
        // The ranges for editing a file still are those of the text.
        let lists = root_lists(text).unwrap().lists;
        assert_eq!(lists.len(), 2);
        assert!(text[lists[0].0.clone()].ends_with("(enabled yes))"));
        // Written in full it stays one list, and elsewhere the word is an atom.
        let n = parse("(teardrops (filter_ratio 0.9) (enabled yes))").unwrap();
        assert_eq!(n.items().len(), 3);
        assert_eq!(parse("(a filter_ratio 0.9)").unwrap().items().len(), 3);
    }

    #[test]
    fn utf8_text_survives() {
        let n = parse("(t \"Ω µF\")").unwrap();
        assert_eq!(n.arg_str(0), Some("Ω µF"));
    }
}
