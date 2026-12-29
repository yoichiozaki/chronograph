//! Streaming parser for Turtle and TriG (RDF 1.2): prefixes and base IRIs with RFC 3986
//! resolution, every string form and escape, numeric and boolean shorthand, `a`, collections,
//! blank node property lists, triple terms `<<( s p o )>>`, reified triples `<< s p o ~ r >>`,
//! annotations `~ r {| ... |}`, directional language tags, `VERSION`, and TriG graphs.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::iri::{self, Prefixes};
use super::lex::{Interner, Lexer};
use super::term::{
    Iri, Literal, MAX_NESTING, Quad, RDF_DIR_LANG_STRING, RDF_FIRST, RDF_LANG_STRING, RDF_NIL,
    RDF_REIFIES, RDF_REST, RDF_TYPE, Term, Triple,
};
use super::xsd;
use crate::cancel;
use crate::error::Result;

/// Characters a reserved-character escape (`PN_LOCAL_ESC`) may produce.
const LOCAL_ESCAPES: &[u8] = b"_~.-!$&'()*+,;=/?#@%";

/// Parses a Turtle (`trig == false`) or TriG document, calling `sink` with each quad (graph
/// `None` for the default graph). `base` is the initial base IRI. Blank nodes keep the labels
/// written in the document; the others are labelled `g0`, `g1`, ..., without the numbers of
/// labels that occur anywhere in the document. `declared` gets the prefixes of the document.
pub(crate) fn parse<'i, F>(
    text: &str,
    trig: bool,
    base: Option<&str>,
    declared: Option<&'i mut Prefixes>,
    iris: &'i mut Interner,
    sink: F,
) -> Result<()>
where
    F: FnMut(Quad) -> Result<()>,
{
    let mut p = Parser {
        lx: Lexer::document(text),
        trig,
        base: base.map(str::to_string),
        prefixes: HashMap::new(),
        declared,
        labels: Interner::default(),
        reserved: None,
        next: 0,
        graph: None,
        iris,
        sink,
    };
    p.document()
}

struct Parser<'a, 'i, F> {
    lx: Lexer<'a>,
    trig: bool,
    base: Option<String>,
    prefixes: HashMap<String, String>,
    declared: Option<&'i mut Prefixes>,
    /// The labels of the document.
    labels: Interner,
    /// The numbers `n` of the labels `gn` of the document, also those further on (collected when
    /// the first blank node needs a label).
    reserved: Option<HashSet<u64>>,
    /// The number of the next generated label.
    next: u64,
    graph: Option<Term>,
    iris: &'i mut Interner,
    sink: F,
}

/// The numbers `n` of the blank node labels `_:gn` in `text`. A label in a string or a comment
/// counts too, which only leaves out its number.
fn numbered_labels(text: &str) -> HashSet<u64> {
    let mut lx = Lexer::new(text);
    text.match_indices("_:g")
        .filter_map(|(at, _)| {
            lx.pos = at;
            let digits = &lx.blank_node_label().ok()?[1..];
            let n: u64 = digits.parse().ok()?;
            (n.to_string() == digits).then_some(n)
        })
        .collect()
}

/// What a bare word at the cursor is.
enum Word<'a> {
    /// A prefixed name (the word is followed by `:`).
    Prefixed,
    /// A keyword candidate (letters not followed by `:`).
    Bare(&'a str),
}

impl<'a, F> Parser<'a, '_, F>
where
    F: FnMut(Quad) -> Result<()>,
{
    fn err<T>(&self, at: usize, message: impl Into<String>) -> Result<T> {
        Err(self.lx.error(at, message))
    }

    fn expected<T>(&self, what: &str) -> Result<T> {
        self.err(
            self.lx.pos,
            format!("expected {what}, found {}", self.lx.found()),
        )
    }

    /// Skips white space and comments.
    fn ws(&mut self) {
        loop {
            match self.lx.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.lx.pos += 1,
                Some(b'#') => {
                    cancel::poll();
                    while !matches!(self.lx.peek(), None | Some(b'\r' | b'\n')) {
                        self.lx.pos += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        if self.lx.starts_with(token) {
            self.lx.pos += token.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: &str) -> Result<()> {
        if self.eat(token) {
            Ok(())
        } else {
            self.expected(&format!("'{token}'"))
        }
    }

    fn emit(&mut self, subject: Term, predicate: Iri, object: Term) -> Result<()> {
        cancel::poll();
        let quad = Quad {
            subject,
            predicate,
            object,
            graph: self.graph.clone(),
        };
        (self.sink)(quad)
    }

    fn rdf(&mut self, iri: &str) -> Iri {
        Iri::unchecked(self.iris.intern(iri))
    }

    /// A blank node with a label that the document does not use.
    fn fresh(&mut self) -> Term {
        let text = self.lx.text;
        let reserved = self.reserved.get_or_insert_with(|| numbered_labels(text));
        while reserved.contains(&self.next) {
            self.next += 1;
        }
        let label = format!("g{}", self.next);
        self.next += 1;
        Term::blank_unchecked(label.into())
    }

    fn labelled(&mut self, label: &str) -> Term {
        Term::blank_unchecked(self.labels.intern(label))
    }

    /// Classifies the word at the cursor: a prefix name followed by `:` (a prefixed name) or a
    /// bare word (letters, digits, `_`, `-`, `.` inside) that may be a keyword.
    fn word(&self) -> Word<'a> {
        let text = self.lx.text;
        let start = self.lx.pos;
        let mut end = start;
        let mut last_good = start;
        for (i, c) in text[start..].char_indices() {
            let ok = if i == 0 {
                iri::is_pn_chars_base(c)
            } else {
                iri::is_pn_chars(c) || c == '.'
            };
            if !ok {
                break;
            }
            end = start + i + c.len_utf8();
            if c != '.' {
                last_good = end;
            }
        }
        let _ = end;
        if text.as_bytes().get(last_good) == Some(&b':') {
            Word::Prefixed
        } else {
            Word::Bare(&text[start..last_good])
        }
    }

    /// Whether the cursor is on the bare keyword `kw` (exact case unless `ci`).
    fn at_keyword(&self, kw: &str, ci: bool) -> bool {
        if self.lx.peek() == Some(b':') {
            return false;
        }
        match self.word() {
            Word::Bare(w) => {
                if ci {
                    w.eq_ignore_ascii_case(kw)
                } else {
                    w == kw
                }
            }
            Word::Prefixed => false,
        }
    }

    fn document(&mut self) -> Result<()> {
        loop {
            self.ws();
            if self.lx.at_end() {
                return Ok(());
            }
            if self.directive()? {
                continue;
            }
            if self.trig {
                self.block()?;
            } else {
                self.triples(0)?;
                self.ws();
                self.expect(".")?;
            }
        }
    }

    /// A directive at the cursor, if any.
    fn directive(&mut self) -> Result<bool> {
        let at = self.lx.pos;
        let (kind, sparql) = if self.lx.peek() == Some(b'@') {
            let kind = if self.lx.starts_with("@prefix") {
                "prefix"
            } else if self.lx.starts_with("@base") {
                "base"
            } else if self.lx.starts_with("@version") {
                "version"
            } else {
                return self.err(at, format!("unknown directive {}", self.lx.found()));
            };
            let end = at + 1 + kind.len();
            if self
                .lx
                .b
                .get(end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-')
            {
                return self.err(at, format!("unknown directive {}", self.lx.found()));
            }
            self.lx.pos = end;
            (kind, false)
        } else if self.at_keyword("PREFIX", true) {
            self.lx.pos += 6;
            ("prefix", true)
        } else if self.at_keyword("BASE", true) {
            self.lx.pos += 4;
            ("base", true)
        } else if self.at_keyword("VERSION", true) {
            self.lx.pos += 7;
            ("version", true)
        } else {
            return Ok(false);
        };
        self.ws();
        match kind {
            "prefix" => {
                let p_at = self.lx.pos;
                let prefix = self.prefix_label()?;
                if self.lx.peek() != Some(b':') {
                    return self.err(
                        p_at,
                        format!(
                            "expected a prefix name ending in ':', found {}",
                            self.lx.found()
                        ),
                    );
                }
                self.lx.pos += 1;
                self.ws();
                let iri = self.iriref()?;
                if let Some(declared) = &mut self.declared {
                    declared.note(prefix, &iri);
                }
                self.prefixes.insert(prefix.to_string(), iri.to_string());
            }
            "base" => {
                let iri = self.iriref()?;
                self.base = Some(iri.to_string());
            }
            _ => {
                let q = self.lx.peek();
                let long = q.is_some_and(|q| {
                    self.lx.peek_at(1) == Some(q) && self.lx.peek_at(2) == Some(q)
                });
                if !matches!(q, Some(b'"' | b'\'')) || long {
                    return self.expected("a version string in single or double quotes");
                }
                self.lx.string(true)?;
            }
        }
        if !sparql {
            self.ws();
            self.expect(".")?;
        }
        Ok(true)
    }

    /// `PN_PREFIX?` before a `:`.
    fn prefix_label(&mut self) -> Result<&'a str> {
        let start = self.lx.pos;
        let text = self.lx.text;
        let mut last_good = start;
        for (i, c) in text[start..].char_indices() {
            let ok = if i == 0 {
                iri::is_pn_chars_base(c)
            } else {
                iri::is_pn_chars(c) || c == '.'
            };
            if !ok {
                break;
            }
            if c != '.' {
                last_good = start + i + c.len_utf8();
            }
        }
        self.lx.pos = last_good;
        Ok(&text[start..last_good])
    }

    /// Resolves and interns the text of an IRIREF.
    fn resolve(&mut self, raw: &str, at: usize) -> Result<Arc<str>> {
        if let Some(a) = self.iris.get(raw) {
            return Ok(a);
        }
        if iri::is_absolute(raw) {
            return Ok(self.iris.intern(raw));
        }
        if !iri::is_reference(raw) {
            return self.err(at, format!("<{raw}> is not a valid IRI reference"));
        }
        let Some(base) = &self.base else {
            return self.err(
                at,
                format!(
                    "relative IRI reference <{raw}> without a base IRI (give a base or use BASE)"
                ),
            );
        };
        match iri::resolve(base, raw) {
            Ok(resolved) => Ok(self.iris.intern(&resolved)),
            Err(e) => self.err(at, format!("cannot resolve <{raw}>: {e}")),
        }
    }

    fn iriref(&mut self) -> Result<Arc<str>> {
        let at = self.lx.pos;
        if self.lx.peek() != Some(b'<') {
            return self.expected("an IRI in angle brackets");
        }
        let raw = self.lx.iriref()?;
        self.resolve(&raw, at)
    }

    /// `PNAME_NS` or `PNAME_LN` at the cursor.
    fn prefixed_name(&mut self) -> Result<Arc<str>> {
        let at = self.lx.pos;
        let prefix = self.prefix_label()?;
        if self.lx.peek() != Some(b':') {
            return self.err(
                at,
                format!("expected a prefixed name, found {}", self.lx.found()),
            );
        }
        self.lx.pos += 1;
        let Some(ns) = self.prefixes.get(prefix) else {
            return self.err(at, format!("undeclared prefix {:?}", format!("{prefix}:")));
        };
        let mut iri = ns.clone();
        // PN_LOCAL
        let text = self.lx.text;
        let b = self.lx.b;
        let mut kept = iri.len();
        let mut good_pos = self.lx.pos;
        let mut first = true;
        loop {
            let pos = self.lx.pos;
            let Some(c) = self.lx.peek_char() else {
                break;
            };
            if c == '%' {
                if !(pos + 2 < b.len()
                    && b[pos + 1].is_ascii_hexdigit()
                    && b[pos + 2].is_ascii_hexdigit())
                {
                    return self.err(pos, "'%' in a local name must start a %HH escape");
                }
                iri.push_str(&text[pos..pos + 3]);
                self.lx.pos += 3;
            } else if c == '\\' {
                match b.get(pos + 1) {
                    Some(e) if LOCAL_ESCAPES.contains(e) => {
                        iri.push(char::from(*e));
                        self.lx.pos += 2;
                    }
                    _ => return self.err(pos, "invalid escape in a local name"),
                }
            } else {
                let ok = if first {
                    iri::is_pn_chars_u(c) || c == ':' || c.is_ascii_digit()
                } else {
                    iri::is_pn_chars(c) || c == ':' || c == '.'
                };
                if !ok {
                    break;
                }
                iri.push(c);
                self.lx.pos += c.len_utf8();
                if c == '.' {
                    first = false;
                    continue;
                }
            }
            first = false;
            kept = iri.len();
            good_pos = self.lx.pos;
        }
        // A local name never ends with an unescaped '.'.
        iri.truncate(kept);
        self.lx.pos = good_pos;
        if let Some(a) = self.iris.get(&iri) {
            return Ok(a);
        }
        if !iri::is_absolute(&iri) {
            return self.err(
                at,
                format!("the prefixed name expands to {iri:?}, which is not a valid IRI"),
            );
        }
        Ok(self.iris.intern(&iri))
    }

    /// An IRI (`IRIREF` or a prefixed name) at the cursor.
    fn iri(&mut self) -> Result<Iri> {
        let a = if self.lx.peek() == Some(b'<') {
            self.iriref()?
        } else {
            self.prefixed_name()?
        };
        Ok(Iri::unchecked(a))
    }

    fn at_iri(&self) -> bool {
        match self.lx.peek() {
            Some(b'<') => !self.lx.starts_with("<<"),
            Some(b':') => true,
            Some(_) => matches!(self.word(), Word::Prefixed),
            None => false,
        }
    }

    /// Whether the cursor is on ANON (`[` WS* `]`).
    fn at_anon(&self) -> bool {
        if self.lx.peek() != Some(b'[') {
            return false;
        }
        let mut i = self.lx.pos + 1;
        while matches!(self.lx.b.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            i += 1;
        }
        self.lx.b.get(i) == Some(&b']')
    }

    fn eat_anon(&mut self) {
        self.lx.pos += 1;
        while self.lx.peek() != Some(b']') {
            self.lx.pos += 1;
        }
        self.lx.pos += 1;
    }

    /// An IRI or a blank node (label or ANON) at the cursor, if there is one.
    fn iri_or_blank(&mut self) -> Result<Option<Term>> {
        if self.at_iri() {
            return Ok(Some(Term::Iri(self.iri()?)));
        }
        if self.lx.starts_with("_:") {
            let label = self.lx.blank_node_label()?;
            return Ok(Some(self.labelled(label)));
        }
        if self.at_anon() {
            self.eat_anon();
            return Ok(Some(self.fresh()));
        }
        Ok(None)
    }

    fn verb(&mut self) -> Result<Iri> {
        if self.lx.peek() == Some(b'a') && self.at_keyword("a", false) {
            self.lx.pos += 1;
            return Ok(self.rdf(RDF_TYPE));
        }
        if !self.at_iri() {
            return self.expected("a predicate (an IRI or 'a')");
        }
        self.iri()
    }

    fn at_verb(&self) -> bool {
        (self.lx.peek() == Some(b'a') && self.at_keyword("a", false)) || self.at_iri()
    }

    fn deeper(&self, depth: usize) -> Result<usize> {
        if depth >= MAX_NESTING {
            return self.err(
                self.lx.pos,
                format!("nesting deeper than {MAX_NESTING} levels (blank node property lists, collections, triple terms or annotations)"),
            );
        }
        Ok(depth + 1)
    }

    /// TriG: one block at the top level.
    fn block(&mut self) -> Result<()> {
        let at = self.lx.pos;
        if self.lx.peek() == Some(b'{') {
            return self.wrapped_graph(None);
        }
        if self.at_keyword("GRAPH", true) {
            self.lx.pos += 5;
            self.ws();
            let Some(label) = self.iri_or_blank()? else {
                return self.expected("a graph name (an IRI or a blank node) after GRAPH");
            };
            self.ws();
            if self.lx.peek() != Some(b'{') {
                return self.expected("'{' to open the graph");
            }
            return self.wrapped_graph(Some(label));
        }
        if self.lx.starts_with("<<") && !self.lx.starts_with("<<(") {
            let r = self.reified_triple(0)?;
            self.ws();
            if self.at_verb() {
                self.predicate_object_list(&r, 0)?;
                self.ws();
            }
            return self.expect(".");
        }
        if self.lx.peek() == Some(b'[') && !self.at_anon() {
            let b = self.blank_node_property_list(0)?;
            self.ws();
            if self.at_verb() {
                self.predicate_object_list(&b, 0)?;
                self.ws();
            }
            return self.expect(".");
        }
        if self.lx.peek() == Some(b'(') {
            let c = self.collection(0)?;
            self.ws();
            self.predicate_object_list(&c, 0)?;
            self.ws();
            return self.expect(".");
        }
        let Some(label) = self.iri_or_blank()? else {
            if self.lx.starts_with("<<(") {
                return self.err(at, "a triple term cannot be a subject");
            }
            return self.expected("a subject, a graph name or '{'");
        };
        self.ws();
        if self.lx.peek() == Some(b'{') {
            return self.wrapped_graph(Some(label));
        }
        self.predicate_object_list(&label, 0)?;
        self.ws();
        self.expect(".")
    }

    fn wrapped_graph(&mut self, graph: Option<Term>) -> Result<()> {
        self.lx.pos += 1; // '{'
        self.graph = graph;
        loop {
            self.ws();
            if self.eat("}") {
                break;
            }
            self.triples(0)?;
            self.ws();
            if self.eat(".") {
                continue;
            }
            self.ws();
            if !self.eat("}") {
                return self.expected("'.' or '}'");
            }
            break;
        }
        self.graph = None;
        Ok(())
    }

    /// `triples` (Turtle, and inside TriG graphs).
    fn triples(&mut self, depth: usize) -> Result<()> {
        let at = self.lx.pos;
        if self.lx.starts_with("<<(") {
            return self.err(at, "a triple term cannot be a subject");
        }
        if self.lx.starts_with("<<") {
            let r = self.reified_triple(depth)?;
            self.ws();
            if self.at_verb() {
                self.predicate_object_list(&r, depth)?;
            }
            return Ok(());
        }
        if self.lx.peek() == Some(b'[') && !self.at_anon() {
            let b = self.blank_node_property_list(depth)?;
            self.ws();
            if self.at_verb() {
                self.predicate_object_list(&b, depth)?;
            }
            return Ok(());
        }
        let subject = if self.lx.peek() == Some(b'(') {
            self.collection(depth)?
        } else {
            match self.iri_or_blank()? {
                Some(s) => s,
                None => {
                    if self.lx.peek() == Some(b'{') && !self.trig {
                        return self.err(at, "graphs '{ ... }' are TriG syntax, not Turtle");
                    }
                    return self.expected("a subject (an IRI, a blank node, a collection or '<<')");
                }
            }
        };
        self.ws();
        self.predicate_object_list(&subject, depth)
    }

    fn predicate_object_list(&mut self, subject: &Term, depth: usize) -> Result<()> {
        loop {
            let predicate = self.verb()?;
            self.ws();
            self.object_list(subject, &predicate, depth)?;
            self.ws();
            if !self.eat(";") {
                return Ok(());
            }
            loop {
                self.ws();
                if !self.eat(";") {
                    break;
                }
            }
            if !self.at_verb() {
                return Ok(());
            }
        }
    }

    fn object_list(&mut self, subject: &Term, predicate: &Iri, depth: usize) -> Result<()> {
        loop {
            let object = self.object(depth)?;
            self.emit(subject.clone(), predicate.clone(), object.clone())?;
            self.ws();
            self.annotation(subject, predicate, &object, depth)?;
            self.ws();
            if !self.eat(",") {
                return Ok(());
            }
            self.ws();
        }
    }

    fn annotation(&mut self, s: &Term, p: &Iri, o: &Term, depth: usize) -> Result<()> {
        let mut reifier: Option<Term> = None;
        let mut triple: Option<Term> = None;
        loop {
            self.ws();
            let bare = self.lx.peek() == Some(b'~');
            if !bare && !self.lx.starts_with("{|") {
                return Ok(());
            }
            let tt = match &triple {
                Some(tt) => tt.clone(),
                None => {
                    // The triple term of the reifier is one level deeper than the object.
                    self.deeper(o.nesting())?;
                    let tt = Term::from(Triple::unchecked(s.clone(), p.clone(), o.clone()));
                    triple.insert(tt).clone()
                }
            };
            if bare {
                self.lx.pos += 1;
                self.ws();
                let r = match self.iri_or_blank()? {
                    Some(r) => r,
                    None => self.fresh(),
                };
                let reifies = self.rdf(RDF_REIFIES);
                self.emit(r.clone(), reifies, tt)?;
                reifier = Some(r);
            } else {
                let d = self.deeper(depth)?;
                self.lx.pos += 2;
                let r = match reifier.take() {
                    Some(r) => r,
                    None => {
                        let r = self.fresh();
                        let reifies = self.rdf(RDF_REIFIES);
                        self.emit(r.clone(), reifies, tt)?;
                        r
                    }
                };
                self.ws();
                self.predicate_object_list(&r, d)?;
                self.ws();
                self.expect("|}")?;
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Term> {
        let at = self.lx.pos;
        match self.lx.peek() {
            Some(b'<') if self.lx.starts_with("<<(") => self.triple_term(depth),
            Some(b'<') if self.lx.starts_with("<<") => self.reified_triple(depth),
            Some(b'[') if self.at_anon() => {
                self.eat_anon();
                Ok(self.fresh())
            }
            Some(b'[') => self.blank_node_property_list(depth),
            Some(b'(') => self.collection(depth),
            _ => {
                if let Some(t) = self.iri_or_blank()? {
                    return Ok(t);
                }
                match self.literal()? {
                    Some(l) => Ok(Term::Literal(l)),
                    None => self.err(at, format!("expected an object, found {}", self.lx.found())),
                }
            }
        }
    }

    /// A literal at the cursor (string, number or boolean), if there is one.
    fn literal(&mut self) -> Result<Option<Literal>> {
        match self.lx.peek() {
            Some(b'"' | b'\'') => {
                let lexical = self.lx.string(true)?;
                let after = self.lx.pos;
                self.ws();
                if self.lx.peek() == Some(b'@') {
                    let (tag, dir) = self.lx.lang_dir()?;
                    return Ok(Some(Literal::unchecked(
                        lexical.into(),
                        None,
                        Some(tag.into()),
                        dir,
                    )));
                }
                if self.lx.starts_with("^^") {
                    self.lx.pos += 2;
                    self.ws();
                    let at = self.lx.pos;
                    if !self.at_iri() {
                        return self.expected("a datatype IRI after '^^'");
                    }
                    let dt = self.iri()?;
                    if dt.as_str() == RDF_LANG_STRING || dt.as_str() == RDF_DIR_LANG_STRING {
                        return self.err(
                            at,
                            format!("a literal of datatype {dt} needs a language tag"),
                        );
                    }
                    return Ok(Some(Literal::unchecked(
                        lexical.into(),
                        Some(dt.as_arc().clone()),
                        None,
                        None,
                    )));
                }
                self.lx.pos = after;
                Ok(Some(Literal::unchecked(lexical.into(), None, None, None)))
            }
            Some(b'0'..=b'9' | b'+' | b'-' | b'.') => self.number(),
            _ => {
                for (kw, value) in [("true", "true"), ("false", "false")] {
                    if self.at_keyword(kw, false) {
                        self.lx.pos += kw.len();
                        let dt = self.iris.intern(xsd::BOOLEAN);
                        return Ok(Some(Literal::unchecked(value.into(), Some(dt), None, None)));
                    }
                }
                Ok(None)
            }
        }
    }

    fn number(&mut self) -> Result<Option<Literal>> {
        let start = self.lx.pos;
        let b = self.lx.b;
        let mut i = start;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let digits = |i: &mut usize| {
            let s = *i;
            while b.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            *i - s
        };
        let int = digits(&mut i);
        let mut point = false;
        let mut frac = 0;
        if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            point = true;
            frac = digits(&mut i);
        }
        let exponent_at = |i: usize| {
            matches!(b.get(i), Some(b'e' | b'E'))
                && (b.get(i + 1).is_some_and(u8::is_ascii_digit)
                    || (matches!(b.get(i + 1), Some(b'+' | b'-'))
                        && b.get(i + 2).is_some_and(u8::is_ascii_digit)))
        };
        // "1.e5" is a double; "1." followed by anything else is an integer and a '.'.
        if !point && int > 0 && b.get(i) == Some(&b'.') && exponent_at(i + 1) {
            i += 1;
            point = true;
        }
        if int == 0 && frac == 0 {
            return if self.lx.peek() == Some(b'.') {
                Ok(None)
            } else {
                self.err(
                    start,
                    format!("expected a number, found {}", self.lx.found()),
                )
            };
        }
        let datatype = if exponent_at(i) {
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            digits(&mut i);
            xsd::DOUBLE
        } else if point {
            xsd::DECIMAL
        } else {
            xsd::INTEGER
        };
        self.lx.pos = i;
        let dt = self.iris.intern(datatype);
        Ok(Some(Literal::unchecked(
            self.lx.text[start..i].into(),
            Some(dt),
            None,
            None,
        )))
    }

    fn blank_node_property_list(&mut self, depth: usize) -> Result<Term> {
        let d = self.deeper(depth)?;
        self.lx.pos += 1; // '['
        let b = self.fresh();
        self.ws();
        self.predicate_object_list(&b, d)?;
        self.ws();
        self.expect("]")?;
        Ok(b)
    }

    fn collection(&mut self, depth: usize) -> Result<Term> {
        let d = self.deeper(depth)?;
        self.lx.pos += 1; // '('
        self.ws();
        if self.eat(")") {
            return Ok(Term::Iri(self.rdf(RDF_NIL)));
        }
        let head = self.fresh();
        let mut cell = head.clone();
        let (first, rest) = (self.rdf(RDF_FIRST), self.rdf(RDF_REST));
        loop {
            let item = self.object(d)?;
            self.emit(cell.clone(), first.clone(), item)?;
            self.ws();
            if self.eat(")") {
                let nil = Term::Iri(self.rdf(RDF_NIL));
                self.emit(cell, rest, nil)?;
                return Ok(head);
            }
            if self.lx.at_end() {
                return self.expected("')' to close the collection");
            }
            let next = self.fresh();
            self.emit(cell, rest.clone(), next.clone())?;
            cell = next;
        }
    }

    /// `<< s p o ~ r >>`: emits the reifying triple and returns the reifier.
    fn reified_triple(&mut self, depth: usize) -> Result<Term> {
        let d = self.deeper(depth)?;
        self.lx.pos += 2; // "<<"
        self.ws();
        let s_at = self.lx.pos;
        let subject = if self.lx.starts_with("<<(") {
            return self.err(
                s_at,
                "a triple term cannot be the subject of a reified triple",
            );
        } else if self.lx.starts_with("<<") {
            self.reified_triple(d)?
        } else {
            match self.iri_or_blank()? {
                Some(t) => t,
                None => {
                    return self.expected(
                        "the subject of the reified triple (an IRI, a blank node or '<<')",
                    );
                }
            }
        };
        self.ws();
        let predicate = self.verb()?;
        self.ws();
        let object = self.rt_object(d)?;
        self.ws();
        let mut reifier = None;
        if self.lx.peek() == Some(b'~') {
            self.lx.pos += 1;
            self.ws();
            reifier = self.iri_or_blank()?;
            self.ws();
        }
        self.expect(">>")?;
        let r = match reifier {
            Some(r) => r,
            None => self.fresh(),
        };
        let tt = Term::from(Triple::unchecked(subject, predicate, object));
        let reifies = self.rdf(RDF_REIFIES);
        self.emit(r.clone(), reifies, tt)?;
        Ok(r)
    }

    fn rt_object(&mut self, depth: usize) -> Result<Term> {
        let at = self.lx.pos;
        if self.lx.starts_with("<<(") {
            return self.triple_term(depth);
        }
        if self.lx.starts_with("<<") {
            return self.reified_triple(depth);
        }
        if let Some(t) = self.iri_or_blank()? {
            return Ok(t);
        }
        match self.literal()? {
            Some(l) => Ok(Term::Literal(l)),
            None => self.err(
                at,
                format!(
                    "expected the object of the reified triple, found {}",
                    self.lx.found()
                ),
            ),
        }
    }

    /// `<<( s p o )>>`.
    fn triple_term(&mut self, depth: usize) -> Result<Term> {
        let d = self.deeper(depth)?;
        self.lx.pos += 3; // "<<("
        self.ws();
        let s_at = self.lx.pos;
        let Some(subject) = self.iri_or_blank()? else {
            if self.lx.starts_with("<<") {
                return self.err(
                    s_at,
                    "the subject of a triple term must be an IRI or a blank node",
                );
            }
            return self.expected("the subject of the triple term (an IRI or a blank node)");
        };
        self.ws();
        let predicate = self.verb()?;
        self.ws();
        let o_at = self.lx.pos;
        let object = if self.lx.starts_with("<<(") {
            self.triple_term(d)?
        } else if self.lx.starts_with("<<") {
            return self.err(o_at, "reified triples are not allowed inside a triple term");
        } else if let Some(t) = self.iri_or_blank()? {
            t
        } else {
            match self.literal()? {
                Some(l) => Term::Literal(l),
                None => {
                    return self.expected("the object of the triple term (an IRI, a blank node, a literal or a triple term)");
                }
            }
        };
        self.ws();
        self.expect(")>>")?;
        Ok(Term::from(Triple::unchecked(subject, predicate, object)))
    }
}
