//! The SPARQL 1.1 grammar (section 19): a tokenizer and a recursive-descent parser for queries
//! and update requests. Errors are [`Error::QuerySyntax`] with the byte offset of the problem.

use std::collections::HashMap;

use super::ast::*;
use crate::error::{Error, Result};
use crate::rdf::iri::{self, is_pn_chars, is_pn_chars_base, is_pn_chars_u};
use crate::rdf::xsd;
use crate::rdf::{Iri, Literal, RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term, is_language_tag};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// `<...>`, escapes decoded, not yet resolved.
    Iri(String),
    /// A prefixed name: prefix and local part (escapes decoded).
    PName(String, String),
    /// `_:label`.
    Blank(String),
    /// `?name` or `$name`.
    Var(String),
    /// `@tag` (without the `@`).
    LangTag(String),
    /// A numeric literal: its datatype and lexical form (with its sign).
    Number(&'static str, String),
    /// A string literal, escapes decoded.
    Str(String),
    /// A keyword or a bare name.
    Word(String),
    /// Punctuation and operators.
    P(&'static str),
    /// `( )`.
    Nil,
    /// `[ ]`.
    Anon,
    Eof,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Iri(i) => format!("<{i}>"),
        Tok::PName(p, l) => format!("{p}:{l}"),
        Tok::Blank(b) => format!("_:{b}"),
        Tok::Var(v) => format!("?{v}"),
        Tok::LangTag(l) => format!("@{l}"),
        Tok::Number(_, n) => n.clone(),
        Tok::Str(s) => format!("{s:?}"),
        Tok::Word(w) => w.clone(),
        Tok::P(p) => format!("'{p}'"),
        Tok::Nil => "'()'".into(),
        Tok::Anon => "'[]'".into(),
        Tok::Eof => "the end of the text".into(),
    }
}

fn is_varname_start(c: char) -> bool {
    is_pn_chars_u(c) || c.is_ascii_digit()
}

fn is_varname_char(c: char) -> bool {
    is_pn_chars_u(c)
        || c.is_ascii_digit()
        || c == '\u{B7}'
        || ('\u{300}'..='\u{36F}').contains(&c)
        || ('\u{203F}'..='\u{2040}').contains(&c)
}

/// How blank nodes are read in the current context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlankMode {
    /// Graph patterns: blank nodes are hidden variables.
    Pattern,
    /// Templates: blank nodes are template blank nodes (fresh for every solution).
    Template,
    /// `INSERT DATA`: fresh blank nodes, whose labels one request may use in one operation only.
    Data,
    /// `DELETE DATA`, `DELETE WHERE` and `DELETE` templates: blank nodes are errors.
    Forbidden,
}

/// How variables are read in the current context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VarMode {
    Allowed,
    /// `INSERT DATA` / `DELETE DATA`: ground quads only.
    Forbidden,
}

pub(crate) struct Parser<'a> {
    text: &'a str,
    pos: usize,
    tok: Tok,
    start: usize,
    base: Option<String>,
    prefixes: HashMap<String, String>,
    anon: usize,
    /// The basic graph pattern each blank node label of a graph pattern was used in.
    labels: HashMap<String, usize>,
    /// The operation each blank node label of a template or of `INSERT DATA` was used in.
    template_labels: HashMap<String, usize>,
    /// The current basic graph pattern, and the last one allocated.
    scope: usize,
    next_scope: usize,
    /// The current operation of an update request.
    op: usize,
    blank_mode: BlankMode,
    var_mode: VarMode,
    /// Whether aggregates are allowed in the current expression.
    aggregates: bool,
}

/// Parses a query. `base` is the base IRI of relative references (before any `BASE`).
pub(crate) fn parse_query(text: &str, base: Option<&str>) -> Result<Query> {
    let mut p = Parser::new(text, base)?;
    p.prologue()?;
    let mut q = p.query()?;
    p.expect_eof()?;
    q.base = p.base.clone();
    Ok(q)
}

/// Parses an update request; also returns the base IRI after the last prologue.
pub(crate) fn parse_update(
    text: &str,
    base: Option<&str>,
) -> Result<(Vec<UpdateOp>, Option<String>)> {
    let mut p = Parser::new(text, base)?;
    let mut ops = Vec::new();
    loop {
        p.prologue()?;
        if p.tok == Tok::Eof {
            break;
        }
        p.op += 1;
        ops.push(p.update1()?);
        if p.tok == Tok::P(";") {
            p.advance()?;
            continue;
        }
        break;
    }
    p.expect_eof()?;
    Ok((ops, p.base.clone()))
}

impl<'a> Parser<'a> {
    fn new(text: &'a str, base: Option<&str>) -> Result<Parser<'a>> {
        if let Some(b) = base {
            iri::check_absolute(b).map_err(|e| Error::InvalidArgument(e.to_string()))?;
        }
        let mut p = Parser {
            text,
            pos: 0,
            tok: Tok::Eof,
            start: 0,
            base: base.map(str::to_owned),
            prefixes: HashMap::new(),
            anon: 0,
            labels: HashMap::new(),
            template_labels: HashMap::new(),
            scope: 0,
            next_scope: 0,
            op: 0,
            blank_mode: BlankMode::Pattern,
            var_mode: VarMode::Allowed,
            aggregates: false,
        };
        if text.starts_with('\u{FEFF}') {
            p.pos = 3;
        }
        p.advance()?;
        Ok(p)
    }

    fn err_at<T>(&self, at: usize, message: impl Into<String>) -> Result<T> {
        Err(Error::QuerySyntax {
            message: message.into(),
            position: at.min(self.text.len()),
        })
    }

    fn unexpected<T>(&self, expected: &str) -> Result<T> {
        self.err_at(
            self.start,
            format!("expected {expected}, found {}", describe(&self.tok)),
        )
    }

    // ----- tokenizer -----

    fn peek_byte(&self, k: usize) -> Option<u8> {
        self.text.as_bytes().get(self.pos + k).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.text.get(at..).and_then(|s| s.chars().next())
    }

    fn skip_ws(&mut self) {
        let b = self.text.as_bytes();
        while self.pos < b.len() {
            match b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'#' => {
                    while self.pos < b.len() && b[self.pos] != b'\n' && b[self.pos] != b'\r' {
                        self.pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// Reads the next token into `self.tok`.
    fn advance(&mut self) -> Result<()> {
        self.skip_ws();
        self.start = self.pos;
        self.tok = self.scan()?;
        Ok(())
    }

    fn scan(&mut self) -> Result<Tok> {
        let start = self.pos;
        let Some(c) = self.peek_char() else {
            return Ok(Tok::Eof);
        };
        let b1 = self.peek_byte(1);
        match c {
            '<' => {
                if let Some(iri) = self.try_iriref()? {
                    return Ok(Tok::Iri(iri));
                }
                self.pos += 1;
                if self.peek_byte(0) == Some(b'=') {
                    self.pos += 1;
                    return Ok(Tok::P("<="));
                }
                Ok(Tok::P("<"))
            }
            '?' | '$' => {
                if let Some(n) = self.text[self.pos + 1..].chars().next()
                    && is_varname_start(n)
                {
                    self.pos += 1;
                    let name = self.take_while(is_varname_char);
                    return Ok(Tok::Var(name));
                }
                if c == '$' {
                    return self.err_at(start, "'$' must start a variable name");
                }
                self.pos += 1;
                Ok(Tok::P("?"))
            }
            '"' | '\'' => self.string(c).map(Tok::Str),
            '@' => {
                self.pos += 1;
                let tag = self.take_while(|c| c.is_ascii_alphanumeric() || c == '-');
                let ok = !tag.is_empty()
                    && tag.as_bytes()[0].is_ascii_alphabetic()
                    && tag.split('-').all(|p| !p.is_empty())
                    && tag
                        .split('-')
                        .next()
                        .is_some_and(|p| p.bytes().all(|b| b.is_ascii_alphabetic()));
                if !ok {
                    return self.err_at(start, "invalid language tag");
                }
                Ok(Tok::LangTag(tag))
            }
            '_' if b1 == Some(b':') => {
                self.pos += 2;
                let first = self.peek_char();
                if !first.is_some_and(|c| is_pn_chars_u(c) || c.is_ascii_digit()) {
                    return self.err_at(start, "invalid blank node label");
                }
                let label = self.name_with_dots(is_pn_chars);
                Ok(Tok::Blank(label))
            }
            '0'..='9' | '.' if c != '.' || b1.is_some_and(|b| b.is_ascii_digit()) => {
                self.number("")
            }
            '+' | '-'
                if b1.is_some_and(|b| b.is_ascii_digit())
                    || (b1 == Some(b'.')
                        && self.peek_byte(2).is_some_and(|b| b.is_ascii_digit())) =>
            {
                self.pos += 1;
                self.number(if c == '-' { "-" } else { "+" })
            }
            '(' => {
                let mut k = self.pos + 1;
                let b = self.text.as_bytes();
                while k < b.len() && matches!(b[k], b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                }
                if b.get(k) == Some(&b')') {
                    self.pos = k + 1;
                    return Ok(Tok::Nil);
                }
                self.pos += 1;
                Ok(Tok::P("("))
            }
            '[' => {
                let mut k = self.pos + 1;
                let b = self.text.as_bytes();
                while k < b.len() && matches!(b[k], b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                }
                if b.get(k) == Some(&b']') {
                    self.pos = k + 1;
                    return Ok(Tok::Anon);
                }
                self.pos += 1;
                Ok(Tok::P("["))
            }
            ':' => self.pname(String::new(), start),
            c if is_pn_chars_base(c) => {
                let name = self.name_with_dots(is_pn_chars);
                if self.peek_byte(0) == Some(b':') {
                    return self.pname(name, start);
                }
                if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return self.err_at(start, format!("unexpected name {name:?}"));
                }
                Ok(Tok::Word(name))
            }
            _ => {
                let two = &self.text[self.pos..(self.pos + 2).min(self.text.len())];
                for op in ["&&", "||", "!=", ">=", "^^"] {
                    if two == op {
                        self.pos += 2;
                        return Ok(Tok::P(op));
                    }
                }
                let one = match c {
                    '{' => "{",
                    '}' => "}",
                    ')' => ")",
                    ']' => "]",
                    '.' => ".",
                    ',' => ",",
                    ';' => ";",
                    '*' => "*",
                    '+' => "+",
                    '-' => "-",
                    '/' => "/",
                    '^' => "^",
                    '|' => "|",
                    '!' => "!",
                    '=' => "=",
                    '>' => ">",
                    _ => return self.err_at(start, format!("unexpected character {c:?}")),
                };
                self.pos += 1;
                Ok(Tok::P(one))
            }
        }
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let s = &self.text[self.pos..];
        let n = s.find(|c: char| !f(c)).unwrap_or(s.len());
        self.pos += n;
        s[..n].to_string()
    }

    /// Characters matching `f` or `.`, without trailing dots.
    fn name_with_dots(&mut self, f: impl Fn(char) -> bool) -> String {
        let s = &self.text[self.pos..];
        let mut end = 0;
        let mut last_good = 0;
        for (i, c) in s.char_indices() {
            if c == '.' {
                end = i + 1;
                continue;
            }
            if f(c) {
                end = i + c.len_utf8();
                last_good = end;
            } else {
                break;
            }
        }
        let _ = end;
        self.pos += last_good;
        s[..last_good].to_string()
    }

    /// A prefixed name whose prefix (already read) is `prefix`; `self.pos` is at the colon.
    fn pname(&mut self, prefix: String, start: usize) -> Result<Tok> {
        if prefix.ends_with('.') {
            return self.err_at(start, "a prefix cannot end with '.'");
        }
        self.pos += 1; // ':'
        let mut local = String::new();
        let mut last_good = local.len();
        let mut pos_good = self.pos;
        let mut first = true;
        while let Some(c) = self.peek_char() {
            if c == '%' {
                let h1 = self.peek_byte(1);
                let h2 = self.peek_byte(2);
                if !(h1.is_some_and(|b| b.is_ascii_hexdigit())
                    && h2.is_some_and(|b| b.is_ascii_hexdigit()))
                {
                    return self.err_at(self.pos, "invalid percent escape in a prefixed name");
                }
                local.push_str(&self.text[self.pos..self.pos + 3]);
                self.pos += 3;
            } else if c == '\\' {
                let Some(e) = self.char_at(self.pos + 1) else {
                    return self.err_at(self.pos, "unfinished escape in a prefixed name");
                };
                if !"_~.-!$&'()*+,;=/?#@%".contains(e) {
                    return self
                        .err_at(self.pos, format!("invalid escape \\{e} in a prefixed name"));
                }
                local.push(e);
                self.pos += 2;
            } else if c == '.' && !first {
                local.push('.');
                self.pos += 1;
                first = false;
                continue;
            } else if (first && (is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()))
                || (!first && (is_pn_chars(c) || c == ':'))
            {
                local.push(c);
                self.pos += c.len_utf8();
            } else {
                break;
            }
            first = false;
            last_good = local.len();
            pos_good = self.pos;
        }
        local.truncate(last_good);
        self.pos = pos_good;
        Ok(Tok::PName(prefix, local))
    }

    /// An IRIREF at `self.pos` (`<` ... `>`), or `None` if the text there is not one (then it
    /// is the `<` operator). Escapes `\uXXXX` and `\UXXXXXXXX` are decoded.
    fn try_iriref(&mut self) -> Result<Option<String>> {
        let s = &self.text[self.pos + 1..];
        let mut out = String::new();
        let mut chars = s.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '>' => {
                    self.pos += 1 + i + 1;
                    return Ok(Some(out));
                }
                '\\' => {
                    let rest = &s[i + 1..];
                    let (len, ok) = match rest.as_bytes().first() {
                        Some(b'u') => (4, true),
                        Some(b'U') => (8, true),
                        _ => (0, false),
                    };
                    if !ok || rest.len() < 1 + len {
                        return Ok(None);
                    }
                    let hex = &rest[1..1 + len];
                    let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    else {
                        return self.err_at(self.pos + 1 + i, "invalid escape in an IRI");
                    };
                    if matches!(
                        ch,
                        '\0'..=' ' | '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\'
                    ) {
                        return self.err_at(
                            self.pos + 1 + i,
                            format!("the escaped character {ch:?} is not allowed in an IRI"),
                        );
                    }
                    out.push(ch);
                    for _ in 0..1 + len {
                        chars.next();
                    }
                }
                '\0'..=' ' | '<' | '"' | '{' | '}' | '|' | '^' | '`' => return Ok(None),
                c => out.push(c),
            }
        }
        Ok(None)
    }

    fn number(&mut self, sign: &str) -> Result<Tok> {
        let start = self.pos;
        let b = self.text.as_bytes();
        let mut k = self.pos;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        let int_digits = k - self.pos;
        let mut kind = xsd::INTEGER;
        if k < b.len() && b[k] == b'.' && b.get(k + 1).is_some_and(|d| d.is_ascii_digit()) {
            k += 1;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            kind = xsd::DECIMAL;
        } else if k < b.len()
            && b[k] == b'.'
            && int_digits > 0
            && matches!(b.get(k + 1), Some(b'e' | b'E'))
        {
            // `1.e5`: a double with an empty fraction.
            k += 1;
        }
        if k < b.len() && matches!(b[k], b'e' | b'E') {
            let mut e = k + 1;
            if e < b.len() && matches!(b[e], b'+' | b'-') {
                e += 1;
            }
            if e < b.len() && b[e].is_ascii_digit() {
                while e < b.len() && b[e].is_ascii_digit() {
                    e += 1;
                }
                k = e;
                kind = xsd::DOUBLE;
            } else {
                return self.err_at(k, "a double needs digits after the exponent");
            }
        }
        if kind == xsd::INTEGER && b.get(k) == Some(&b'.') && int_digits == 0 {
            return self.err_at(start, "invalid number");
        }
        let lexical = format!("{sign}{}", &self.text[start..k]);
        self.pos = k;
        Ok(Tok::Number(kind, lexical))
    }

    fn string(&mut self, quote: char) -> Result<String> {
        let start = self.pos;
        let q = quote as u8;
        let b = self.text.as_bytes();
        let long = b.get(self.pos + 1) == Some(&q) && b.get(self.pos + 2) == Some(&q);
        self.pos += if long { 3 } else { 1 };
        let mut out = String::new();
        loop {
            let Some(c) = self.peek_char() else {
                return self.err_at(start, "unterminated string");
            };
            if long {
                if c == quote && b.get(self.pos + 1) == Some(&q) && b.get(self.pos + 2) == Some(&q)
                {
                    // A long string may end with up to two more quotes than the delimiter.
                    let mut k = self.pos + 3;
                    let mut extra = 0;
                    while extra < 2 && b.get(k) == Some(&q) {
                        k += 1;
                        extra += 1;
                    }
                    for _ in 0..extra {
                        out.push(quote);
                    }
                    self.pos = k;
                    return Ok(out);
                }
            } else if c == quote {
                self.pos += 1;
                return Ok(out);
            } else if c == '\n' || c == '\r' {
                return self.err_at(self.pos, "line break in a short string");
            }
            if c == '\\' {
                let at = self.pos;
                self.pos += 1;
                let Some(e) = self.peek_char() else {
                    return self.err_at(at, "unfinished escape");
                };
                self.pos += e.len_utf8();
                match e {
                    't' => out.push('\t'),
                    'b' => out.push('\u{8}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    'f' => out.push('\u{C}'),
                    '"' => out.push('"'),
                    '\'' => out.push('\''),
                    '\\' => out.push('\\'),
                    'u' | 'U' => {
                        let len = if e == 'u' { 4 } else { 8 };
                        let hex = self.text.get(self.pos..self.pos + len).unwrap_or("");
                        let ch = (hex.len() == len && hex.bytes().all(|h| h.is_ascii_hexdigit()))
                            .then(|| u32::from_str_radix(hex, 16).ok())
                            .flatten()
                            .and_then(char::from_u32);
                        let Some(ch) = ch else {
                            return self.err_at(at, "invalid code point escape");
                        };
                        out.push(ch);
                        self.pos += len;
                    }
                    other => return self.err_at(at, format!("invalid escape \\{other}")),
                }
                continue;
            }
            out.push(c);
            self.pos += c.len_utf8();
        }
    }

    // ----- token helpers -----

    fn is_word(&self, w: &str) -> bool {
        matches!(&self.tok, Tok::Word(x) if x.eq_ignore_ascii_case(w))
    }

    fn eat_word(&mut self, w: &str) -> Result<bool> {
        if self.is_word(w) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect_word(&mut self, w: &str) -> Result<()> {
        if self.eat_word(w)? {
            Ok(())
        } else {
            self.unexpected(w)
        }
    }

    fn eat(&mut self, p: &str) -> Result<bool> {
        if matches!(&self.tok, Tok::P(x) if *x == p) {
            self.advance()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect(&mut self, p: &str) -> Result<()> {
        if self.eat(p)? {
            Ok(())
        } else {
            self.unexpected(&format!("'{p}'"))
        }
    }

    fn is(&self, p: &str) -> bool {
        matches!(&self.tok, Tok::P(x) if *x == p)
    }

    fn expect_eof(&self) -> Result<()> {
        if self.tok == Tok::Eof {
            Ok(())
        } else {
            self.unexpected("the end of the text")
        }
    }

    // ----- IRIs and terms -----

    fn resolve(&self, at: usize, reference: &str) -> Result<Iri> {
        let absolute = if iri::is_absolute(reference) {
            reference.to_string()
        } else {
            match &self.base {
                Some(b) => iri::resolve(b, reference).map_err(|e| Error::QuerySyntax {
                    message: e.to_string(),
                    position: at,
                })?,
                None => {
                    return self.err_at(
                        at,
                        format!("relative IRI <{reference}> without a base IRI (add BASE)"),
                    );
                }
            }
        };
        Iri::new(&absolute).map_err(|e| Error::QuerySyntax {
            message: e.to_string(),
            position: at,
        })
    }

    fn expand(&self, at: usize, prefix: &str, local: &str) -> Result<Iri> {
        let Some(ns) = self.prefixes.get(prefix) else {
            return self.err_at(at, format!("undeclared prefix {prefix:?}"));
        };
        let full = format!("{ns}{local}");
        Iri::new(&full).map_err(|e| Error::QuerySyntax {
            message: e.to_string(),
            position: at,
        })
    }

    /// `iri ::= IRIREF | PrefixedName`, if the current token is one.
    fn try_iri(&mut self) -> Result<Option<Iri>> {
        let at = self.start;
        let iri = match &self.tok {
            Tok::Iri(i) => {
                let i = i.clone();
                self.resolve(at, &i)?
            }
            Tok::PName(p, l) => {
                let (p, l) = (p.clone(), l.clone());
                self.expand(at, &p, &l)?
            }
            _ => return Ok(None),
        };
        self.advance()?;
        Ok(Some(iri))
    }

    fn iri(&mut self) -> Result<Iri> {
        match self.try_iri()? {
            Some(i) => Ok(i),
            None => self.unexpected("an IRI"),
        }
    }

    fn prologue(&mut self) -> Result<()> {
        loop {
            if self.is_word("BASE") {
                self.advance()?;
                let at = self.start;
                let Tok::Iri(i) = self.tok.clone() else {
                    return self.unexpected("an IRI after BASE");
                };
                let resolved = self.resolve(at, &i)?;
                self.base = Some(resolved.as_str().to_string());
                self.advance()?;
            } else if self.is_word("PREFIX") {
                self.advance()?;
                let at = self.start;
                let Tok::PName(prefix, local) = self.tok.clone() else {
                    return self.unexpected("a prefix name such as ex:");
                };
                if !local.is_empty() {
                    return self.err_at(at, "a prefix declaration needs a name ending with ':'");
                }
                self.advance()?;
                let at = self.start;
                let Tok::Iri(i) = self.tok.clone() else {
                    return self.unexpected("an IRI");
                };
                let ns = self.resolve(at, &i)?;
                self.prefixes.insert(prefix, ns.as_str().to_string());
                self.advance()?;
            } else {
                return Ok(());
            }
        }
    }

    /// `String ( LANGTAG | '^^' iri )?` after the string token.
    fn rdf_literal(&mut self, lexical: String) -> Result<Term> {
        self.advance()?;
        if let Tok::LangTag(tag) = &self.tok {
            let at = self.start;
            let tag = tag.clone();
            if !is_language_tag(&tag) {
                return self.err_at(at, format!("{tag:?} is not a well-formed language tag"));
            }
            self.advance()?;
            return Literal::lang(&lexical, &tag)
                .map(Term::Literal)
                .map_err(|e| Error::QuerySyntax {
                    message: e.to_string(),
                    position: at,
                });
        }
        if self.eat("^^")? {
            let at = self.start;
            let dt = self.iri()?;
            return Literal::typed(&lexical, dt.as_str())
                .map(Term::Literal)
                .map_err(|e| Error::QuerySyntax {
                    message: e.to_string(),
                    position: at,
                });
        }
        Ok(Term::Literal(Literal::string(&lexical)))
    }

    fn number_term(&mut self) -> Result<Option<Term>> {
        if let Tok::Number(dt, lexical) = &self.tok {
            let lit = Literal::typed(lexical, dt).expect("XSD datatype");
            self.advance()?;
            return Ok(Some(Term::Literal(lit)));
        }
        Ok(None)
    }

    fn boolean_term(&mut self) -> Result<Option<Term>> {
        for (w, v) in [("true", "true"), ("false", "false")] {
            if self.is_word(w) {
                self.advance()?;
                return Ok(Some(Term::Literal(
                    Literal::typed(v, xsd::BOOLEAN).expect("XSD datatype"),
                )));
            }
        }
        Ok(None)
    }

    /// A data value: IRI, literal or `UNDEF` (`None`).
    fn data_value(&mut self) -> Result<Option<Term>> {
        if self.eat_word("UNDEF")? {
            return Ok(None);
        }
        if let Some(i) = self.try_iri()? {
            return Ok(Some(Term::Iri(i)));
        }
        if let Tok::Str(s) = &self.tok {
            let s = s.clone();
            return self.rdf_literal(s).map(Some);
        }
        if let Some(t) = self.number_term()? {
            return Ok(Some(t));
        }
        if let Some(t) = self.boolean_term()? {
            return Ok(Some(t));
        }
        self.unexpected("an IRI, a literal or UNDEF")
    }

    fn fresh_anon(&mut self) -> Var {
        self.anon += 1;
        format!("_:#{}", self.anon).into()
    }

    /// A blank node with `label` (`None` for an anonymous one) in the current context.
    fn blank(&mut self, at: usize, label: Option<String>) -> Result<TermPat> {
        match self.blank_mode {
            BlankMode::Forbidden => self.err_at(
                at,
                "blank nodes are not allowed here (DELETE templates and data)",
            ),
            BlankMode::Template => Ok(TermPat::Blank(match label {
                Some(l) => l.into(),
                None => {
                    self.anon += 1;
                    format!("#{}", self.anon).into()
                }
            })),
            BlankMode::Data => Ok(TermPat::Blank(match label {
                Some(l) => {
                    match self.template_labels.get(&l) {
                        Some(&op) if op != self.op => {
                            return self.err_at(
                                at,
                                format!("the blank node label _:{l} is used in two operations"),
                            );
                        }
                        Some(_) => {}
                        None => {
                            self.template_labels.insert(l.clone(), self.op);
                        }
                    }
                    l.into()
                }
                None => {
                    self.anon += 1;
                    format!("#{}", self.anon).into()
                }
            })),
            BlankMode::Pattern => match label {
                Some(l) => {
                    self.check_label(at, &l)?;
                    Ok(TermPat::Var(format!("_:{l}").into()))
                }
                None => Ok(TermPat::Var(self.fresh_anon())),
            },
        }
    }

    fn new_scope(&mut self) -> usize {
        self.next_scope += 1;
        self.next_scope
    }

    /// A blank node label may be used in one basic graph pattern only.
    fn check_label(&mut self, at: usize, label: &str) -> Result<()> {
        match self.labels.get(label) {
            Some(&s) if s != self.scope => self.err_at(
                at,
                format!("the blank node label _:{label} is used in two different graph patterns"),
            ),
            Some(_) => Ok(()),
            None => {
                self.labels.insert(label.to_string(), self.scope);
                Ok(())
            }
        }
    }

    fn var_token(&mut self) -> Result<Option<Var>> {
        if let Tok::Var(v) = &self.tok {
            let at = self.start;
            let v: Var = v.as_str().into();
            if self.var_mode == VarMode::Forbidden {
                return self.err_at(
                    at,
                    "variables are not allowed in INSERT DATA and DELETE DATA",
                );
            }
            self.advance()?;
            return Ok(Some(v));
        }
        Ok(None)
    }

    fn var(&mut self) -> Result<Var> {
        match self.var_token()? {
            Some(v) => Ok(v),
            None => self.unexpected("a variable"),
        }
    }

    /// `VarOrTerm` (without collections and blank node property lists).
    fn var_or_term(&mut self) -> Result<Option<TermPat>> {
        if let Some(v) = self.var_token()? {
            return Ok(Some(TermPat::Var(v)));
        }
        if let Some(i) = self.try_iri()? {
            return Ok(Some(TermPat::Term(Term::Iri(i))));
        }
        let at = self.start;
        match self.tok.clone() {
            Tok::Str(s) => return self.rdf_literal(s).map(|t| Some(TermPat::Term(t))),
            Tok::Number(..) => return Ok(self.number_term()?.map(TermPat::Term)),
            Tok::Blank(l) => {
                self.advance()?;
                return self.blank(at, Some(l)).map(Some);
            }
            Tok::Anon => {
                self.advance()?;
                return self.blank(at, None).map(Some);
            }
            Tok::Nil => {
                self.advance()?;
                return Ok(Some(TermPat::Term(Term::iri_unchecked(RDF_NIL.into()))));
            }
            _ => {}
        }
        Ok(self.boolean_term()?.map(TermPat::Term))
    }

    fn var_or_iri(&mut self) -> Result<TermPat> {
        if let Some(v) = self.var_token()? {
            return Ok(TermPat::Var(v));
        }
        Ok(TermPat::Term(Term::Iri(self.iri()?)))
    }

    // ----- queries -----

    fn query(&mut self) -> Result<Query> {
        let position = self.start;
        let mut q = if self.is_word("SELECT") {
            self.select_query(false)?
        } else if self.eat_word("CONSTRUCT")? {
            self.construct_query(position)?
        } else if self.eat_word("DESCRIBE")? {
            self.describe_query(position)?
        } else if self.eat_word("ASK")? {
            let dataset = self.dataset_clauses()?;
            let pattern = self.where_clause(true)?;
            let mut q = Query::new(Form::Ask, pattern, position);
            q.dataset = dataset;
            self.solution_modifier(&mut q)?;
            q
        } else {
            return self.unexpected("SELECT, CONSTRUCT, DESCRIBE or ASK");
        };
        q.position = position;
        self.values_clause(&mut q)?;
        Ok(q)
    }

    /// `SelectQuery` (or `SubSelect`, which has no dataset clause and its own VALUES).
    fn select_query(&mut self, sub: bool) -> Result<Query> {
        let position = self.start;
        self.expect_word("SELECT")?;
        let distinct = self.eat_word("DISTINCT")?;
        let reduced = !distinct && self.eat_word("REDUCED")?;
        let projection = if self.eat("*")? {
            None
        } else {
            let mut items: Vec<Projection> = Vec::new();
            loop {
                let at = self.start;
                if let Some(v) = self.var_token()? {
                    items.push(Projection {
                        expr: None,
                        var: v,
                        position: at,
                    });
                } else if self.eat("(")? {
                    let was = std::mem::replace(&mut self.aggregates, true);
                    let e = self.expression()?;
                    self.aggregates = was;
                    self.expect_word("AS")?;
                    let at = self.start;
                    let v = self.var()?;
                    self.expect(")")?;
                    items.push(Projection {
                        expr: Some(e),
                        var: v,
                        position: at,
                    });
                } else {
                    break;
                }
            }
            if items.is_empty() {
                return self.unexpected("'*', a variable or '(' expression AS ?var ')'");
            }
            Some(items)
        };
        let dataset = if sub { None } else { self.dataset_clauses()? };
        let pattern = self.where_clause(true)?;
        let mut q = Query::new(
            Form::Select {
                distinct,
                reduced,
                projection,
            },
            pattern,
            position,
        );
        q.dataset = dataset;
        self.solution_modifier(&mut q)?;
        if sub {
            self.values_clause(&mut q)?;
        }
        Ok(q)
    }

    fn construct_query(&mut self, position: usize) -> Result<Query> {
        if self.is("{") {
            let template = self.template_block()?;
            let dataset = self.dataset_clauses()?;
            let pattern = self.where_clause(true)?;
            let mut q = Query::new(Form::Construct(template), pattern, position);
            q.dataset = dataset;
            self.solution_modifier(&mut q)?;
            return Ok(q);
        }
        // CONSTRUCT WHERE { triples }: the template is the pattern.
        let dataset = self.dataset_clauses()?;
        self.expect_word("WHERE")?;
        self.expect("{")?;
        self.scope = self.new_scope();
        let mut triples = Vec::new();
        if !self.is("}") {
            self.triples_block(&mut triples, false)?;
        }
        self.expect("}")?;
        let mut template = Vec::new();
        for t in &triples {
            let Pred::Path(Path::Iri(p)) = &t.predicate else {
                if let Pred::Var(v) = &t.predicate {
                    template.push(TemplateTriple {
                        subject: t.subject.clone(),
                        predicate: TermPat::Var(v.clone()),
                        object: t.object.clone(),
                    });
                    continue;
                }
                return self.err_at(position, "CONSTRUCT WHERE cannot use property paths");
            };
            template.push(TemplateTriple {
                subject: t.subject.clone(),
                predicate: TermPat::Term(Term::Iri(p.clone())),
                object: t.object.clone(),
            });
        }
        let pattern = Group::Elems(vec![Elem::Triples(triples)]);
        let mut q = Query::new(Form::Construct(template), pattern, position);
        q.dataset = dataset;
        self.solution_modifier(&mut q)?;
        Ok(q)
    }

    fn describe_query(&mut self, position: usize) -> Result<Query> {
        let targets = if self.eat("*")? {
            None
        } else {
            let mut items = Vec::new();
            loop {
                if let Some(v) = self.var_token()? {
                    items.push(TermPat::Var(v));
                } else if let Some(i) = self.try_iri()? {
                    items.push(TermPat::Term(Term::Iri(i)));
                } else {
                    break;
                }
            }
            if items.is_empty() {
                return self.unexpected("'*', a variable or an IRI");
            }
            Some(items)
        };
        let dataset = self.dataset_clauses()?;
        let pattern = if self.is_word("WHERE") || self.is("{") {
            self.where_clause(true)?
        } else {
            Group::Elems(Vec::new())
        };
        let mut q = Query::new(Form::Describe(targets), pattern, position);
        q.dataset = dataset;
        self.solution_modifier(&mut q)?;
        Ok(q)
    }

    fn dataset_clauses(&mut self) -> Result<Option<DatasetClause>> {
        let mut d = DatasetClause::default();
        let mut any = false;
        while self.eat_word("FROM")? {
            any = true;
            if self.eat_word("NAMED")? {
                d.named.push(self.iri()?);
            } else {
                d.default.push(self.iri()?);
            }
        }
        Ok(any.then_some(d))
    }

    fn where_clause(&mut self, optional_keyword: bool) -> Result<Group> {
        if !self.eat_word("WHERE")? && !optional_keyword {
            return self.unexpected("WHERE");
        }
        self.group_graph_pattern()
    }

    fn solution_modifier(&mut self, q: &mut Query) -> Result<()> {
        if self.is_word("GROUP") {
            self.advance()?;
            self.expect_word("BY")?;
            loop {
                let at = self.start;
                if self.eat("(")? {
                    let e = self.expression()?;
                    let v = if self.eat_word("AS")? {
                        Some(self.var()?)
                    } else {
                        None
                    };
                    self.expect(")")?;
                    q.group_by.push((e, v));
                } else if let Some(v) = self.var_token()? {
                    q.group_by.push((Expr::Var(v), None));
                } else if let Some(e) = self.try_builtin_or_function()? {
                    q.group_by.push((e, None));
                } else {
                    if q.group_by.is_empty() {
                        return self.err_at(at, "GROUP BY needs at least one condition");
                    }
                    break;
                }
            }
        }
        if self.eat_word("HAVING")? {
            let was = std::mem::replace(&mut self.aggregates, true);
            loop {
                match self.try_constraint()? {
                    Some(e) => q.having.push(e),
                    None if q.having.is_empty() => return self.unexpected("a HAVING condition"),
                    None => break,
                }
            }
            self.aggregates = was;
        }
        if self.is_word("ORDER") {
            self.advance()?;
            self.expect_word("BY")?;
            let was = std::mem::replace(&mut self.aggregates, true);
            loop {
                let descending = if self.is_word("ASC") || self.is_word("DESC") {
                    let d = self.is_word("DESC");
                    self.advance()?;
                    if !self.is("(") {
                        return self.unexpected("'(' after ASC or DESC");
                    }
                    let e = self.bracketted()?;
                    q.order_by.push(OrderCondition {
                        expr: e,
                        descending: d,
                    });
                    continue;
                } else {
                    false
                };
                if let Some(v) = self.var_token()? {
                    q.order_by.push(OrderCondition {
                        expr: Expr::Var(v),
                        descending,
                    });
                } else if let Some(e) = self.try_constraint()? {
                    q.order_by.push(OrderCondition {
                        expr: e,
                        descending,
                    });
                } else {
                    if q.order_by.is_empty() {
                        return self.unexpected("an ORDER BY condition");
                    }
                    break;
                }
            }
            self.aggregates = was;
        }
        let mut limit_seen = false;
        let mut offset_seen = false;
        loop {
            if !limit_seen && self.eat_word("LIMIT")? {
                q.limit = Some(self.integer()?);
                limit_seen = true;
            } else if !offset_seen && self.eat_word("OFFSET")? {
                q.offset = self.integer()?;
                offset_seen = true;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn integer(&mut self) -> Result<u64> {
        let at = self.start;
        if let Tok::Number(dt, lexical) = &self.tok
            && *dt == xsd::INTEGER
            && !lexical.starts_with(['+', '-'])
        {
            let n = lexical.parse::<u64>().unwrap_or(u64::MAX);
            self.advance()?;
            return Ok(n);
        }
        self.err_at(
            at,
            format!("expected an integer, found {}", describe(&self.tok)),
        )
    }

    fn values_clause(&mut self, q: &mut Query) -> Result<()> {
        if self.eat_word("VALUES")? {
            q.values = Some(self.data_block()?);
        }
        Ok(())
    }

    fn data_block(&mut self) -> Result<Values> {
        let was = std::mem::replace(&mut self.var_mode, VarMode::Allowed);
        let out = self.data_block_inner();
        self.var_mode = was;
        out
    }

    fn data_block_inner(&mut self) -> Result<Values> {
        let mut vars = Vec::new();
        if let Some(v) = self.var_token()? {
            vars.push(v);
            self.expect("{")?;
            let mut rows = Vec::new();
            while !self.is("}") {
                rows.push(vec![self.data_value()?]);
            }
            self.advance()?;
            return Ok(Values { vars, rows });
        }
        if self.tok == Tok::Nil {
            self.advance()?;
        } else {
            self.expect("(")?;
            while let Some(v) = self.var_token()? {
                vars.push(v);
            }
            self.expect(")")?;
        }
        self.expect("{")?;
        let mut rows = Vec::new();
        loop {
            let at = self.start;
            if self.tok == Tok::Nil {
                self.advance()?;
                if !vars.is_empty() {
                    return self.err_at(at, format!("a row needs {} values", vars.len()));
                }
                rows.push(Vec::new());
            } else if self.eat("(")? {
                let mut row = Vec::new();
                while !self.is(")") {
                    row.push(self.data_value()?);
                }
                self.advance()?;
                if row.len() != vars.len() {
                    return self.err_at(
                        at,
                        format!(
                            "a row has {} values for {} variables",
                            row.len(),
                            vars.len()
                        ),
                    );
                }
                rows.push(row);
            } else {
                break;
            }
        }
        self.expect("}")?;
        Ok(Values { vars, rows })
    }

    // ----- graph patterns -----

    fn group_graph_pattern(&mut self) -> Result<Group> {
        self.expect("{")?;
        if self.is_word("SELECT") {
            let q = self.select_query(true)?;
            self.expect("}")?;
            return Ok(Group::SubSelect(Box::new(q)));
        }
        let saved = (self.scope, self.aggregates);
        self.scope = self.new_scope();
        self.aggregates = false;
        let out = self.group_elements();
        (self.scope, self.aggregates) = saved;
        out
    }

    fn group_elements(&mut self) -> Result<Group> {
        let mut elems = Vec::new();
        loop {
            if self.is("}") {
                self.advance()?;
                break;
            }
            if self.starts_triples() {
                let mut triples = Vec::new();
                self.triples_block(&mut triples, true)?;
                elems.push(Elem::Triples(triples));
                continue;
            }
            let at = self.start;
            let elem = if self.is("{") {
                let mut groups = vec![self.group_graph_pattern()?];
                while self.eat_word("UNION")? {
                    if !self.is("{") {
                        return self.unexpected("'{' after UNION");
                    }
                    groups.push(self.group_graph_pattern()?);
                }
                Elem::Union(groups)
            } else if self.eat_word("OPTIONAL")? {
                Elem::Optional(self.group_graph_pattern()?)
            } else if self.eat_word("MINUS")? {
                Elem::Minus(self.group_graph_pattern()?)
            } else if self.eat_word("GRAPH")? {
                let name = self.var_or_iri()?;
                Elem::Graph(name, self.group_graph_pattern()?)
            } else if self.eat_word("SERVICE")? {
                let silent = self.eat_word("SILENT")?;
                let name = self.var_or_iri()?;
                Elem::Service {
                    silent,
                    name,
                    group: self.group_graph_pattern()?,
                }
            } else if self.eat_word("FILTER")? {
                match self.try_constraint()? {
                    Some(e) => Elem::Filter(e),
                    None => return self.unexpected("a constraint after FILTER"),
                }
            } else if self.eat_word("BIND")? {
                self.expect("(")?;
                let e = self.expression()?;
                self.expect_word("AS")?;
                let vat = self.start;
                let v = self.var()?;
                self.expect(")")?;
                Elem::Bind(e, v, vat)
            } else if self.eat_word("VALUES")? {
                Elem::Values(self.data_block()?)
            } else {
                return self.err_at(
                    at,
                    format!(
                        "unexpected {} in a group graph pattern",
                        describe(&self.tok)
                    ),
                );
            };
            // A new basic graph pattern starts after any element but a filter.
            if !matches!(elem, Elem::Filter(_)) {
                self.scope = self.new_scope();
            }
            elems.push(elem);
            self.eat(".")?;
        }
        Ok(Group::Elems(elems))
    }

    fn starts_triples(&self) -> bool {
        match &self.tok {
            Tok::Var(_)
            | Tok::Iri(_)
            | Tok::PName(..)
            | Tok::Blank(_)
            | Tok::Anon
            | Tok::Nil
            | Tok::Str(_)
            | Tok::Number(..) => true,
            Tok::P("(") | Tok::P("[") => true,
            Tok::Word(w) => w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false"),
            _ => false,
        }
    }

    /// `TriplesBlock` (with paths) or, with `paths` false, `TriplesTemplate`.
    fn triples_block(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<()> {
        loop {
            self.triples_same_subject(out, paths)?;
            if !self.eat(".")? {
                return Ok(());
            }
            if !self.starts_triples() {
                return Ok(());
            }
        }
    }

    fn triples_same_subject(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<()> {
        if let Some(subject) = self.var_or_term()? {
            return self.property_list_not_empty(subject, out, paths);
        }
        let subject = self.triples_node(out, paths)?;
        if self.starts_verb() {
            self.property_list_not_empty(subject, out, paths)?;
        }
        Ok(())
    }

    fn starts_verb(&self) -> bool {
        match &self.tok {
            Tok::Var(_) | Tok::Iri(_) | Tok::PName(..) => true,
            Tok::Word(w) => w == "a",
            Tok::P("^") | Tok::P("!") | Tok::P("(") => true,
            _ => false,
        }
    }

    /// `Collection` or `BlankNodePropertyList` (or their path forms); returns the node.
    fn triples_node(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<TermPat> {
        let at = self.start;
        if self.eat("[")? {
            let node = self.blank(at, None)?;
            self.property_list_not_empty(node.clone(), out, paths)?;
            self.expect("]")?;
            return Ok(node);
        }
        if self.eat("(")? {
            let mut items = Vec::new();
            while !self.is(")") {
                items.push(self.graph_node(out, paths)?);
            }
            self.advance()?;
            if items.is_empty() {
                return Ok(TermPat::Term(Term::iri_unchecked(RDF_NIL.into())));
            }
            let first = Iri::unchecked(RDF_FIRST.into());
            let rest = Iri::unchecked(RDF_REST.into());
            let nodes: Vec<TermPat> = (0..items.len())
                .map(|_| self.blank(at, None))
                .collect::<Result<_>>()?;
            for (i, item) in items.into_iter().enumerate() {
                out.push(TriplePattern {
                    subject: nodes[i].clone(),
                    predicate: Pred::Path(Path::Iri(first.clone())),
                    object: item,
                });
                let next = nodes
                    .get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| TermPat::Term(Term::iri_unchecked(RDF_NIL.into())));
                out.push(TriplePattern {
                    subject: nodes[i].clone(),
                    predicate: Pred::Path(Path::Iri(rest.clone())),
                    object: next,
                });
            }
            return Ok(nodes[0].clone());
        }
        self.unexpected("a subject")
    }

    fn graph_node(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<TermPat> {
        if let Some(t) = self.var_or_term()? {
            return Ok(t);
        }
        self.triples_node(out, paths)
    }

    fn property_list_not_empty(
        &mut self,
        subject: TermPat,
        out: &mut Vec<TriplePattern>,
        paths: bool,
    ) -> Result<()> {
        loop {
            let predicate = self.verb(paths)?;
            loop {
                let object = self.graph_node(out, paths)?;
                out.push(TriplePattern {
                    subject: subject.clone(),
                    predicate: predicate.clone(),
                    object,
                });
                if !self.eat(",")? {
                    break;
                }
            }
            if !self.eat(";")? {
                return Ok(());
            }
            while self.eat(";")? {}
            if !self.starts_verb() {
                return Ok(());
            }
        }
    }

    fn verb(&mut self, paths: bool) -> Result<Pred> {
        if let Some(v) = self.var_token()? {
            return Ok(Pred::Var(v));
        }
        if !paths {
            if self.is_word("a") && matches!(&self.tok, Tok::Word(w) if w == "a") {
                self.advance()?;
                return Ok(Pred::Path(Path::Iri(Iri::unchecked(RDF_TYPE.into()))));
            }
            return Ok(Pred::Path(Path::Iri(self.iri()?)));
        }
        Ok(Pred::Path(self.path_alternative()?))
    }

    fn path_alternative(&mut self) -> Result<Path> {
        let mut items = vec![self.path_sequence()?];
        while self.eat("|")? {
            items.push(self.path_sequence()?);
        }
        Ok(if items.len() == 1 {
            items.pop().expect("one item")
        } else {
            Path::Alternative(items)
        })
    }

    fn path_sequence(&mut self) -> Result<Path> {
        let mut items = vec![self.path_elt_or_inverse()?];
        while self.eat("/")? {
            items.push(self.path_elt_or_inverse()?);
        }
        Ok(if items.len() == 1 {
            items.pop().expect("one item")
        } else {
            Path::Sequence(items)
        })
    }

    fn path_elt_or_inverse(&mut self) -> Result<Path> {
        if self.eat("^")? {
            return Ok(Path::Inverse(Box::new(self.path_elt()?)));
        }
        self.path_elt()
    }

    fn path_elt(&mut self) -> Result<Path> {
        let primary = self.path_primary()?;
        Ok(if self.eat("?")? {
            Path::ZeroOrOne(Box::new(primary))
        } else if self.eat("*")? {
            Path::ZeroOrMore(Box::new(primary))
        } else if self.eat("+")? {
            Path::OneOrMore(Box::new(primary))
        } else {
            primary
        })
    }

    fn path_primary(&mut self) -> Result<Path> {
        if matches!(&self.tok, Tok::Word(w) if w == "a") {
            self.advance()?;
            return Ok(Path::Iri(Iri::unchecked(RDF_TYPE.into())));
        }
        if let Some(i) = self.try_iri()? {
            return Ok(Path::Iri(i));
        }
        if self.eat("!")? {
            let mut set = Vec::new();
            if self.eat("(")? {
                if !self.is(")") {
                    set.push(self.path_one_in_set()?);
                    while self.eat("|")? {
                        set.push(self.path_one_in_set()?);
                    }
                }
                self.expect(")")?;
            } else if self.tok == Tok::Nil {
                self.advance()?;
            } else {
                set.push(self.path_one_in_set()?);
            }
            return Ok(Path::Negated(set));
        }
        if self.eat("(")? {
            let p = self.path_alternative()?;
            self.expect(")")?;
            return Ok(p);
        }
        self.unexpected("a property path")
    }

    fn path_one_in_set(&mut self) -> Result<(Iri, bool)> {
        let inverse = self.eat("^")?;
        if matches!(&self.tok, Tok::Word(w) if w == "a") {
            self.advance()?;
            return Ok((Iri::unchecked(RDF_TYPE.into()), inverse));
        }
        Ok((self.iri()?, inverse))
    }

    // ----- templates -----

    /// `'{' ConstructTriples? '}'`.
    fn template_block(&mut self) -> Result<Vec<TemplateTriple>> {
        self.expect("{")?;
        let was = std::mem::replace(&mut self.blank_mode, BlankMode::Template);
        let mut triples = Vec::new();
        let out = if self.is("}") {
            Ok(())
        } else {
            self.triples_block(&mut triples, false)
        };
        self.blank_mode = was;
        out?;
        self.expect("}")?;
        Ok(triples.into_iter().map(template_triple).collect())
    }

    /// `'{' Quads '}'`: triples and `GRAPH` blocks.
    fn quads(&mut self) -> Result<Vec<QuadPattern>> {
        self.expect("{")?;
        let mut out = Vec::new();
        loop {
            if self.is("}") {
                self.advance()?;
                return Ok(out);
            }
            if self.eat_word("GRAPH")? {
                let at = self.start;
                let name = if let Some(v) = self.var_token()? {
                    TermPat::Var(v)
                } else if let Some(i) = self.try_iri()? {
                    TermPat::Term(Term::Iri(i))
                } else {
                    return self.err_at(at, "expected a variable or an IRI after GRAPH");
                };
                self.expect("{")?;
                let mut triples = Vec::new();
                if !self.is("}") {
                    self.triples_block(&mut triples, false)?;
                }
                self.expect("}")?;
                out.extend(triples.into_iter().map(|t| QuadPattern {
                    graph: Some(name.clone()),
                    triple: template_triple(t),
                }));
                self.eat(".")?;
                continue;
            }
            if !self.starts_triples() {
                return self.unexpected("triples, GRAPH or '}'");
            }
            let mut triples = Vec::new();
            self.triples_block(&mut triples, false)?;
            out.extend(triples.into_iter().map(|t| QuadPattern {
                graph: None,
                triple: template_triple(t),
            }));
        }
    }

    fn quads_in(&mut self, blank: BlankMode, vars: VarMode) -> Result<Vec<QuadPattern>> {
        let was_b = std::mem::replace(&mut self.blank_mode, blank);
        let was_v = std::mem::replace(&mut self.var_mode, vars);
        let out = self.quads();
        self.blank_mode = was_b;
        self.var_mode = was_v;
        out
    }

    // ----- updates -----

    fn update1(&mut self) -> Result<UpdateOp> {
        let at = self.start;
        if self.eat_word("LOAD")? {
            let silent = self.eat_word("SILENT")?;
            let source = self.iri()?;
            let into = if self.eat_word("INTO")? {
                self.expect_word("GRAPH")?;
                Some(self.iri()?)
            } else {
                None
            };
            return Ok(UpdateOp::Load {
                silent,
                source,
                into,
            });
        }
        for (kw, clear) in [("CLEAR", true), ("DROP", false)] {
            if self.eat_word(kw)? {
                let silent = self.eat_word("SILENT")?;
                let target = self.graph_ref_all()?;
                return Ok(if clear {
                    UpdateOp::Clear { silent, target }
                } else {
                    UpdateOp::Drop { silent, target }
                });
            }
        }
        if self.eat_word("CREATE")? {
            let silent = self.eat_word("SILENT")?;
            self.expect_word("GRAPH")?;
            return Ok(UpdateOp::Create {
                silent,
                graph: self.iri()?,
            });
        }
        for (kw, kind) in [
            ("ADD", TransferKind::Add),
            ("MOVE", TransferKind::Move),
            ("COPY", TransferKind::Copy),
        ] {
            if self.eat_word(kw)? {
                let silent = self.eat_word("SILENT")?;
                let from = self.graph_or_default()?;
                self.expect_word("TO")?;
                let to = self.graph_or_default()?;
                return Ok(UpdateOp::Transfer {
                    kind,
                    silent,
                    from,
                    to,
                });
            }
        }
        if self.eat_word("INSERT")? {
            if self.eat_word("DATA")? {
                let quads = self.quads_in(BlankMode::Data, VarMode::Forbidden)?;
                return Ok(UpdateOp::InsertData(quads));
            }
            let insert = self.quads_in(BlankMode::Template, VarMode::Allowed)?;
            return self.modify(None, Vec::new(), insert);
        }
        if self.eat_word("DELETE")? {
            if self.eat_word("DATA")? {
                let quads = self.quads_in(BlankMode::Forbidden, VarMode::Forbidden)?;
                return Ok(UpdateOp::DeleteData(quads));
            }
            if self.eat_word("WHERE")? {
                let quads = self.quads_in(BlankMode::Forbidden, VarMode::Allowed)?;
                return Ok(UpdateOp::DeleteWhere(quads));
            }
            let delete = self.quads_in(BlankMode::Forbidden, VarMode::Allowed)?;
            let insert = if self.eat_word("INSERT")? {
                self.quads_in(BlankMode::Template, VarMode::Allowed)?
            } else {
                Vec::new()
            };
            return self.modify(None, delete, insert);
        }
        if self.eat_word("WITH")? {
            let with = self.iri()?;
            let (delete, insert) = if self.eat_word("DELETE")? {
                let d = self.quads_in(BlankMode::Forbidden, VarMode::Allowed)?;
                let i = if self.eat_word("INSERT")? {
                    self.quads_in(BlankMode::Template, VarMode::Allowed)?
                } else {
                    Vec::new()
                };
                (d, i)
            } else if self.eat_word("INSERT")? {
                (
                    Vec::new(),
                    self.quads_in(BlankMode::Template, VarMode::Allowed)?,
                )
            } else {
                return self.unexpected("DELETE or INSERT after WITH");
            };
            return self.modify(Some(with), delete, insert);
        }
        self.err_at(
            at,
            format!(
                "expected an update operation (INSERT, DELETE, LOAD, CLEAR, DROP, CREATE, ADD, \
                 MOVE, COPY or WITH), found {}",
                describe(&self.tok)
            ),
        )
    }

    fn modify(
        &mut self,
        with: Option<Iri>,
        delete: Vec<QuadPattern>,
        insert: Vec<QuadPattern>,
    ) -> Result<UpdateOp> {
        let mut using = DatasetClause::default();
        let mut any = false;
        while self.eat_word("USING")? {
            any = true;
            if self.eat_word("NAMED")? {
                using.named.push(self.iri()?);
            } else {
                using.default.push(self.iri()?);
            }
        }
        self.expect_word("WHERE")?;
        let pattern = self.group_graph_pattern()?;
        Ok(UpdateOp::Modify {
            with,
            delete,
            insert,
            using: any.then_some(using),
            pattern,
        })
    }

    fn graph_ref_all(&mut self) -> Result<GraphTarget> {
        if self.eat_word("GRAPH")? {
            return Ok(GraphTarget::Named(self.iri()?));
        }
        if self.eat_word("DEFAULT")? {
            return Ok(GraphTarget::Default);
        }
        if self.eat_word("NAMED")? {
            return Ok(GraphTarget::AllNamed);
        }
        if self.eat_word("ALL")? {
            return Ok(GraphTarget::All);
        }
        self.unexpected("GRAPH, DEFAULT, NAMED or ALL")
    }

    fn graph_or_default(&mut self) -> Result<Option<Iri>> {
        if self.eat_word("DEFAULT")? {
            return Ok(None);
        }
        self.eat_word("GRAPH")?;
        Ok(Some(self.iri()?))
    }

    // ----- expressions -----

    /// `Constraint ::= BrackettedExpression | BuiltInCall | FunctionCall`, if one starts here.
    fn try_constraint(&mut self) -> Result<Option<Expr>> {
        if self.is("(") {
            return self.bracketted().map(Some);
        }
        self.try_builtin_or_function()
    }

    fn bracketted(&mut self) -> Result<Expr> {
        self.expect("(")?;
        let e = self.expression()?;
        self.expect(")")?;
        Ok(e)
    }

    /// A built-in call, an aggregate, `EXISTS`, or a function call `iri(args)`.
    fn try_builtin_or_function(&mut self) -> Result<Option<Expr>> {
        if matches!(self.tok, Tok::Iri(_) | Tok::PName(..)) {
            let at = self.start;
            let iri = self.iri()?;
            if !(self.is("(") || self.tok == Tok::Nil) {
                return self.err_at(at, "expected a function call");
            }
            let args = self.arg_list(true)?;
            return Ok(Some(Expr::Function(iri, args)));
        }
        let Tok::Word(w) = &self.tok else {
            return Ok(None);
        };
        let w = w.clone();
        let at = self.start;
        let upper = w.to_ascii_uppercase();
        if let Some(func) = match upper.as_str() {
            "COUNT" => Some(AggFunc::Count),
            "SUM" => Some(AggFunc::Sum),
            "MIN" => Some(AggFunc::Min),
            "MAX" => Some(AggFunc::Max),
            "AVG" => Some(AggFunc::Avg),
            "SAMPLE" => Some(AggFunc::Sample),
            "GROUP_CONCAT" => Some(AggFunc::GroupConcat),
            _ => None,
        } {
            if !self.aggregates {
                return self.err_at(
                    at,
                    format!("{w} is only allowed in SELECT, HAVING and ORDER BY"),
                );
            }
            self.advance()?;
            self.expect("(")?;
            let distinct = self.eat_word("DISTINCT")?;
            let was = std::mem::replace(&mut self.aggregates, false);
            let result = (|| -> Result<Aggregate> {
                if func == AggFunc::Count && self.eat("*")? {
                    self.expect(")")?;
                    return Ok(Aggregate {
                        func,
                        distinct,
                        expr: None,
                        separator: None,
                    });
                }
                let e = self.expression()?;
                let mut separator = None;
                if func == AggFunc::GroupConcat && self.eat(";")? {
                    self.expect_word("SEPARATOR")?;
                    self.expect("=")?;
                    let Tok::Str(s) = self.tok.clone() else {
                        return self.unexpected("a string");
                    };
                    self.advance()?;
                    separator = Some(s);
                }
                self.expect(")")?;
                Ok(Aggregate {
                    func,
                    distinct,
                    expr: Some(e),
                    separator,
                })
            })();
            self.aggregates = was;
            return Ok(Some(Expr::Aggregate(Box::new(result?))));
        }
        if upper == "BOUND" {
            self.advance()?;
            self.expect("(")?;
            let v = self.var()?;
            self.expect(")")?;
            return Ok(Some(Expr::Bound(v)));
        }
        if upper == "EXISTS" {
            self.advance()?;
            let g = self.group_graph_pattern()?;
            return Ok(Some(Expr::Exists(Box::new(g), false)));
        }
        if upper == "NOT" {
            self.advance()?;
            self.expect_word("EXISTS")?;
            let g = self.group_graph_pattern()?;
            return Ok(Some(Expr::Exists(Box::new(g), true)));
        }
        let Some((b, min, max)) = Builtin::lookup(&w) else {
            return Ok(None);
        };
        self.advance()?;
        let args = match b {
            Builtin::Concat | Builtin::Coalesce => self.arg_list(false)?,
            _ => {
                if self.tok == Tok::Nil {
                    self.advance()?;
                    Vec::new()
                } else {
                    self.expect("(")?;
                    let mut args = vec![self.expression()?];
                    while self.eat(",")? {
                        args.push(self.expression()?);
                    }
                    self.expect(")")?;
                    args
                }
            }
        };
        if args.len() < min || max.is_some_and(|m| args.len() > m) {
            let expected = match max {
                Some(m) if m == min => format!("{min}"),
                Some(m) => format!("{min} to {m}"),
                None => format!("at least {min}"),
            };
            return self.err_at(
                at,
                format!("{w} takes {expected} arguments, not {}", args.len()),
            );
        }
        Ok(Some(Expr::Builtin(b, args)))
    }

    /// `ArgList` (with `DISTINCT` refused outside aggregates) or `ExpressionList`.
    fn arg_list(&mut self, function: bool) -> Result<Vec<Expr>> {
        if self.tok == Tok::Nil {
            self.advance()?;
            return Ok(Vec::new());
        }
        self.expect("(")?;
        if function && self.is_word("DISTINCT") {
            return self.err_at(self.start, "DISTINCT is only allowed in aggregates");
        }
        let mut args = vec![self.expression()?];
        while self.eat(",")? {
            args.push(self.expression()?);
        }
        self.expect(")")?;
        Ok(args)
    }

    pub(crate) fn expression(&mut self) -> Result<Expr> {
        let mut e = self.and_expression()?;
        while self.eat("||")? {
            let r = self.and_expression()?;
            e = Expr::Or(Box::new(e), Box::new(r));
        }
        Ok(e)
    }

    fn and_expression(&mut self) -> Result<Expr> {
        let mut e = self.relational()?;
        while self.eat("&&")? {
            let r = self.relational()?;
            e = Expr::And(Box::new(e), Box::new(r));
        }
        Ok(e)
    }

    fn relational(&mut self) -> Result<Expr> {
        let left = self.additive()?;
        for (p, op) in [
            ("=", CmpOp::Eq),
            ("!=", CmpOp::Ne),
            ("<", CmpOp::Lt),
            (">", CmpOp::Gt),
            ("<=", CmpOp::Le),
            (">=", CmpOp::Ge),
        ] {
            if self.eat(p)? {
                let right = self.additive()?;
                return Ok(Expr::Cmp(op, Box::new(left), Box::new(right)));
            }
        }
        if self.eat_word("IN")? {
            let list = self.arg_list(false)?;
            return Ok(Expr::In(Box::new(left), list, false));
        }
        if self.is_word("NOT") {
            self.advance()?;
            self.expect_word("IN")?;
            let list = self.arg_list(false)?;
            return Ok(Expr::In(Box::new(left), list, true));
        }
        Ok(left)
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut e = self.multiplicative()?;
        loop {
            if self.eat("+")? {
                let r = self.multiplicative()?;
                e = Expr::Arith(ArithOp::Add, Box::new(e), Box::new(r));
            } else if self.eat("-")? {
                let r = self.multiplicative()?;
                e = Expr::Arith(ArithOp::Sub, Box::new(e), Box::new(r));
            } else if let Tok::Number(dt, lexical) = &self.tok
                && lexical.starts_with(['+', '-'])
            {
                // `?x +1`: a signed number continues the sum.
                let (dt, lexical) = (*dt, lexical.clone());
                self.advance()?;
                let negative = lexical.starts_with('-');
                let magnitude =
                    Term::Literal(Literal::typed(&lexical[1..], dt).expect("XSD datatype"));
                let mut r = Expr::Term(magnitude);
                loop {
                    if self.eat("*")? {
                        let u = self.unary()?;
                        r = Expr::Arith(ArithOp::Mul, Box::new(r), Box::new(u));
                    } else if self.eat("/")? {
                        let u = self.unary()?;
                        r = Expr::Arith(ArithOp::Div, Box::new(r), Box::new(u));
                    } else {
                        break;
                    }
                }
                let op = if negative { ArithOp::Sub } else { ArithOp::Add };
                e = Expr::Arith(op, Box::new(e), Box::new(r));
            } else {
                return Ok(e);
            }
        }
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut e = self.unary()?;
        loop {
            if self.eat("*")? {
                let r = self.unary()?;
                e = Expr::Arith(ArithOp::Mul, Box::new(e), Box::new(r));
            } else if self.eat("/")? {
                let r = self.unary()?;
                e = Expr::Arith(ArithOp::Div, Box::new(e), Box::new(r));
            } else {
                return Ok(e);
            }
        }
    }

    fn unary(&mut self) -> Result<Expr> {
        if self.eat("!")? {
            return Ok(Expr::Not(Box::new(self.primary()?)));
        }
        if self.eat("+")? {
            return Ok(Expr::Plus(Box::new(self.primary()?)));
        }
        if self.eat("-")? {
            return Ok(Expr::Neg(Box::new(self.primary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr> {
        if self.is("(") {
            return self.bracketted();
        }
        if let Some(v) = self.var_token()? {
            return Ok(Expr::Var(v));
        }
        if matches!(self.tok, Tok::Iri(_) | Tok::PName(..)) {
            let iri = self.iri()?;
            if self.is("(") || self.tok == Tok::Nil {
                let args = self.arg_list(true)?;
                return Ok(Expr::Function(iri, args));
            }
            return Ok(Expr::Term(Term::Iri(iri)));
        }
        if let Tok::Str(s) = &self.tok {
            let s = s.clone();
            return self.rdf_literal(s).map(Expr::Term);
        }
        if let Some(t) = self.number_term()? {
            return Ok(Expr::Term(t));
        }
        if let Some(t) = self.boolean_term()? {
            return Ok(Expr::Term(t));
        }
        if let Some(e) = self.try_builtin_or_function()? {
            return Ok(e);
        }
        self.unexpected("an expression")
    }
}

fn template_triple(t: TriplePattern) -> TemplateTriple {
    let predicate = match t.predicate {
        Pred::Var(v) => TermPat::Var(v),
        Pred::Path(Path::Iri(i)) => TermPat::Term(Term::Iri(i)),
        Pred::Path(_) => unreachable!("templates are parsed without paths"),
    };
    TemplateTriple {
        subject: t.subject,
        predicate,
        object: t.object,
    }
}

impl Query {
    fn new(form: Form, pattern: Group, position: usize) -> Query {
        Query {
            form,
            dataset: None,
            pattern,
            group_by: Vec::new(),
            having: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: 0,
            values: None,
            position,
            base: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(q: &str) -> Query {
        parse_query(q, Some("http://example.org/base/")).unwrap_or_else(|e| panic!("{q}: {e}"))
    }

    fn bad(q: &str) -> (String, usize) {
        match parse_query(q, Some("http://example.org/")) {
            Err(Error::QuerySyntax { message, position }) => (message, position),
            other => panic!("{q}: expected a syntax error, got {other:?}"),
        }
    }

    #[test]
    fn tokens_follow_the_grammar() {
        ok("PREFIX : <http://ex/> SELECT * { :a :b.c :d . }");
        ok("SELECT ?x { ?x <p> 1.5e3, .5, 1.0, -2, +3, 1.e2 }");
        ok("SELECT (?x+1 AS ?y) (2-3*4 AS ?z) { }");
        ok("SELECT * { ?s ?p '''long\n''string''' }");
        ok("SELECT * { ?s ?p \"\\u00e9\\U0001F600\"@en-US }");
        ok("SELECT * WHERE { ?s ?p ?o FILTER(?o<?s && ?o>3) }");
        ok("ASK { ?s <p>/^<q>*|!(<r>|^a) ?o }");
        ok("SELECT * { ?s ?p ( 1 [ <q> 2 ] () ) }");
        ok("base <http://x/> prefix p: <y#> select * { p:a p:b <c> }");
    }

    #[test]
    fn signed_numbers_continue_sums() {
        let q = ok("SELECT (1-2 AS ?x) {}");
        let Form::Select {
            projection: Some(p),
            ..
        } = q.form
        else {
            panic!()
        };
        assert!(matches!(p[0].expr, Some(Expr::Arith(ArithOp::Sub, _, _))));
    }

    #[test]
    fn errors_have_positions() {
        assert_eq!(bad("SELECT * { ?s ?p }").1, 17);
        assert!(
            bad("SELECT * WHERE { ?x <p> \"x\"@1 }")
                .0
                .contains("language tag")
        );
        assert!(
            bad("SELECT * { ex:a ?p ?o }")
                .0
                .contains("undeclared prefix")
        );
        assert!(
            bad("SELECT * { _:a ?p ?o OPTIONAL { _:a ?q ?r } }")
                .0
                .contains("_:a")
        );
        assert!(bad("SELECT * { } BINDINGS ?x { }").0.contains("BINDINGS"));
        let (m, at) = bad("SELECT (COUNT(*) AS ?c) { FILTER(COUNT(*) > 1) }");
        assert!(m.contains("only allowed"), "{m}");
        assert_eq!(at, 33);
    }

    #[test]
    fn updates_parse() {
        let (ops, _) = parse_update(
            "PREFIX : <http://ex/> INSERT DATA { :a :b :c . GRAPH :g { :x :y _:z } } ; \
             DELETE { ?s ?p ?o } INSERT { ?s ?p [ :q 1 ] } USING :g WHERE { ?s ?p ?o } ; \
             CLEAR SILENT GRAPH :g ; DROP ALL ; COPY DEFAULT TO :h ; MOVE GRAPH :h TO DEFAULT",
            None,
        )
        .unwrap();
        assert_eq!(ops.len(), 6);
        assert!(parse_update("INSERT DATA { ?s <http://p> 1 }", None).is_err());
        assert!(parse_update("DELETE DATA { _:a <http://p> 1 }", None).is_err());
        assert!(
            parse_update(
                "INSERT DATA { _:a <http://p> 1 } ; INSERT DATA { _:a <http://p> 2 }",
                None
            )
            .is_err()
        );
        assert!(parse_update("", None).unwrap().0.is_empty());
        assert!(parse_update("CLEAR ALL ;", None).is_ok());
        assert!(parse_update("CLEAR ALL ;;", None).is_err());
    }
}
