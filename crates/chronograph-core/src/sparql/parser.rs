//! The grammar of SPARQL 1.1 (section 19) with what the SPARQL 1.2 working draft of 22 December
//! 2026 adds to it: triple terms, reified triples, annotations, base directions, `VERSION` and
//! repeated negation. A tokenizer and a recursive-descent parser for queries and update requests.
//! Errors are [`Error::QuerySyntax`] with the byte offset of the problem.
//!
//! Everything that walks a query (this parser, the translation to the algebra, the evaluation and
//! dropping the trees) recurses along its nesting, which is limited to [`MAX_NESTING`] levels.
//! What a text can repeat without nesting (the operands of an operator, the elements of a group,
//! the steps of a path) is a list in the trees, so the length of a text costs no stack.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Boxed as Result;
use super::ast::*;
use crate::cancel;
use crate::error::{self, Error};
use crate::rdf::iri::{self, is_pn_chars, is_pn_chars_base, is_pn_chars_u};
use crate::rdf::lex::hex_digits;
use crate::rdf::{self, xsd};
use crate::rdf::{
    BaseDirection, Iri, Literal, RDF_FIRST, RDF_NIL, RDF_REIFIES, RDF_REST, RDF_TYPE, Term,
    is_language_tag,
};

/// The deepest nesting of a query or an update request: group graph patterns, subqueries,
/// brackets in expressions and paths, argument lists, collections, blank node property lists,
/// triple terms, reified triples and annotations, all counted together.
pub(crate) const MAX_NESTING: usize = 128;

/// The versions of SPARQL that a text can announce (section 4.4.1 of SPARQL 1.2).
const VERSIONS: [&str; 3] = ["1.1", "1.2", "1.2-basic"];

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
    /// `@tag` or `@tag--dir`: the language tag and the base direction, as they are written.
    Lang(String, Option<String>),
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
        Tok::Lang(l, None) => format!("@{l}"),
        Tok::Lang(l, Some(d)) => format!("@{l}--{d}"),
        Tok::Number(_, n) => n.clone(),
        Tok::Str(s) => format!("{s:?}"),
        Tok::Word(w) => w.clone(),
        Tok::P(p) => format!("'{p}'"),
        Tok::Nil => "'()'".into(),
        Tok::Anon => "'[]'".into(),
        Tok::Eof => "the end of the text".into(),
    }
}

fn syntax_error(position: usize, message: impl Into<String>) -> Box<Error> {
    Box::new(Error::QuerySyntax {
        message: message.into(),
        position,
    })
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

/// `InvalidArgument` unless a query can write a `?` and `name` for a variable (the production
/// `VARNAME`).
pub(super) fn check_variable_name(name: &str) -> crate::error::Result<()> {
    let mut chars = name.chars();
    if chars.next().is_some_and(is_varname_start) && chars.all(is_varname_char) {
        return Ok(());
    }
    Err(Error::InvalidArgument(format!(
        "{name:?} is not the name of a variable: letters, digits and _"
    )))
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

/// Where a triple term stands, which decides what it may contain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TripleIn {
    /// `TripleTerm`: a pattern, a template or the data of an update (which exclude blank nodes and
    /// variables themselves, see [`BlankMode`] and [`VarMode`]).
    Triples,
    /// `TripleTermData`: a row of `VALUES`.
    Values,
    /// `ExprTripleTerm`.
    Expression,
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
    /// Where the token before the current one ends.
    last_end: usize,
    base: Option<String>,
    prefixes: HashMap<String, String>,
    /// `base` and `prefixes` as declarations, once a `SERVICE` needs them.
    declarations: Option<Arc<str>>,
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
    parameters: HashMap<Var, Term>,
    graph_vars: HashMap<Var, usize>,
    in_subquery: bool,
    /// Whether aggregates are allowed in the current expression.
    aggregates: bool,
    /// The constructs around the current token that can contain themselves.
    depth: usize,
}

/// Parses a query. `base` is the base IRI of relative references (before any `BASE`).
pub(crate) fn parse_query(text: &str, base: Option<&str>) -> error::Result<Query> {
    Parser::new(text, base)
        .and_then(|mut p| {
            p.prologue()?;
            let mut q = p.query()?;
            p.expect_eof()?;
            q.base = p.base.clone();
            Ok(q)
        })
        .map_err(|e| *e)
}

/// The namespaces that the prologue of a query declares, by prefix.
pub(super) fn prefixes(text: &str, base: Option<&str>) -> error::Result<HashMap<String, String>> {
    Parser::new(text, base)
        .and_then(|mut p| {
            p.prologue()?;
            Ok(p.prefixes)
        })
        .map_err(|e| *e)
}

#[cfg(test)]
pub(crate) fn parse_update(text: &str, base: Option<&str>) -> error::Result<Vec<Operation>> {
    Ok(parse_update_with(text, base, &[])?.ops)
}

/// Reads parameters as RDF terms where the grammar needs ground data or graph IRIs.
pub(super) fn parse_update_with(
    text: &str,
    base: Option<&str>,
    bindings: &[(Var, Term)],
) -> error::Result<super::Update> {
    Parser::new(text, base)
        .and_then(|mut p| {
            p.parameters.extend(bindings.iter().cloned());
            let mut ops = Vec::new();
            loop {
                p.prologue()?;
                if p.tok == Tok::Eof {
                    break;
                }
                p.op += 1;
                ops.push(Operation {
                    base: p.base.clone(),
                    op: p.update1()?,
                });
                if p.tok == Tok::P(";") {
                    p.advance()?;
                    continue;
                }
                break;
            }
            p.expect_eof()?;
            Ok(super::Update {
                ops,
                graph_vars: p.graph_vars,
            })
        })
        .map_err(|e| *e)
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
            last_end: 0,
            base: base.map(str::to_owned),
            prefixes: HashMap::new(),
            declarations: None,
            anon: 0,
            labels: HashMap::new(),
            template_labels: HashMap::new(),
            scope: 0,
            next_scope: 0,
            op: 0,
            blank_mode: BlankMode::Pattern,
            var_mode: VarMode::Allowed,
            parameters: HashMap::new(),
            graph_vars: HashMap::new(),
            in_subquery: false,
            aggregates: false,
            depth: 0,
        };
        if text.starts_with('\u{FEFF}') {
            p.pos = 3;
        }
        p.advance()?;
        Ok(p)
    }

    fn err_at<T>(&self, at: usize, message: impl Into<String>) -> Result<T> {
        Err(syntax_error(at.min(self.text.len()), message))
    }

    fn unexpected<T>(&self, expected: &str) -> Result<T> {
        self.err_at(
            self.start,
            format!("expected {expected}, found {}", describe(&self.tok)),
        )
    }

    /// Enters a construct that can contain itself; the current token opens it. Every recursion
    /// of the parser passes here, and an error ends the parse, so only success leaves again.
    fn enter(&mut self) -> Result<()> {
        if self.depth == MAX_NESTING {
            return self.err_at(
                self.start,
                format!("nested more than {MAX_NESTING} levels deep"),
            );
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    /// The delimiter `p` that opens a level (see [`Parser::enter`]).
    fn open(&mut self, p: &str) -> Result<()> {
        if self.is(p) {
            self.enter()?;
        }
        self.expect(p)
    }

    /// The delimiter `p` that closes the level its counterpart opened.
    fn close(&mut self, p: &str) -> Result<()> {
        self.expect(p)?;
        self.leave();
        Ok(())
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
        cancel::poll();
        self.last_end = self.pos;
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
                for op in ["<<(", "<<"] {
                    if self.text[start..].starts_with(op) {
                        self.pos += op.len();
                        return Ok(Tok::P(op));
                    }
                }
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
                self.lang_dir(start)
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
                let rest = &self.text[self.pos..];
                let ops = [")>>", "&&", "||", "!=", ">=", ">>", "^^", "{|", "|}"];
                if let Some(op) = ops.into_iter().find(|op| rest.starts_with(op)) {
                    self.pos += op.len();
                    return Ok(Tok::P(op));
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
                    '~' => "~",
                    _ => return self.err_at(start, format!("unexpected character {c:?}")),
                };
                self.pos += 1;
                Ok(Tok::P(one))
            }
        }
    }

    /// `LANG_DIR` after its `@`, which is at `start`: `[a-zA-Z]+ ('-' [a-zA-Z0-9]+)* ('--'
    /// [a-zA-Z]+)?`.
    fn lang_dir(&mut self, start: usize) -> Result<Tok> {
        let mut tag = self.take_while(|c| c.is_ascii_alphabetic());
        if tag.is_empty() {
            return self.err_at(start, "invalid language tag");
        }
        let after = |p: &Self, k: usize, f: fn(&u8) -> bool| p.peek_byte(k).is_some_and(|b| f(&b));
        while self.peek_byte(0) == Some(b'-') && after(self, 1, u8::is_ascii_alphanumeric) {
            self.pos += 1;
            tag.push('-');
            tag += &self.take_while(|c| c.is_ascii_alphanumeric());
        }
        let mut direction = None;
        if self.text[self.pos..].starts_with("--") && after(self, 2, u8::is_ascii_alphabetic) {
            self.pos += 2;
            direction = Some(self.take_while(|c| c.is_ascii_alphabetic()));
        }
        Ok(Tok::Lang(tag, direction))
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
                    let Some(ch) = hex_digits(rest, 1, len).and_then(char::from_u32) else {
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
        // Without digits an `e` is no exponent: it starts the next token.
        let exponent_at = |k: usize| {
            let sign = usize::from(matches!(b.get(k + 1), Some(b'+' | b'-')));
            matches!(b.get(k), Some(b'e' | b'E'))
                && b.get(k + 1 + sign).is_some_and(u8::is_ascii_digit)
        };
        let mut kind = xsd::INTEGER;
        if k < b.len() && b[k] == b'.' && b.get(k + 1).is_some_and(|d| d.is_ascii_digit()) {
            k += 1;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            kind = xsd::DECIMAL;
        } else if k < b.len() && b[k] == b'.' && int_digits > 0 && exponent_at(k + 1) {
            // `1.e5`: a double with an empty fraction.
            k += 1;
        }
        if exponent_at(k) {
            k += 2; // `e` and the sign or the first digit
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            kind = xsd::DOUBLE;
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
                    self.pos += 3;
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
                        let code = hex_digits(self.text, self.pos, len);
                        let Some(ch) = code.and_then(char::from_u32) else {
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
                Some(b) => {
                    iri::resolve(b, reference).map_err(|e| syntax_error(at, e.to_string()))?
                }
                None => {
                    return self.err_at(
                        at,
                        format!("relative IRI <{reference}> without a base IRI (add BASE)"),
                    );
                }
            }
        };
        Iri::new(&absolute).map_err(|e| syntax_error(at, e.to_string()))
    }

    fn expand(&self, at: usize, prefix: &str, local: &str) -> Result<Iri> {
        let Some(ns) = self.prefixes.get(prefix) else {
            return self.err_at(at, format!("undeclared prefix {prefix:?}"));
        };
        let full = format!("{ns}{local}");
        Iri::new(&full).map_err(|e| syntax_error(at, e.to_string()))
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
        self.declarations = None;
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
            } else if self.eat_word("VERSION")? {
                self.version()?;
            } else {
                return Ok(());
            }
        }
    }

    /// The declarations that hold here, one in each line, those of prefixes in the order of their names.
    fn declarations(&mut self) -> Arc<str> {
        let (base, prefixes) = (&self.base, &self.prefixes);
        let made = self.declarations.get_or_insert_with(|| {
            let mut out = String::new();
            if let Some(base) = base {
                out.push_str(&format!("BASE <{base}>\n"));
            }
            let mut prefixes: Vec<_> = prefixes.iter().collect();
            prefixes.sort();
            for (name, iri) in prefixes {
                out.push_str(&format!("PREFIX {name}: <{iri}>\n"));
            }
            out.into()
        });
        made.clone()
    }

    /// `VersionSpecifier`: a short string. The version only announces what the text uses, but one
    /// that this parser does not know may mean something else by it.
    fn version(&mut self) -> Result<()> {
        let written = &self.text[self.start..];
        let long = written.starts_with("\"\"\"") || written.starts_with("'''");
        match &self.tok {
            Tok::Str(v) if VERSIONS.contains(&v.as_str()) && !long => self.advance(),
            Tok::Str(v) if !long => self.err_at(
                self.start,
                format!(
                    "unknown version {v:?} of SPARQL (known: {})",
                    VERSIONS.join(", ")
                ),
            ),
            _ => self.unexpected("a version such as \"1.2\", in one pair of quotes"),
        }
    }

    /// `String ( LANG_DIR | '^^' iri )?` after the string token.
    fn rdf_literal(&mut self, lexical: String) -> Result<Term> {
        self.advance()?;
        if let Tok::Lang(tag, direction) = &self.tok {
            let at = self.start;
            if !is_language_tag(tag) {
                return self.err_at(at, format!("{tag:?} is not a well-formed language tag"));
            }
            let literal = match direction {
                None => Literal::lang(&lexical, tag),
                Some(d) => match BaseDirection::parse(d) {
                    Some(d) => Literal::dir_lang(&lexical, tag, d),
                    None => {
                        let message = format!("the base direction is ltr or rtl, not {d:?}");
                        return self.err_at(at, message);
                    }
                },
            };
            self.advance()?;
            return literal
                .map(Term::Literal)
                .map_err(|e| syntax_error(at, e.to_string()));
        }
        if self.eat("^^")? {
            let at = self.start;
            let dt = self.iri()?;
            return Literal::typed(&lexical, dt.as_str())
                .map(Term::Literal)
                .map_err(|e| syntax_error(at, e.to_string()));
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
        if self.is("<<(") {
            let TermPat::Term(t) = self.triple_term(TripleIn::Values)? else {
                unreachable!("a triple term of IRIs and literals")
            };
            return Ok(Some(t));
        }
        self.unexpected("an IRI, a literal, a triple term or UNDEF")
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
            if self.var_mode == VarMode::Forbidden && !self.parameters.contains_key(&v) {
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

    /// `VarOrTerm` (without collections, blank node property lists and reified triples).
    fn var_or_term(&mut self) -> Result<Option<TermPat>> {
        if let Some(v) = self.var_token()? {
            if self.var_mode == VarMode::Forbidden {
                return Ok(Some(TermPat::Term(self.parameters[&v].clone())));
            }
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
            Tok::P("<<(") => return self.triple_term(TripleIn::Triples).map(Some),
            _ => {}
        }
        Ok(self.boolean_term()?.map(TermPat::Term))
    }

    fn var_or_iri(&mut self) -> Result<TermPat> {
        if self.var_mode == VarMode::Forbidden {
            return Ok(TermPat::Term(Term::Iri(self.parameter_iri()?)));
        }
        if let Some(v) = self.var_token()? {
            return Ok(TermPat::Var(v));
        }
        Ok(TermPat::Term(Term::Iri(self.iri()?)))
    }

    fn parameter_iri(&mut self) -> Result<Iri> {
        let at = self.start;
        if let Some(v) = self.var_token()? {
            return match self.parameters.get(&v) {
                Some(Term::Iri(i)) => Ok(i.clone()),
                _ => self.err_at(at, format!("expected an IRI for ?{v}")),
            };
        }
        self.iri()
    }

    fn graph_name(&mut self) -> Result<TermPat> {
        let at = self.start;
        let name = self.var_or_iri()?;
        if self.op != 0
            && !self.in_subquery
            && let TermPat::Var(v) = &name
        {
            self.graph_vars.entry(v.clone()).or_insert(at);
        }
        Ok(name)
    }

    /// `Verb`: a variable, an IRI or `a`.
    fn simple_verb(&mut self) -> Result<TermPat> {
        if matches!(&self.tok, Tok::Word(w) if w == "a") {
            self.advance()?;
            return Ok(TermPat::Term(Term::iri_unchecked(RDF_TYPE.into())));
        }
        self.var_or_iri()
    }

    // ----- triple terms, reified triples and annotations (section 4.3 of SPARQL 1.2) -----

    /// `<<( s p o )>>`.
    fn triple_term(&mut self, place: TripleIn) -> Result<TermPat> {
        let at = self.start;
        self.open("<<(")?;
        let s = self.triple_part(place, true)?;
        let p = match place {
            TripleIn::Values if matches!(self.tok, Tok::Var(_)) => {
                return self.unexpected("an IRI");
            }
            _ => self.simple_verb()?,
        };
        let o = self.triple_part(place, false)?;
        self.close(")>>")?;
        self.triple(at, s, p, o)
    }

    /// The subject or the object of a triple term.
    fn triple_part(&mut self, place: TripleIn, subject: bool) -> Result<TermPat> {
        let allowed = match &self.tok {
            Tok::Nil => false,
            Tok::Iri(_) | Tok::PName(..) => true,
            Tok::Var(_) => place != TripleIn::Values,
            Tok::Blank(_) | Tok::Anon => place == TripleIn::Triples,
            // A pattern may ask for a subject that no triple has.
            _ => place == TripleIn::Triples || !subject,
        };
        if allowed {
            if self.is("<<(") {
                return self.triple_term(place);
            }
            if let Some(t) = self.var_or_term()? {
                return Ok(t);
            }
        }
        self.unexpected(match (place, subject) {
            (TripleIn::Triples, _) => {
                "a variable, an IRI, a blank node, a literal or a triple term"
            }
            (TripleIn::Values, true) => "an IRI",
            (TripleIn::Values, false) => "an IRI, a literal or a triple term",
            (TripleIn::Expression, true) => "a variable or an IRI",
            (TripleIn::Expression, false) => "a variable, an IRI, a literal or a triple term",
        })
    }

    /// The triple term of `s`, `p` and `o`, for a construct at `at`.
    fn triple(&self, at: usize, s: TermPat, p: TermPat, o: TermPat) -> Result<TermPat> {
        if o.nesting() >= rdf::MAX_NESTING {
            let message = format!(
                "triple terms are nested more than {} levels deep",
                rdf::MAX_NESTING
            );
            return self.err_at(at, message);
        }
        Ok(TermPat::triple(s, p, o))
    }

    /// `ReifiedTriple`: `<< s p o ~ r >>` stands for the reifier `r`, about which it adds a triple
    /// to `out`.
    fn reified_triple(&mut self, out: &mut Vec<TriplePattern>) -> Result<TermPat> {
        let at = self.start;
        self.open("<<")?;
        let s = self.reified_part(out)?;
        let p = self.simple_verb()?;
        let o = self.reified_part(out)?;
        let r = if self.is("~") {
            self.reifier()?
        } else {
            self.new_reifier(at)?
        };
        self.close(">>")?;
        let triple = self.triple(at, s, p, o)?;
        out.push(reifies(r.clone(), triple));
        Ok(r)
    }

    fn reified_part(&mut self, out: &mut Vec<TriplePattern>) -> Result<TermPat> {
        if self.is("<<") {
            return self.reified_triple(out);
        }
        self.triple_part(TripleIn::Triples, false)
    }

    /// `Reifier`: `~` and the name of the reifier, a new blank node if there is none.
    fn reifier(&mut self) -> Result<TermPat> {
        let at = self.start;
        self.expect("~")?;
        match self.tok {
            Tok::Var(_) | Tok::Iri(_) | Tok::PName(..) | Tok::Blank(_) | Tok::Anon => {
                Ok(self.var_or_term()?.expect("a term starts here"))
            }
            _ => self.new_reifier(at),
        }
    }

    fn new_reifier(&mut self, at: usize) -> Result<TermPat> {
        if self.blank_mode == BlankMode::Forbidden {
            return self.err_at(
                at,
                "a reifier without a name is a blank node, which is not allowed here (DELETE \
                 templates and data): name it, as in ~ ?r",
            );
        }
        self.blank(at, None)
    }

    /// `Annotation` (with `paths` `AnnotationPath`) after the triple `s p o`: each reifier, and each
    /// annotation block that does not follow one, reifies the triple, and a block says more about
    /// its reifier.
    fn annotations(
        &mut self,
        (s, p, o): (&TermPat, Option<&TermPat>, &TermPat),
        out: &mut Vec<TriplePattern>,
        paths: bool,
    ) -> Result<()> {
        let mut last = None;
        let mut triple: Option<TermPat> = None;
        while self.is("~") || self.is("{|") {
            let at = self.start;
            let triple = match &triple {
                Some(t) => t.clone(),
                None => {
                    let Some(p) = p else {
                        return self.err_at(
                            at,
                            "a property path cannot be annotated, only a triple whose predicate is \
                             an IRI or a variable",
                        );
                    };
                    let t = self.triple(at, s.clone(), p.clone(), o.clone())?;
                    triple.insert(t).clone()
                }
            };
            if self.is("~") {
                let r = self.reifier()?;
                out.push(reifies(r.clone(), triple));
                last = Some(r);
                continue;
            }
            let r = match last.take() {
                Some(r) => r,
                None => {
                    let r = self.new_reifier(at)?;
                    out.push(reifies(r.clone(), triple));
                    r
                }
            };
            self.open("{|")?;
            self.property_list_not_empty(r, out, paths)?;
            self.close("|}")?;
        }
        Ok(())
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
        // The template has blank nodes of its own, which are new in every solution.
        let template = triples.iter().cloned().map(template_triple);
        let template = template.map(|t| new_blanks(&t)).collect();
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
                        let at = self.start;
                        Some((self.var()?, at))
                    } else {
                        None
                    };
                    self.expect(")")?;
                    q.group_by.push((e, v));
                } else if let Some(v) = self.var_token()? {
                    q.group_by.push((Expr::Var(v), None));
                } else if let Some(e) = self.try_call()? {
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
                let at = self.start;
                match self.try_constraint()? {
                    Some(e) => q.having.push((e, at)),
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
            let mut seen = HashSet::new();
            loop {
                let at = self.start;
                let Some(v) = self.var_token()? else {
                    break;
                };
                if !seen.insert(v.clone()) {
                    return self.err_at(at, format!("VALUES lists ?{v} twice"));
                }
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
        self.open("{")?;
        let group = if self.is_word("SELECT") {
            let saved = std::mem::replace(&mut self.in_subquery, true);
            let sub = self.select_query(true)?;
            self.in_subquery = saved;
            Group::SubSelect(Box::new(sub))
        } else {
            let saved = (self.scope, self.aggregates);
            self.scope = self.new_scope();
            self.aggregates = false;
            let mut elems = Vec::new();
            while !self.is("}") {
                self.element(&mut elems)?;
            }
            (self.scope, self.aggregates) = saved;
            Group::Elems(elems)
        };
        self.close("}")?;
        Ok(group)
    }

    /// Reads one element of a group graph pattern (and the `.` after it).
    fn element(&mut self, out: &mut Vec<Elem>) -> Result<()> {
        if self.starts_triples() {
            let mut triples = Vec::new();
            self.triples_block(&mut triples, true)?;
            out.push(Elem::Triples(triples));
            return Ok(());
        }
        let elem = if self.is("{") {
            self.union()?
        } else if self.eat_word("OPTIONAL")? {
            Elem::Optional(self.group_graph_pattern()?)
        } else if self.eat_word("MINUS")? {
            Elem::Minus(self.group_graph_pattern()?)
        } else if self.is_word("GRAPH") || self.is_word("SERVICE") {
            self.graph_or_service()?
        } else if self.eat_word("FILTER")? {
            match self.try_constraint()? {
                Some(e) => Elem::Filter(e),
                None => return self.unexpected("a constraint after FILTER"),
            }
        } else {
            self.assignment()?
        };
        // A new basic graph pattern starts after any element but a filter.
        if !matches!(elem, Elem::Filter(_)) {
            self.scope = self.new_scope();
        }
        out.push(elem);
        self.eat(".")?;
        Ok(())
    }

    /// `{ A } UNION { B } ...` (or a single nested group).
    fn union(&mut self) -> Result<Elem> {
        let mut groups = vec![self.group_graph_pattern()?];
        while self.eat_word("UNION")? {
            if !self.is("{") {
                return self.unexpected("'{' after UNION");
            }
            groups.push(self.group_graph_pattern()?);
        }
        Ok(Elem::Union(groups))
    }

    fn graph_or_service(&mut self) -> Result<Elem> {
        let graph = self.is_word("GRAPH");
        self.advance()?;
        let silent = !graph && self.eat_word("SILENT")?;
        let name = if graph {
            self.graph_name()?
        } else {
            self.var_or_iri()?
        };
        let start = self.start;
        let group = self.group_graph_pattern()?;
        Ok(if graph {
            Elem::Graph(name, group)
        } else {
            Elem::Service {
                silent,
                name,
                group,
                prologue: self.declarations(),
                text: self.text[start..self.last_end].into(),
            }
        })
    }

    /// `BIND` or `VALUES`.
    fn assignment(&mut self) -> Result<Elem> {
        if self.eat_word("BIND")? {
            self.expect("(")?;
            let e = self.expression()?;
            self.expect_word("AS")?;
            let at = self.start;
            let v = self.var()?;
            self.expect(")")?;
            return Ok(Elem::Bind(e, v, at));
        }
        if self.eat_word("VALUES")? {
            return Ok(Elem::Values(self.data_block()?));
        }
        self.err_at(
            self.start,
            format!(
                "unexpected {} in a group graph pattern",
                describe(&self.tok)
            ),
        )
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
            Tok::P("(" | "[" | "<<" | "<<(") => true,
            Tok::Word(w) => w.eq_ignore_ascii_case("true") || w.eq_ignore_ascii_case("false"),
            _ => false,
        }
    }

    /// `TriplesBlock` (with paths) or, with `paths` false, `TriplesTemplate`.
    fn triples_block(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<()> {
        loop {
            self.triples_same_subject(out, paths)?;
            let dot = self.eat(".")?;
            if !self.starts_triples() {
                return Ok(());
            }
            if !dot {
                return self.unexpected("'.' before the next triple");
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

    /// `Collection` or `BlankNodePropertyList` (or their path forms) or `ReifiedTriple`; returns
    /// the node.
    fn triples_node(&mut self, out: &mut Vec<TriplePattern>, paths: bool) -> Result<TermPat> {
        let at = self.start;
        if self.is("<<") {
            return self.reified_triple(out);
        }
        if self.is("[") {
            self.open("[")?;
            let node = self.blank(at, None)?;
            self.property_list_not_empty(node.clone(), out, paths)?;
            self.close("]")?;
            return Ok(node);
        }
        if self.is("(") {
            self.open("(")?;
            let mut items = Vec::new();
            while !self.is(")") {
                items.push(self.graph_node(out, paths)?);
            }
            self.close(")")?;
            return self.collection(at, items, out);
        }
        self.unexpected("a subject")
    }

    /// The triples of the list `items` that starts at `at`; returns its first node.
    fn collection(
        &mut self,
        at: usize,
        items: Vec<TermPat>,
        out: &mut Vec<TriplePattern>,
    ) -> Result<TermPat> {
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
        Ok(nodes[0].clone())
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
            let bracket = self.is("(");
            let predicate = self.verb(paths)?;
            let simple = (!bracket).then(|| simple_predicate(&predicate)).flatten();
            loop {
                let object = self.graph_node(out, paths)?;
                out.push(TriplePattern {
                    subject: subject.clone(),
                    predicate: predicate.clone(),
                    object: object.clone(),
                });
                self.annotations((&subject, simple.as_ref(), &object), out, paths)?;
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
        if paths && !matches!(self.tok, Tok::Var(_)) {
            return Ok(Pred::Path(self.path_alternative()?));
        }
        Ok(match self.simple_verb()? {
            TermPat::Var(v) => Pred::Var(v),
            TermPat::Term(Term::Iri(i)) => Pred::Path(Path::Iri(i)),
            other => unreachable!("a verb is a variable or an IRI, not {other:?}"),
        })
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

    /// `PathEltOrInverse`: a primary path with an optional `^` before and one of `?`, `*` and
    /// `+` after it.
    fn path_elt_or_inverse(&mut self) -> Result<Path> {
        let inverse = self.eat("^")?;
        let mut path = if self.is("(") {
            self.open("(")?;
            let p = self.path_alternative()?;
            self.close(")")?;
            p
        } else {
            self.path_primary()?
        };
        for (p, closure) in [
            ("?", Path::ZeroOrOne as fn(Box<Path>) -> Path),
            ("*", Path::ZeroOrMore),
            ("+", Path::OneOrMore),
        ] {
            if self.eat(p)? {
                path = closure(Box::new(path));
                break;
            }
        }
        Ok(if inverse {
            Path::Inverse(Box::new(path))
        } else {
            path
        })
    }

    /// A predicate or a negated property set.
    fn path_primary(&mut self) -> Result<Path> {
        if matches!(&self.tok, Tok::Word(w) if w == "a") {
            self.advance()?;
            return Ok(Path::Iri(Iri::unchecked(RDF_TYPE.into())));
        }
        if let Some(i) = self.try_iri()? {
            return Ok(Path::Iri(i));
        }
        if !self.eat("!")? {
            return self.unexpected("a property path");
        }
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
        Ok(Path::Negated(set))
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
    fn quads(&mut self, mut pattern: Option<&mut Vec<Elem>>) -> Result<Vec<QuadPattern>> {
        self.expect("{")?;
        let mut out = Vec::new();
        loop {
            if self.is("}") {
                self.advance()?;
                return Ok(out);
            }
            if self.eat_word("GRAPH")? {
                let at = self.start;
                let name = if matches!(self.tok, Tok::Var(_)) {
                    self.graph_name()?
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
                if let Some(elems) = &mut pattern {
                    let inner = if triples.is_empty() {
                        Vec::new()
                    } else {
                        vec![Elem::Triples(triples.clone())]
                    };
                    elems.push(Elem::Graph(name.clone(), Group::Elems(inner)));
                }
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
            if let Some(elems) = &mut pattern {
                elems.push(Elem::Triples(triples.clone()));
            }
            out.extend(triples.into_iter().map(|t| QuadPattern {
                graph: None,
                triple: template_triple(t),
            }));
        }
    }

    fn quads_in(&mut self, blank: BlankMode, vars: VarMode) -> Result<Vec<QuadPattern>> {
        self.read_quads(blank, vars, None)
    }

    fn read_quads(
        &mut self,
        blank: BlankMode,
        vars: VarMode,
        pattern: Option<&mut Vec<Elem>>,
    ) -> Result<Vec<QuadPattern>> {
        let was_b = std::mem::replace(&mut self.blank_mode, blank);
        let was_v = std::mem::replace(&mut self.var_mode, vars);
        let out = self.quads(pattern);
        self.blank_mode = was_b;
        self.var_mode = was_v;
        out
    }

    // ----- updates -----

    fn update1(&mut self) -> Result<UpdateOp> {
        let at = self.start;
        if self.eat_word("LOAD")? {
            let silent = self.eat_word("SILENT")?;
            let source = self.parameter_iri()?;
            let into = if self.eat_word("INTO")? {
                self.expect_word("GRAPH")?;
                Some(self.parameter_iri()?)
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
                graph: self.parameter_iri()?,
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
                let mut elems = Vec::new();
                let delete =
                    self.read_quads(BlankMode::Forbidden, VarMode::Allowed, Some(&mut elems))?;
                return Ok(UpdateOp::Modify {
                    with: None,
                    delete,
                    insert: Vec::new(),
                    using: None,
                    pattern: Group::Elems(elems),
                });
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
            let with = self.parameter_iri()?;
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
                using.named.push(self.parameter_iri()?);
            } else {
                using.default.push(self.parameter_iri()?);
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
            return Ok(GraphTarget::Named(self.parameter_iri()?));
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
        Ok(Some(self.parameter_iri()?))
    }

    // ----- expressions -----

    /// `Constraint ::= BrackettedExpression | BuiltInCall | FunctionCall`, if one starts here.
    fn try_constraint(&mut self) -> Result<Option<Expr>> {
        if self.is("(") {
            return self.bracketted().map(Some);
        }
        self.try_call()
    }

    fn bracketted(&mut self) -> Result<Expr> {
        self.open("(")?;
        let e = self.expression()?;
        self.close(")")?;
        Ok(e)
    }

    /// A built-in call, an aggregate, `EXISTS`, or a function call `iri(args)`.
    fn try_call(&mut self) -> Result<Option<Expr>> {
        let at = self.start;
        let Some(callee) = self.callee()? else {
            return Ok(None);
        };
        Ok(Some(match callee {
            Callee::Function(iri) => Expr::Function(iri, self.arg_list(true)?),
            Callee::Aggregate(func) => self.aggregate(func)?,
            Callee::Bound(v) => Expr::Bound(v),
            Callee::Exists(not) => Expr::Exists(Box::new(self.group_graph_pattern()?), not),
            Callee::Builtin(name) => {
                let args = self.arg_list(false)?;
                self.builtin(at, &name, args)?
            }
        }))
    }

    /// What a call calls: its name, up to the arguments.
    fn callee(&mut self) -> Result<Option<Callee>> {
        let at = self.start;
        if let Some(iri) = self.try_iri()? {
            if !(self.is("(") || self.tok == Tok::Nil) {
                return self.err_at(at, "expected a function call");
            }
            return Ok(Some(Callee::Function(iri)));
        }
        let Tok::Word(w) = &self.tok else {
            return Ok(None);
        };
        let w = w.clone();
        let callee = match w.to_ascii_uppercase().as_str() {
            "COUNT" => Callee::Aggregate(AggFunc::Count),
            "SUM" => Callee::Aggregate(AggFunc::Sum),
            "MIN" => Callee::Aggregate(AggFunc::Min),
            "MAX" => Callee::Aggregate(AggFunc::Max),
            "AVG" => Callee::Aggregate(AggFunc::Avg),
            "SAMPLE" => Callee::Aggregate(AggFunc::Sample),
            "GROUP_CONCAT" => Callee::Aggregate(AggFunc::GroupConcat),
            "BOUND" => {
                self.advance()?;
                self.expect("(")?;
                let v = self.var()?;
                self.expect(")")?;
                return Ok(Some(Callee::Bound(v)));
            }
            "EXISTS" => Callee::Exists(false),
            "NOT" => {
                self.advance()?;
                self.expect_word("EXISTS")?;
                return Ok(Some(Callee::Exists(true)));
            }
            _ if Builtin::lookup(&w).is_some() => Callee::Builtin(w.clone()),
            _ => return Ok(None),
        };
        if matches!(callee, Callee::Aggregate(_)) && !self.aggregates {
            return self.err_at(
                at,
                format!("{w} is only allowed in SELECT, HAVING and ORDER BY"),
            );
        }
        self.advance()?;
        Ok(Some(callee))
    }

    /// The call of the built-in function `name` with `args`, which must be as many as it takes.
    fn builtin(&self, at: usize, name: &str, args: Vec<Expr>) -> Result<Expr> {
        let (b, min, max) = Builtin::lookup(name).expect("a built-in function");
        if args.len() < min || max.is_some_and(|m| args.len() > m) {
            let expected = match max {
                Some(m) if m == min => format!("{min}"),
                Some(m) => format!("{min} to {m}"),
                None => format!("at least {min}"),
            };
            return self.err_at(
                at,
                format!("{name} takes {expected} arguments, not {}", args.len()),
            );
        }
        Ok(Expr::Builtin(b, args))
    }

    /// The arguments of an aggregate.
    fn aggregate(&mut self, func: AggFunc) -> Result<Expr> {
        self.open("(")?;
        let distinct = self.eat_word("DISTINCT")?;
        let was = std::mem::replace(&mut self.aggregates, false);
        let expr = if func == AggFunc::Count && self.eat("*")? {
            None
        } else {
            Some(self.expression()?)
        };
        let separator = if func == AggFunc::GroupConcat {
            self.separator()?
        } else {
            None
        };
        self.close(")")?;
        self.aggregates = was;
        Ok(Expr::Aggregate(Box::new(Aggregate {
            func,
            distinct,
            expr,
            separator,
        })))
    }

    /// `; SEPARATOR = "string"`, if present.
    fn separator(&mut self) -> Result<Option<String>> {
        if !self.eat(";")? {
            return Ok(None);
        }
        self.expect_word("SEPARATOR")?;
        self.expect("=")?;
        let Tok::Str(s) = self.tok.clone() else {
            return self.unexpected("a string");
        };
        self.advance()?;
        Ok(Some(s))
    }

    /// `ArgList` (with `DISTINCT` refused outside aggregates) or `ExpressionList`.
    fn arg_list(&mut self, function: bool) -> Result<Vec<Expr>> {
        if self.tok == Tok::Nil {
            self.advance()?;
            return Ok(Vec::new());
        }
        self.open("(")?;
        if function && self.is_word("DISTINCT") {
            return self.err_at(self.start, "DISTINCT is only allowed in aggregates");
        }
        let mut args = Vec::new();
        loop {
            args.push(self.expression()?);
            if !self.eat(",")? {
                break;
            }
        }
        self.close(")")?;
        Ok(args)
    }

    /// `Expression`, by the precedence of its operators: `||`, `&&`, one comparison or `IN`, `+`
    /// and `-`, `*` and `/`. Operators wait on a stack of their own for a weaker one, so only
    /// brackets and arguments recurse.
    pub(crate) fn expression(&mut self) -> Result<Expr> {
        let mut operands = vec![self.operand()?];
        let mut operators: Vec<Infix> = Vec::new();
        // The comparison in the current operand of `&&`: there is one at most (`a = b = c` is an
        // error), and the list of `IN` ends the operand.
        let mut comparison = None;
        loop {
            // Where an operator can stand, `<<` is `<` and the start of an IRI, as in SPARQL 1.1.
            if let Tok::P("<<" | "<<(") = self.tok {
                self.tok = Tok::P("<");
                self.pos = self.start + 1;
            }
            let Some(op) = self.infix() else { break };
            let precedence = op.precedence();
            if precedence < COMPARISON {
                comparison = None;
            } else if matches!(comparison, Some(Infix::In))
                || precedence == COMPARISON && comparison.is_some()
            {
                break;
            }
            if precedence == COMPARISON {
                comparison = Some(op);
            }
            while operators
                .last()
                .is_some_and(|top| top.precedence() >= precedence)
            {
                combine(&mut operands, operators.pop());
            }
            match op {
                Infix::In => {
                    let list = self.in_list()?;
                    let left = Box::new(operands.pop().expect("an operand"));
                    operands.push(Expr::In(left, list.0, list.1));
                }
                op => {
                    operators.push(op);
                    let right = self.right_operand()?;
                    operands.push(right);
                }
            }
        }
        while !operators.is_empty() {
            combine(&mut operands, operators.pop());
        }
        Ok(operands.pop().expect("an operand"))
    }

    /// The infix operator at the current token, if there is one.
    fn infix(&self) -> Option<Infix> {
        Some(match &self.tok {
            Tok::P("||") => Infix::Or,
            Tok::P("&&") => Infix::And,
            Tok::P("=") => Infix::Cmp(CmpOp::Eq),
            Tok::P("!=") => Infix::Cmp(CmpOp::Ne),
            Tok::P("<") => Infix::Cmp(CmpOp::Lt),
            Tok::P(">") => Infix::Cmp(CmpOp::Gt),
            Tok::P("<=") => Infix::Cmp(CmpOp::Le),
            Tok::P(">=") => Infix::Cmp(CmpOp::Ge),
            Tok::P("+") => Infix::Arith(ArithOp::Add),
            Tok::P("-") => Infix::Arith(ArithOp::Sub),
            Tok::P("*") => Infix::Arith(ArithOp::Mul),
            Tok::P("/") => Infix::Arith(ArithOp::Div),
            // `?x +1`: the sign of a number continues a sum.
            Tok::Number(_, n) if n.starts_with('+') => Infix::Arith(ArithOp::Add),
            Tok::Number(_, n) if n.starts_with('-') => Infix::Arith(ArithOp::Sub),
            Tok::Word(_) if self.is_word("IN") || self.is_word("NOT") => Infix::In,
            _ => return None,
        })
    }

    /// `IN ( ... )` or `NOT IN ( ... )`: the list and whether it is negated.
    fn in_list(&mut self) -> Result<(Vec<Expr>, bool)> {
        let negated = self.eat_word("NOT")?;
        self.expect_word("IN")?;
        Ok((self.arg_list(false)?, negated))
    }

    /// The operand after the infix operator at the current token.
    fn right_operand(&mut self) -> Result<Expr> {
        if let Tok::Number(dt, lexical) = &self.tok {
            let magnitude = Literal::typed(&lexical[1..], dt).expect("XSD datatype");
            self.advance()?;
            return Ok(Expr::Term(Term::Literal(magnitude)));
        }
        self.advance()?;
        self.operand()
    }

    /// `UnaryExpression`: a primary expression after any number of `!` and an optional `+` or `-`.
    fn operand(&mut self) -> Result<Expr> {
        let mut negations = 0;
        while self.eat("!")? {
            negations += 1;
        }
        let sign = ["+", "-"].into_iter().find(|p| self.is(p));
        if sign.is_some() {
            self.advance()?;
        }
        let e = if self.is("(") {
            self.open("(")?;
            let e = self.expression()?;
            self.close(")")?;
            e
        } else {
            self.primary()?
        };
        let mut e = match sign {
            Some("+") => Expr::Plus(Box::new(e)),
            Some(_) => Expr::Neg(Box::new(e)),
            None => e,
        };
        // `!!!x` is `!x`, and `!!x` the effective boolean value of `x`.
        for _ in 0..(if negations > 2 {
            2 - negations % 2
        } else {
            negations
        }) {
            e = Expr::Not(Box::new(e));
        }
        Ok(e)
    }

    /// A primary expression without brackets around it.
    fn primary(&mut self) -> Result<Expr> {
        if let Some(e) = self.atom()? {
            return Ok(e);
        }
        match self.try_call()? {
            Some(e) => Ok(e),
            None => self.unexpected("an expression"),
        }
    }

    /// A variable, a literal, a triple term or an IRI that no arguments follow.
    fn atom(&mut self) -> Result<Option<Expr>> {
        if let Some(v) = self.var_token()? {
            return Ok(Some(Expr::Var(v)));
        }
        if matches!(self.tok, Tok::Iri(_) | Tok::PName(..)) {
            // Look past the IRI: with arguments it is a call.
            let before = (self.pos, self.start, self.tok.clone());
            let iri = self.iri()?;
            if self.is("(") || self.tok == Tok::Nil {
                (self.pos, self.start, self.tok) = before;
                return Ok(None);
            }
            return Ok(Some(Expr::Term(Term::Iri(iri))));
        }
        if let Tok::Str(s) = &self.tok {
            let s = s.clone();
            return self.rdf_literal(s).map(|t| Some(Expr::Term(t)));
        }
        if let Some(t) = self.number_term()? {
            return Ok(Some(Expr::Term(t)));
        }
        if self.is("<<(") {
            let t = self.triple_term(TripleIn::Expression)?;
            return Ok(Some(triple_expression(&t)));
        }
        Ok(self.boolean_term()?.map(Expr::Term))
    }
}

/// The triple `reifier rdf:reifies triple`.
fn reifies(reifier: TermPat, triple: TermPat) -> TriplePattern {
    TriplePattern {
        subject: reifier,
        predicate: Pred::Path(Path::Iri(Iri::unchecked(RDF_REIFIES.into()))),
        object: triple,
    }
}

/// The predicate of a triple that can be annotated: a variable or an IRI, not another path.
fn simple_predicate(p: &Pred) -> Option<TermPat> {
    match p {
        Pred::Var(v) => Some(TermPat::Var(v.clone())),
        Pred::Path(Path::Iri(i)) => Some(TermPat::Term(Term::Iri(i.clone()))),
        Pred::Path(_) => None,
    }
}

/// A triple term of an expression: a constant, or the function `TRIPLE` of its parts.
fn triple_expression(t: &TermPat) -> Expr {
    match t {
        TermPat::Var(v) => Expr::Var(v.clone()),
        TermPat::Term(t) => Expr::Term(t.clone()),
        TermPat::Triple(t) => {
            let parts = [&t.subject, &t.predicate, &t.object];
            Expr::Builtin(Builtin::Triple, parts.map(triple_expression).to_vec())
        }
        TermPat::Blank(_) => unreachable!("expressions have no blank nodes"),
    }
}

/// What a call calls.
enum Callee {
    Function(Iri),
    Aggregate(AggFunc),
    /// `BOUND(?v)`, read completely.
    Bound(Var),
    /// `EXISTS` or `NOT EXISTS` (`true`).
    Exists(bool),
    /// A built-in function, by the name the query wrote.
    Builtin(String),
}

/// An infix operator of an expression.
#[derive(Clone, Copy)]
enum Infix {
    Or,
    And,
    Cmp(CmpOp),
    /// `IN` or `NOT IN`.
    In,
    Arith(ArithOp),
}

/// The precedence of comparisons, which do not chain.
const COMPARISON: u8 = 2;

impl Infix {
    fn precedence(self) -> u8 {
        match self {
            Infix::Or => 0,
            Infix::And => 1,
            Infix::Cmp(_) | Infix::In => COMPARISON,
            Infix::Arith(ArithOp::Add | ArithOp::Sub) => 3,
            Infix::Arith(ArithOp::Mul | ArithOp::Div) => 4,
        }
    }
}

/// Replaces the last two operands by the expression that `op` makes of them, which continues
/// the chain of the left one if it is one of the same operators.
fn combine(operands: &mut Vec<Expr>, op: Option<Infix>) {
    let right = operands.pop().expect("a right operand");
    let left = operands.pop().expect("a left operand");
    let sum = |op: ArithOp| matches!(op, ArithOp::Add | ArithOp::Sub);
    operands.push(match (op.expect("an operator"), left) {
        (Infix::Or, Expr::Or(mut args)) => {
            args.push(right);
            Expr::Or(args)
        }
        (Infix::Or, left) => Expr::Or(vec![left, right]),
        (Infix::And, Expr::And(mut args)) => {
            args.push(right);
            Expr::And(args)
        }
        (Infix::And, left) => Expr::And(vec![left, right]),
        (Infix::Arith(op), Expr::Arith(first, mut rest)) if sum(rest[0].0) == sum(op) => {
            rest.push((op, right));
            Expr::Arith(first, rest)
        }
        (Infix::Arith(op), left) => Expr::Arith(Box::new(left), vec![(op, right)]),
        (Infix::Cmp(op), left) => Expr::Cmp(op, Box::new(left), Box::new(right)),
        (Infix::In, _) => unreachable!("IN takes a list"),
    });
}

fn template_triple(t: TriplePattern) -> TemplateTriple {
    TemplateTriple {
        subject: t.subject,
        predicate: simple_predicate(&t.predicate).expect("templates are parsed without paths"),
        object: t.object,
    }
}

/// A triple of a graph pattern as one of a template: the hidden variables of its blank nodes are
/// blank nodes there.
fn new_blanks(t: &TemplateTriple) -> TemplateTriple {
    let part = |p: &TermPat| match p {
        TermPat::Var(v) => match v.strip_prefix("_:") {
            Some(label) => TermPat::Blank(label.into()),
            None => p.clone(),
        },
        TermPat::Triple(t) => TermPat::Triple(new_blanks(t).into()),
        TermPat::Blank(_) | TermPat::Term(_) => p.clone(),
    };
    TemplateTriple {
        subject: part(&t.subject),
        predicate: part(&t.predicate),
        object: part(&t.object),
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
        let Some(Expr::Arith(_, rest)) = &p[0].expr else {
            panic!()
        };
        assert!(matches!(rest[..], [(ArithOp::Sub, Expr::Term(_))]));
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
        let ops = parse_update(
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
        assert!(parse_update("", None).unwrap().is_empty());
        assert!(parse_update("CLEAR ALL ;", None).is_ok());
        assert!(parse_update("CLEAR ALL ;;", None).is_err());
    }
}
