//! A small JSON reader for `.kicad_pro` project files: just enough to look up settings by path.

/// One JSON value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// Deepest nesting accepted; project files stay far below it.
const MAX_DEPTH: usize = 256;

impl Json {
    /// Parses a whole document. `None` when the text is not valid JSON.
    pub(crate) fn parse(text: &str) -> Option<Json> {
        let mut p = Parser {
            bytes: text.strip_prefix('\u{feff}').unwrap_or(text).as_bytes(),
            pos: 0,
        };
        let value = p.value(0)?;
        p.ws();
        (p.pos == p.bytes.len()).then_some(value)
    }

    /// The member `key` of an object; of a repeated key the last one, as JSON readers commonly do.
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(members) => members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Follows a path of object keys.
    pub(crate) fn path(&self, keys: &[&str]) -> Option<&Json> {
        keys.iter().try_fold(self, |v, k| v.get(k))
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn members(&self) -> &[(String, Json)] {
        match self {
            Json::Object(members) => members,
            _ => &[],
        }
    }

    pub(crate) fn as_array(&self) -> &[Json] {
        match self {
            Json::Array(items) => items,
            _ => &[],
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        self.ws();
        if self.bytes.get(self.pos) == Some(&b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn literal(&mut self, word: &[u8], value: Json) -> Option<Json> {
        self.bytes[self.pos..].starts_with(word).then(|| {
            self.pos += word.len();
            value
        })
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.ws();
        match *self.bytes.get(self.pos)? {
            b'{' => {
                self.pos += 1;
                let mut members = Vec::new();
                if self.eat(b'}') {
                    return Some(Json::Object(members));
                }
                loop {
                    self.ws();
                    let key = self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    members.push((key, self.value(depth + 1)?));
                    if self.eat(b'}') {
                        return Some(Json::Object(members));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.eat(b']') {
                    return Some(Json::Array(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    if self.eat(b']') {
                        return Some(Json::Array(items));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'"' => self.string().map(Json::String),
            b't' => self.literal(b"true", Json::Bool(true)),
            b'f' => self.literal(b"false", Json::Bool(false)),
            b'n' => self.literal(b"null", Json::Null),
            _ => self.number().map(Json::Number),
        }
    }

    /// JSON requires a whole part, no leading plus or redundant zero, and at
    /// least one digit after either a decimal point or an exponent marker.
    fn number(&mut self) -> Option<f64> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        if self.bytes.get(self.pos) == Some(&b'0') {
            self.pos += 1;
        } else {
            self.digits()?;
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            self.digits()?;
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'-' | b'+')) {
                self.pos += 1;
            }
            self.digits()?;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        text.parse::<f64>().ok().filter(|v| v.is_finite())
    }

    fn digits(&mut self) -> Option<()> {
        let start = self.pos;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        (self.pos > start).then_some(())
    }

    fn string(&mut self) -> Option<String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let c = *self.bytes.get(self.pos)?;
            self.pos += 1;
            match c {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let mut code = self.hex4()?;
                            if (0xD800..0xDC00).contains(&code)
                                && self.bytes[self.pos..].starts_with(b"\\u")
                            {
                                // Only a low surrogate pairs up; anything else is decoded on
                                // its own after a replacement character.
                                let at = self.pos;
                                self.pos += 2;
                                let low = self.hex4()?;
                                if (0xDC00..0xE000).contains(&low) {
                                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                } else {
                                    self.pos = at;
                                }
                            }
                            char::from_u32(code).unwrap_or('\u{fffd}')
                        }
                        b'"' | b'\\' | b'/' => char::from(e),
                        _ => return None,
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return None,
                _ => out.push(c),
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.pos..self.pos + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.pos += 4;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KC5 (round 3): a high surrogate followed by an escape that is not a low surrogate.
    #[test]
    fn unpaired_surrogates_become_replacement_characters() {
        let j =
            Json::parse(r#"{"a": "\uD800\u0041", "b": "\uDBFF\uFFFF", "c": "\uD800x"}"#).unwrap();
        assert_eq!(j.get("a").and_then(Json::as_str), Some("\u{fffd}A"));
        assert_eq!(j.get("b").and_then(Json::as_str), Some("\u{fffd}\u{ffff}"));
        assert_eq!(j.get("c").and_then(Json::as_str), Some("\u{fffd}x"));
    }

    #[test]
    fn project_json_rejects_non_json_tokens_and_unescaped_controls() {
        for text in [
            "+1",
            "01",
            "-01",
            ".5",
            "1.",
            "1.e1",
            "1e+",
            r#""\q""#,
            r#""\u+123""#,
            "\"raw\nline\"",
            "[0,\u{000c}1]",
        ] {
            assert!(Json::parse(text).is_none(), "{text:?}");
        }
        assert!(Json::parse("\u{feff}[-0, 0.1e-2, -2E+3, \"a\\/b\"]").is_some());
    }

    #[test]
    fn reads_nested_values_and_escapes() {
        let j = Json::parse(
            r#"{"a": {"b": [1, 2.5e1, true, null]}, "s": "x\"\u00e9\ud83d\ude00", "e": {}}"#,
        )
        .unwrap();
        assert_eq!(j.path(&["a", "b"]).unwrap().as_array().len(), 4);
        assert_eq!(
            j.path(&["a", "b"]).unwrap().as_array()[1].as_f64(),
            Some(25.0)
        );
        assert_eq!(j.get("s").unwrap().as_str(), Some("x\"é😀"));
        assert!(Json::parse("{\"a\": 1,}").is_none());
        assert!(Json::parse(&"[".repeat(10_000)).is_none());
    }

    /// KC8-7: the last value of a repeated key counts.
    #[test]
    fn the_last_of_repeated_keys_counts() {
        let json = Json::parse(r#"{"a":{"b":1},"a":{"b":2,"b":3}}"#).unwrap();
        let found = json.path(&["a", "b"]).and_then(Json::as_f64);
        assert_eq!(found, Some(3.0));
    }
}
