//! The lexical layer shared by the RDF parsers: positions and error reporting, the terminals
//! common to N-Triples, N-Quads, Turtle and TriG (IRIs, blank node labels, strings, language
//! tags), and string interning.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use super::iri;
use super::term::{
    BaseDirection, Iri, Literal, MAX_NESTING, RDF_DIR_LANG_STRING, RDF_LANG_STRING, Term, Triple,
    is_language_tag,
};
use crate::error::{Error, Result};

/// Line (1-based), column (1-based, in characters) of byte offset `offset` of `text`.
pub(crate) fn position(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let b = &text.as_bytes()[..offset];
    let (mut line, mut start, mut i) = (1, 0, 0);
    while i < b.len() {
        match b[i] {
            b'\n' => {
                line += 1;
                start = i + 1;
            }
            b'\r' => {
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                line += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    (line, text[start..offset].chars().count() + 1)
}

/// A syntax error at byte `offset` of `text`.
pub(crate) fn syntax_error(text: &str, offset: usize, message: impl Into<String>) -> Error {
    let (line, column) = position(text, offset);
    Error::RdfSyntax {
        message: message.into(),
        line,
        column,
        offset: offset.min(text.len()),
    }
}

/// Checks that `bytes` are UTF-8 (the parsers skip a leading byte order mark).
pub(crate) fn decode(bytes: &[u8]) -> Result<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(e) => {
            let valid = e.valid_up_to();
            let text = std::str::from_utf8(&bytes[..valid]).expect("valid prefix");
            let (line, column) = position(text, valid);
            Err(Error::RdfSyntax {
                message: "the input is not valid UTF-8".into(),
                line,
                column,
                offset: valid,
            })
        }
    }
}

/// Shared strings: one allocation per distinct value. IRIs are only interned after they were
/// validated, so an interned IRI needs no second check.
#[derive(Default)]
pub(crate) struct Interner {
    set: HashSet<Arc<str>>,
}

impl Interner {
    pub(crate) fn get(&self, s: &str) -> Option<Arc<str>> {
        self.set.get(s).cloned()
    }

    pub(crate) fn intern(&mut self, s: &str) -> Arc<str> {
        if let Some(a) = self.set.get(s) {
            return a.clone();
        }
        let a: Arc<str> = s.into();
        self.set.insert(a.clone());
        a
    }
}

/// The number that `n` hexadecimal digits at byte `at` of `text` write, for the escapes `\uXXXX`
/// and `\UXXXXXXXX`; `None` if something else is there (`from_str_radix` alone would take a sign).
pub(crate) fn hex_digits(text: &str, at: usize, n: usize) -> Option<u32> {
    let digits = text.get(at..at + n)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// Why a text is no local name.
pub(crate) enum LocalNameError {
    /// `%` without two hexadecimal digits.
    Percent,
    /// `\` before a character that needs no escape, or at the end of the text.
    Escape(Option<char>),
}

/// Appends the `PN_LOCAL` at byte `start` of `text`, without the escapes of its punctuation, to `out`
/// and returns its end. It may be empty, and never ends with a `.` that is not escaped. An error
/// comes with its place.
pub(crate) fn local_name(
    text: &str,
    start: usize,
    out: &mut String,
) -> std::result::Result<usize, (usize, LocalNameError)> {
    const ESCAPED: &str = "_~.-!$&'()*+,;=/?#@%";
    let mut pos = start;
    // The end of the name so far, in the text and in `out`.
    let mut good = (start, out.len());
    while let Some(c) = text[pos..].chars().next() {
        match c {
            '%' => {
                if hex_digits(text, pos + 1, 2).is_none() {
                    return Err((pos, LocalNameError::Percent));
                }
                out.push_str(&text[pos..pos + 3]);
                pos += 3;
            }
            '\\' => {
                let escaped = text[pos + 1..].chars().next();
                let Some(e) = escaped.filter(|&e| ESCAPED.contains(e)) else {
                    return Err((pos, LocalNameError::Escape(escaped)));
                };
                out.push(e);
                pos += 2;
            }
            _ => {
                let ok = if pos == start {
                    iri::is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()
                } else {
                    iri::is_pn_chars(c) || c == ':' || c == '.'
                };
                if !ok {
                    break;
                }
                out.push(c);
                pos += c.len_utf8();
                if c == '.' {
                    continue;
                }
            }
        }
        good = (pos, out.len());
    }
    out.truncate(good.1);
    Ok(good.0)
}

/// A cursor over a document.
pub(crate) struct Lexer<'a> {
    pub(crate) text: &'a str,
    pub(crate) b: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(text: &'a str) -> Lexer<'a> {
        Lexer {
            text,
            b: text.as_bytes(),
            pos: 0,
        }
    }

    /// A lexer for a whole document: a leading byte order mark is skipped (positions still
    /// count it).
    pub(crate) fn document(text: &'a str) -> Lexer<'a> {
        let mut lx = Lexer::new(text);
        if text.starts_with('\u{FEFF}') {
            lx.pos = '\u{FEFF}'.len_utf8();
        }
        lx
    }

    #[inline]
    pub(crate) fn at_end(&self) -> bool {
        self.pos >= self.b.len()
    }

    #[inline]
    pub(crate) fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    #[inline]
    pub(crate) fn peek_at(&self, k: usize) -> Option<u8> {
        self.b.get(self.pos + k).copied()
    }

    #[inline]
    pub(crate) fn starts_with(&self, s: &str) -> bool {
        self.b[self.pos.min(self.b.len())..].starts_with(s.as_bytes())
    }

    /// The character at the cursor.
    pub(crate) fn peek_char(&self) -> Option<char> {
        self.text.get(self.pos..)?.chars().next()
    }

    pub(crate) fn error(&self, at: usize, message: impl Into<String>) -> Error {
        syntax_error(self.text, at, message)
    }

    /// Describes what the cursor points at, for error messages.
    pub(crate) fn found(&self) -> String {
        match self.peek_char() {
            None => "the end of the input".into(),
            Some(c) if c.is_control() || c == ' ' => format!("{:?}", c),
            Some(c) => {
                let rest = &self.text[self.pos..];
                let end = rest
                    .char_indices()
                    .take(12)
                    .take_while(|(_, c)| !c.is_whitespace())
                    .last()
                    .map_or(c.len_utf8(), |(i, c)| i + c.len_utf8());
                format!("{:?}", &rest[..end])
            }
        }
    }

    pub(crate) fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    /// `\u` or `\U` escape, with the cursor on the `u`/`U`.
    fn uchar(&mut self, escape_start: usize) -> Result<char> {
        let n = match self.peek() {
            Some(b'u') => 4,
            Some(b'U') => 8,
            _ => {
                return Err(self.error(escape_start, "invalid escape sequence"));
            }
        };
        let Some(code) = hex_digits(self.text, self.pos + 1, n) else {
            return Err(self.error(
                escape_start,
                format!(
                    "\\{} needs {n} hexadecimal digits",
                    char::from(self.b[self.pos])
                ),
            ));
        };
        let c = char::from_u32(code).ok_or_else(|| {
            self.error(
                escape_start,
                format!(
                    "escape \\{} is not a Unicode scalar value",
                    &self.text[self.pos..self.pos + 1 + n]
                ),
            )
        })?;
        self.pos += 1 + n;
        Ok(c)
    }

    /// `IRIREF` with the cursor on `<`: the characters between the brackets, unescaped.
    pub(crate) fn iriref(&mut self) -> Result<Cow<'a, str>> {
        let start = self.pos;
        self.pos += 1;
        let mut seg = self.pos;
        let mut owned: Option<String> = None;
        loop {
            match self.peek() {
                None => return Err(self.error(start, "unterminated IRI (missing '>')")),
                Some(b'>') => {
                    let tail = &self.text[seg..self.pos];
                    self.pos += 1;
                    return Ok(match owned {
                        Some(mut s) => {
                            s.push_str(tail);
                            Cow::Owned(s)
                        }
                        None => Cow::Borrowed(tail),
                    });
                }
                Some(b'\\') => {
                    let esc = self.pos;
                    let s = owned.get_or_insert_with(String::new);
                    s.push_str(&self.text[seg..esc]);
                    self.pos += 1;
                    let c = self.uchar(esc)?;
                    s.push(c);
                    seg = self.pos;
                }
                Some(c)
                    if c <= 0x20 || matches!(c, b'<' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`') =>
                {
                    return Err(self.error(
                        self.pos,
                        format!("character {:?} is not allowed in an IRI", char::from(c)),
                    ));
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// `BLANK_NODE_LABEL` with the cursor on `_`: the label (without `_:`).
    pub(crate) fn blank_node_label(&mut self) -> Result<&'a str> {
        let start = self.pos;
        if !self.starts_with("_:") {
            return Err(self.error(start, "expected a blank node label '_:...'"));
        }
        self.pos += 2;
        let first = self.pos;
        match self.peek_char() {
            Some(c) if iri::is_pn_chars_u(c) || c.is_ascii_digit() => self.pos += c.len_utf8(),
            _ => return Err(self.error(start, "invalid blank node label")),
        }
        let mut last_good = self.pos;
        while let Some(c) = self.peek_char() {
            if iri::is_pn_chars(c) {
                self.pos += c.len_utf8();
                last_good = self.pos;
            } else if c == '.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        // A label never ends with '.': trailing dots belong to what follows.
        self.pos = last_good;
        Ok(&self.text[first..last_good])
    }

    /// A quoted string with the cursor on its opening quote. N-Triples accepts only
    /// `STRING_LITERAL_QUOTE`; Turtle also the single-quoted and long forms.
    pub(crate) fn string(&mut self, turtle: bool) -> Result<Cow<'a, str>> {
        let start = self.pos;
        let q = self.b[start];
        if q != b'"' && !(turtle && q == b'\'') {
            return Err(self.error(start, "expected a string"));
        }
        let long = turtle && self.b.get(start + 1) == Some(&q) && self.b.get(start + 2) == Some(&q);
        self.pos += if long { 3 } else { 1 };
        let mut seg = self.pos;
        let mut owned: Option<String> = None;
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error(start, "unterminated string"));
            };
            if c == q {
                if !long {
                    let tail = &self.text[seg..self.pos];
                    self.pos += 1;
                    return Ok(finish(owned, tail));
                }
                if self.b.get(self.pos + 1) == Some(&q) && self.b.get(self.pos + 2) == Some(&q) {
                    let tail = &self.text[seg..self.pos];
                    self.pos += 3;
                    return Ok(finish(owned, tail));
                }
                self.pos += 1;
            } else if c == b'\\' {
                let esc = self.pos;
                let s = owned.get_or_insert_with(String::new);
                s.push_str(&self.text[seg..esc]);
                self.pos += 1;
                let decoded = match self.peek() {
                    Some(b't') => '\t',
                    Some(b'b') => '\u{8}',
                    Some(b'n') => '\n',
                    Some(b'r') => '\r',
                    Some(b'f') => '\u{C}',
                    Some(b'"') => '"',
                    Some(b'\'') => '\'',
                    Some(b'\\') => '\\',
                    Some(b'u' | b'U') => {
                        let ch = self.uchar(esc)?;
                        s.push(ch);
                        seg = self.pos;
                        continue;
                    }
                    _ => return Err(self.error(esc, "invalid escape sequence in a string")),
                };
                self.pos += 1;
                s.push(decoded);
                seg = self.pos;
            } else if !long && (c == b'\n' || c == b'\r') {
                return Err(self.error(
                    self.pos,
                    "line break in a string (write it as \\n or \\r, or use a long string)",
                ));
            } else {
                self.pos += 1;
            }
        }
    }

    /// `LANG_DIR` with the cursor on `@`: the language tag (lower case) and the direction.
    pub(crate) fn lang_dir(&mut self) -> Result<(String, Option<BaseDirection>)> {
        let start = self.pos;
        self.pos += 1;
        let alpha_run = |lx: &mut Lexer<'_>, alnum: bool| {
            let s = lx.pos;
            while lx
                .peek()
                .is_some_and(|b| b.is_ascii_alphabetic() || (alnum && b.is_ascii_digit()))
            {
                lx.pos += 1;
            }
            lx.pos > s
        };
        if !alpha_run(self, false) {
            return Err(self.error(start, "expected a language tag after '@'"));
        }
        loop {
            if self.peek() == Some(b'-')
                && self.peek_at(1).is_some_and(|b| b.is_ascii_alphanumeric())
            {
                self.pos += 1;
                alpha_run(self, true);
            } else {
                break;
            }
        }
        let tag_end = self.pos;
        let mut direction = None;
        if self.starts_with("--") && self.peek_at(2).is_some_and(|b| b.is_ascii_alphabetic()) {
            self.pos += 2;
            let d = self.pos;
            alpha_run(self, false);
            direction = Some(
                BaseDirection::parse(&self.text[d..self.pos]).ok_or_else(|| {
                    self.error(
                        d,
                        format!(
                            "the initial text direction must be 'ltr' or 'rtl', not {:?}",
                            &self.text[d..self.pos]
                        ),
                    )
                })?,
            );
        }
        let tag = &self.text[start + 1..tag_end];
        if !is_language_tag(tag) {
            return Err(self.error(
                start,
                format!("{tag:?} is not a well-formed language tag (BCP 47)"),
            ));
        }
        Ok((tag.to_ascii_lowercase(), direction))
    }

    /// An absolute IRI from the text of an `IRIREF`, interned. N-Triples and N-Quads do not
    /// resolve references, so the IRI must be absolute.
    pub(crate) fn absolute_iri(
        &self,
        raw: &str,
        at: usize,
        iris: &mut Interner,
    ) -> Result<Arc<str>> {
        if let Some(a) = iris.get(raw) {
            return Ok(a);
        }
        if !iri::is_absolute(raw) {
            let why = if iri::is_reference(raw) {
                "relative IRI references are not allowed here"
            } else {
                "not a valid IRI"
            };
            return Err(self.error(at, format!("<{raw}>: {why}")));
        }
        Ok(iris.intern(raw))
    }

    /// One N-Triples term at the cursor (an IRI, a blank node, a literal or a triple term;
    /// spaces and tabs are allowed between the parts of a triple term). `depth` counts the
    /// enclosing triple terms.
    pub(crate) fn nt_term(&mut self, depth: usize) -> Result<Term> {
        let mut iris = Interner::default();
        self.nt_term_with(depth, &mut iris)
    }

    pub(crate) fn nt_term_with(&mut self, depth: usize, iris: &mut Interner) -> Result<Term> {
        let start = self.pos;
        match self.peek() {
            Some(b'<') if self.starts_with("<<(") => self.nt_triple_term(depth, iris),
            Some(b'<') => {
                if self.starts_with("<<") {
                    return Err(self.error(
                        start,
                        "reified triples '<< ... >>' are Turtle and TriG syntax; N-Triples and \
                         N-Quads have triple terms '<<( ... )>>'",
                    ));
                }
                let raw = self.iriref()?;
                Ok(Term::iri_unchecked(self.absolute_iri(&raw, start, iris)?))
            }
            Some(b'_') => {
                let label = self.blank_node_label()?;
                Ok(Term::blank_unchecked(label.into()))
            }
            Some(b'"') => self.nt_literal(iris),
            _ => Err(self.error(
                start,
                format!("expected an RDF term, found {}", self.found()),
            )),
        }
    }

    fn nt_literal(&mut self, iris: &mut Interner) -> Result<Term> {
        let lexical = self.string(false)?;
        self.skip_spaces();
        if self.starts_with("^^") {
            self.pos += 2;
            self.skip_spaces();
            let at = self.pos;
            if self.peek() != Some(b'<') {
                return Err(self.error(at, "expected a datatype IRI after '^^'"));
            }
            let raw = self.iriref()?;
            let dt = self.absolute_iri(&raw, at, iris)?;
            if &*dt == RDF_LANG_STRING || &*dt == RDF_DIR_LANG_STRING {
                return Err(self.error(
                    at,
                    format!("a literal of datatype <{dt}> needs a language tag"),
                ));
            }
            return Ok(Term::Literal(Literal::unchecked(
                lexical.into(),
                Some(dt),
                None,
                None,
            )));
        }
        if self.peek() == Some(b'@') {
            let (tag, dir) = self.lang_dir()?;
            return Ok(Term::Literal(Literal::unchecked(
                lexical.into(),
                None,
                Some(tag.into()),
                dir,
            )));
        }
        Ok(Term::Literal(Literal::unchecked(
            lexical.into(),
            None,
            None,
            None,
        )))
    }

    fn nt_triple_term(&mut self, depth: usize, iris: &mut Interner) -> Result<Term> {
        let start = self.pos;
        if depth >= MAX_NESTING {
            return Err(self.error(
                start,
                format!("triple terms are nested more than {MAX_NESTING} levels deep"),
            ));
        }
        self.pos += 3;
        self.skip_spaces();
        let s_at = self.pos;
        let subject = self.nt_term_with(depth + 1, iris)?;
        if !subject.is_resource() {
            return Err(self.error(
                s_at,
                "the subject of a triple term must be an IRI or a blank node",
            ));
        }
        self.skip_spaces();
        let p_at = self.pos;
        if self.peek() != Some(b'<') || self.starts_with("<<") {
            return Err(self.error(p_at, "expected a predicate IRI"));
        }
        let raw = self.iriref()?;
        let predicate = self.absolute_iri(&raw, p_at, iris)?;
        self.skip_spaces();
        let object = self.nt_term_with(depth + 1, iris)?;
        self.skip_spaces();
        if !self.starts_with(")>>") {
            return Err(self.error(
                self.pos,
                format!(
                    "expected ')>>' to close the triple term, found {}",
                    self.found()
                ),
            ));
        }
        self.pos += 3;
        Ok(Term::Triple(Arc::new(Triple::unchecked(
            subject,
            Iri::unchecked(predicate),
            object,
        ))))
    }
}

fn finish<'a>(owned: Option<String>, tail: &'a str) -> Cow<'a, str> {
    match owned {
        Some(mut s) => {
            s.push_str(tail);
            Cow::Owned(s)
        }
        None => Cow::Borrowed(tail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_lines_and_characters() {
        let text = "ab\ncé\r\nx\rq";
        assert_eq!(position(text, 0), (1, 1));
        assert_eq!(position(text, 2), (1, 3));
        assert_eq!(position(text, 3), (2, 1));
        assert_eq!(position(text, 6), (2, 3)); // after 'é' (two bytes)
        assert_eq!(position(text, 8), (3, 1));
        assert_eq!(position(text, 10), (4, 1));
        assert_eq!(position(text, 5), (2, 2)); // inside 'é': start of the character
    }

    #[test]
    fn invalid_utf8_is_located() {
        let e = decode(b"<a> <b>\n\"\xff\"").unwrap_err();
        assert!(
            matches!(
                e,
                Error::RdfSyntax {
                    line: 2,
                    column: 2,
                    offset: 9,
                    ..
                }
            ),
            "{e:?}"
        );
        // A byte order mark is skipped, and positions count it.
        let mut lx = Lexer::document("\u{FEFF}<x>");
        assert_eq!((lx.pos, lx.iriref().unwrap().as_ref()), (3, "x"));
    }
}
