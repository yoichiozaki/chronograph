//! RFC 8259 with unique keys (JSON-LD 1.1 §9), source locations and unconverted
//! numbers. A scoped or remote context can retain a subtree without copying it.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;

use super::super::lex::{hex_digits, syntax_error};
use crate::{Error, Result, cancel};

pub(crate) type Object = BTreeMap<String, Json>;
pub(super) const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub(crate) struct Json {
    pub at: usize,
    /// Start of the key for members of an object, otherwise `at`.
    pub key_at: usize,
    pub size: usize,
    pub value: Value,
}

// Positions are not part of the definition of a protected term.
impl PartialEq for Json {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    Number(Rc<str>),
    Str(Rc<str>),
    Array(Rc<[Json]>),
    Object(Rc<Object>),
}

impl Json {
    pub fn string(&self) -> Option<&str> {
        match &self.value {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn boolean(&self) -> Option<bool> {
        match self.value {
            Value::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn object(&self) -> Option<&Object> {
        match &self.value {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn items(&self) -> &[Self] {
        match &self.value {
            Value::Array(items) => items,
            _ => std::slice::from_ref(self),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self.value, Value::Null)
    }

    pub fn fits(&self, levels: usize) -> bool {
        cancel::poll();
        match &self.value {
            Value::Object(map) => levels > 0 && map.values().all(|item| item.fits(levels - 1)),
            Value::Array(items) => levels > 0 && items.iter().all(|item| item.fits(levels - 1)),
            _ => true,
        }
    }

    /// RFC 8785. Numeric conversion here, unlike RDF integer conversion, is
    /// always through binary64. Sorting is by *unescaped UTF-16* code units.
    pub fn canonical(&self, out: &mut String) -> Result<()> {
        cancel::poll();
        match &self.value {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(s) => {
                let Some(x) = finite(s) else {
                    return Err(Error::InvalidArgument(
                        "invalid JSON literal: number outside the finite binary64 range".into(),
                    ));
                };
                out.push_str(&number(x));
            }
            Value::Str(s) => quote(s, out),
            Value::Array(items) => {
                out.push('[');
                for (i, j) in items.iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    j.canonical(out)?;
                }
                out.push(']');
            }
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                cancel::sort_by(&mut entries, |a, b| {
                    a.0.encode_utf16().cmp(b.0.encode_utf16())
                });
                out.push('{');
                for (i, (key, j)) in entries.into_iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    quote(key, out);
                    out.push(':');
                    j.canonical(out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }
}

/// Appends the string `s` in the form of JCS (RFC 8785).
pub(super) fn quote(s: &str, out: &mut String) {
    quote_with(s, &[('\u{8}', "\\b"), ('\u{c}', "\\f")], out);
}

/// Appends the string `s`, with `escapes` for characters whose form is not the same everywhere.
pub(crate) fn quote_with(s: &str, escapes: &[(char, &str)], out: &mut String) {
    out.push('"');
    for c in s.chars() {
        cancel::poll();
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => match escapes.iter().find(|(special, _)| *special == c) {
                Some((_, escape)) => out.push_str(escape),
                None if c < ' ' => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                None => out.push(c),
            },
        }
    }
    out.push('"');
}

pub(super) fn finite(s: &str) -> Option<f64> {
    s.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// ECMAScript Number::toString for a finite value, including its choice of
/// exponent range, sign of zero and even last digit on a tie.
pub(super) fn number(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let shortest = format!("{x:e}");
    let precision = shortest
        .split_once('e')
        .and_then(|(m, _)| m.split_once('.'))
        .map_or(0, |(_, fraction)| fraction.len());
    // Shortest formatting in Rust rounds a halfway case away from zero.
    // Explicit precision rounds to even; ask for exactly the same digit count.
    let rounded = format!("{x:.precision$e}");
    let sci = if rounded.parse::<f64>().ok() == Some(x) {
        rounded
    } else {
        shortest
    };
    let Some((m, e)) = sci.split_once('e') else {
        return sci;
    };
    let exponent = e.parse::<i32>().unwrap_or_default();
    if !(-6..=20).contains(&exponent) {
        return format!("{m}e{exponent:+}");
    }
    let mut result = if x < 0.0 {
        String::from("-")
    } else {
        String::new()
    };
    let digits = m.trim_start_matches('-').replace('.', "");
    if exponent < 0 {
        result.push_str("0.");
        result.push_str(&"0".repeat((-1 - exponent) as usize));
        result.push_str(&digits);
    } else {
        let k = exponent as usize + 1;
        if k >= digits.len() {
            result.push_str(&digits);
            result.push_str(&"0".repeat(k - digits.len()));
        } else {
            result.push_str(&digits[..k]);
            result.push('.');
            result.push_str(&digits[k..]);
        }
    }
    result
}

pub(super) fn parse(text: &str) -> Result<Json> {
    parse_as("JSON-LD", text, MAX_DEPTH)
}

/// A document of the SPARQL results format, which may nest deeper.
pub(crate) fn parse_results(text: &str, max_depth: usize) -> Result<Json> {
    parse_as("JSON", text, max_depth)
}

fn parse_as(name: &'static str, text: &str, max_depth: usize) -> Result<Json> {
    let mut p = Reader {
        name,
        max_depth,
        text,
        bytes: text.as_bytes(),
        pos: if text.starts_with('\u{feff}') { 3 } else { 0 },
    };
    let value = p.value(0)?;
    p.space();
    if p.peek().is_some() {
        return Err(p.error("trailing content"));
    }
    Ok(value)
}

struct Reader<'a> {
    name: &'static str,
    max_depth: usize,
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn error(&self, message: &str) -> Error {
        syntax_error(self.text, self.pos, format!("invalid JSON: {message}"))
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.peek() != Some(byte) {
            return false;
        }
        self.pos += 1;
        true
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\r' | b'\n' | b'\t')) {
            cancel::poll();
            self.pos += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        cancel::poll();
        self.space();
        let at = self.pos;
        let value = match self.peek() {
            Some(b'{' | b'[') if depth >= self.max_depth => {
                let levels = self.max_depth;
                return Err(self.error(&format!("nesting deeper than {levels} levels")));
            }
            Some(b'{') => self.object(depth + 1)?,
            Some(b'[') => self.array(depth + 1)?,
            Some(b'"') => Value::Str(self.string()?.into()),
            Some(b'0'..=b'9' | b'-') => self.number()?,
            Some(b't' | b'f' | b'n') => {
                let (word, value) = match self.bytes[self.pos] {
                    b't' => ("true", Value::Bool(true)),
                    b'f' => ("false", Value::Bool(false)),
                    _ => ("null", Value::Null),
                };
                for b in word.bytes() {
                    if !self.take(b) {
                        return Err(self.error("invalid literal"));
                    }
                }
                value
            }
            _ => return Err(self.error("expected a value")),
        };
        Ok(Json {
            at,
            key_at: at,
            size: self.pos - at,
            value,
        })
    }

    fn array(&mut self, depth: usize) -> Result<Value> {
        self.pos += 1;
        self.space();
        let mut array = Vec::new();
        if !self.take(b']') {
            loop {
                array.push(self.value(depth)?);
                self.space();
                if self.take(b']') {
                    break;
                }
                if !self.take(b',') {
                    return Err(self.error("expected ',' or ']'"));
                }
            }
        }
        Ok(Value::Array(array.into()))
    }

    fn object(&mut self, depth: usize) -> Result<Value> {
        self.pos += 1;
        self.space();
        let mut map = Object::new();
        if !self.take(b'}') {
            loop {
                self.space();
                let at = self.pos;
                if self.peek() != Some(b'"') {
                    return Err(self.error("expected a string key"));
                }
                let key = self.string()?.into_owned();
                let std::collections::btree_map::Entry::Vacant(slot) = map.entry(key) else {
                    return Err(syntax_error(
                        self.text,
                        at,
                        format!("invalid {}: duplicate key", self.name),
                    ));
                };
                self.space();
                if !self.take(b':') {
                    return Err(self.error("expected ':'"));
                }
                let mut value = self.value(depth)?;
                value.key_at = at;
                slot.insert(value);
                self.space();
                if self.take(b'}') {
                    break;
                }
                if !self.take(b',') {
                    return Err(self.error("expected ',' or '}'"));
                }
            }
        }
        Ok(Value::Object(Rc::new(map)))
    }

    fn string(&mut self) -> Result<Cow<'a, str>> {
        self.pos += 1;
        let mut out = Cow::Borrowed("");
        loop {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < b' ' {
                    break;
                }
                cancel::poll();
                self.pos += 1;
            }
            // All stops above are ASCII, hence on a character boundary. (Nothing is copied if there is only
            // one piece.)
            out += &self.text[start..self.pos];
            if self.take(b'"') {
                return Ok(out);
            }
            if !self.take(b'\\') {
                return Err(self.error("control character or unterminated string"));
            }
            let c = match self.peek() {
                Some(b @ (b'"' | b'\\' | b'/')) => char::from(b),
                Some(b'b') => '\u{8}',
                Some(b'f') => '\u{c}',
                Some(b'n') => '\n',
                Some(b'r') => '\r',
                Some(b't') => '\t',
                Some(b'u') => {
                    self.pos += 1;
                    let hi = self.hex4()?;
                    let code = if (0xd800..0xdc00).contains(&hi) {
                        if !self.take(b'\\') || !self.take(b'u') {
                            return Err(self.error("unpaired surrogate"));
                        }
                        let lo = self.hex4()?;
                        if !(0xdc00..0xe000).contains(&lo) {
                            return Err(self.error("unpaired surrogate"));
                        }
                        0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
                    } else {
                        hi
                    };
                    let c = char::from_u32(code).ok_or_else(|| self.error("unpaired surrogate"))?;
                    out.to_mut().push(c);
                    continue;
                }
                _ => return Err(self.error("invalid escape")),
            };
            self.pos += 1;
            out.to_mut().push(c);
        }
    }

    /// The number of four hexadecimal digits. An error is at the first byte that is none.
    fn hex4(&mut self) -> Result<u32> {
        let code = hex_digits(self.text, self.pos, 4);
        let digits = self.bytes[self.pos..].iter().take(4);
        self.pos += digits.take_while(|b| b.is_ascii_hexdigit()).count();
        code.ok_or_else(|| self.error("invalid Unicode escape"))
    }

    fn digits(&mut self) -> Result<()> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            cancel::poll();
            self.pos += 1;
        }
        if self.pos == start {
            return Err(self.error("expected digit"));
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value> {
        let start = self.pos;
        self.take(b'-');
        if !self.take(b'0') {
            self.digits()?;
        }
        if self.take(b'.') {
            self.digits()?;
        }
        if self.take(b'e') || self.take(b'E') {
            if !self.take(b'+') {
                self.take(b'-');
            }
            self.digits()?;
        }
        Ok(Value::Number(self.text[start..self.pos].into()))
    }
}
