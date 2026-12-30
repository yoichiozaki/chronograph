//! RDF terms (IRIs, blank nodes, literals and RDF 1.2 triple terms), quads, and the node IDs
//! that represent terms in a snapshot.
//!
//! Every term maps to exactly one node ID, and the kinds cannot collide:
//!
//! | Term | Node ID |
//! |---|---|
//! | IRI | the IRI itself: `http://example.org/flu` (an absolute IRI never starts with `_`, `"` or `<`) |
//! | blank node | `_:` and its label: `_:b0` |
//! | literal | its canonical N-Triples form: `"Influenza"@en`, `"42"^^<http://www.w3.org/2001/XMLSchema#integer>`, `"plain"` |
//! | triple term | its canonical N-Triples form: `<<( <http://ex/s> <http://ex/p> "o" )>>` |
//!
//! Language tags are stored in lower case (RDF 1.2 compares them case-insensitively).
//!
//! ```
//! use chronograph_core::rdf::{Literal, Term};
//!
//! let flu = Term::iri("http://example.org/flu")?;
//! let label = Term::from(Literal::lang("Influenza", "EN")?);
//! assert_eq!(label.to_node_id(), r#""Influenza"@en"#);
//! assert_eq!(Term::from_node_id(r#""Influenza"@en"#)?, label);
//! assert_eq!(flu.to_node_id(), "http://example.org/flu");
//! assert_eq!(flu.to_string(), "<http://example.org/flu>"); // N-Triples
//! # Ok::<(), chronograph_core::Error>(())
//! ```

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use super::iri;
use super::lex::Lexer;
use super::xsd;
use crate::error::{Error, Result};

/// The RDF namespace.
pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
/// `rdf:type` (Turtle's `a`).
pub const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
/// `rdf:first`.
pub const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
/// `rdf:rest`.
pub const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
/// `rdf:nil`.
pub const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
/// `rdf:reifies`, which relates a reifier to a triple term (RDF 1.2).
pub const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
/// The datatype of language-tagged strings.
pub const RDF_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
/// The datatype of directional language-tagged strings (RDF 1.2).
pub const RDF_DIR_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString";

/// Deepest nesting of triple terms (and of Turtle's nested blank nodes, collections and
/// annotations) that parsers accept: deeper input is rejected with an error, so that nothing
/// recurses without bound.
pub const MAX_NESTING: usize = 64;

fn invalid(msg: String) -> Error {
    Error::InvalidArgument(msg)
}

/// An absolute IRI (RFC 3987). Cloning is cheap.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Iri(Arc<str>);

impl Iri {
    /// Checks that `s` is an absolute IRI.
    pub fn new(s: &str) -> Result<Iri> {
        iri::check_absolute(s)?;
        Ok(Iri(s.into()))
    }

    pub(crate) fn unchecked(s: Arc<str>) -> Iri {
        Iri(s)
    }

    /// The IRI.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The IRI as a shared string.
    pub fn as_arc(&self) -> &Arc<str> {
        &self.0
    }
}

impl fmt::Debug for Iri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}>", self.0)
    }
}

impl fmt::Display for Iri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}>", self.0)
    }
}

/// Whether `label` is a valid blank node label (`BLANK_NODE_LABEL` without the `_:`).
pub fn is_blank_node_label(label: &str) -> bool {
    let mut chars = label.chars();
    match chars.next() {
        Some(c) if iri::is_pn_chars_u(c) || c.is_ascii_digit() => {}
        _ => return false,
    }
    !label.ends_with('.') && chars.all(|c| iri::is_pn_chars(c) || c == '.')
}

/// A blank node, identified by its label (without `_:`). Labels are local to a document or a
/// snapshot; [`super::parse`] assigns stable labels derived from RDFC-1.0 hashes.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlankNode(Arc<str>);

impl BlankNode {
    /// Checks that `label` is a valid label (`BLANK_NODE_LABEL` of N-Triples, without `_:`).
    pub fn new(label: &str) -> Result<BlankNode> {
        if is_blank_node_label(label) {
            Ok(BlankNode(label.into()))
        } else {
            Err(invalid(format!(
                "{label:?} is not a valid blank node label"
            )))
        }
    }

    /// The label, without `_:`.
    pub fn label(&self) -> &str {
        &self.0
    }

    pub(crate) fn label_arc(&self) -> &Arc<str> {
        &self.0
    }
}

impl fmt::Debug for BlankNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "_:{}", self.0)
    }
}

/// The initial text direction of a directional language-tagged string (RDF 1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BaseDirection {
    /// Left to right (`--ltr`).
    Ltr,
    /// Right to left (`--rtl`).
    Rtl,
}

impl BaseDirection {
    /// `"ltr"` or `"rtl"`.
    pub fn as_str(self) -> &'static str {
        match self {
            BaseDirection::Ltr => "ltr",
            BaseDirection::Rtl => "rtl",
        }
    }

    /// Parses `"ltr"` or `"rtl"` (exactly, lower case).
    pub fn parse(s: &str) -> Option<BaseDirection> {
        match s {
            "ltr" => Some(BaseDirection::Ltr),
            "rtl" => Some(BaseDirection::Rtl),
            _ => None,
        }
    }
}

const IRREGULAR: [&str; 17] = [
    "en-gb-oed",
    "i-ami",
    "i-bnn",
    "i-default",
    "i-enochian",
    "i-hak",
    "i-klingon",
    "i-lux",
    "i-mingo",
    "i-navajo",
    "i-pwn",
    "i-tao",
    "i-tay",
    "i-tsu",
    "sgn-be-fr",
    "sgn-be-nl",
    "sgn-ch-de",
];
const REGULAR: [&str; 9] = [
    "art-lojban",
    "cel-gaulish",
    "no-bok",
    "no-nyn",
    "zh-guoyu",
    "zh-hakka",
    "zh-min",
    "zh-min-nan",
    "zh-xiang",
];

/// Whether `tag` is a well-formed language tag (BCP 47, section 2.2.9: the `Language-Tag`
/// grammar of RFC 5646, case-insensitive).
pub fn is_language_tag(tag: &str) -> bool {
    if !tag.is_ascii() || tag.is_empty() {
        return false;
    }
    let lower = tag.to_ascii_lowercase();
    if IRREGULAR.contains(&lower.as_str()) || REGULAR.contains(&lower.as_str()) {
        return true;
    }
    let parts: Vec<&str> = lower.split('-').collect();
    let alpha = |s: &str, lo: usize, hi: usize| {
        (lo..=hi).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase())
    };
    let alnum = |s: &str, lo: usize, hi: usize| {
        (lo..=hi).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    let private = |rest: &[&str]| !rest.is_empty() && rest.iter().all(|p| alnum(p, 1, 8));
    if parts[0] == "x" {
        return private(&parts[1..]);
    }
    let mut i = 0;
    // language
    let lang = parts[i];
    if alpha(lang, 2, 3) {
        i += 1;
        // up to three extlang subtags
        let mut ext = 0;
        while ext < 3 && i < parts.len() && alpha(parts[i], 3, 3) {
            i += 1;
            ext += 1;
        }
    } else if alpha(lang, 4, 8) {
        i += 1;
    } else {
        return false;
    }
    // script
    if i < parts.len() && alpha(parts[i], 4, 4) {
        i += 1;
    }
    // region
    if i < parts.len()
        && (alpha(parts[i], 2, 2)
            || (parts[i].len() == 3 && parts[i].bytes().all(|b| b.is_ascii_digit())))
    {
        i += 1;
    }
    // variants
    while i < parts.len() {
        let p = parts[i];
        let digit_first = p.len() == 4 && p.as_bytes()[0].is_ascii_digit() && alnum(p, 4, 4);
        if alnum(p, 5, 8) || digit_first {
            i += 1;
        } else {
            break;
        }
    }
    // extensions
    while i < parts.len() && parts[i].len() == 1 && parts[i] != "x" {
        if !parts[i].bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
        i += 1;
        let start = i;
        while i < parts.len() && alnum(parts[i], 2, 8) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    // private use
    if i < parts.len() && parts[i] == "x" {
        return private(&parts[i + 1..]);
    }
    i == parts.len()
}

/// An RDF literal: a lexical form with a datatype IRI, a language tag (for
/// `rdf:langString`) and an initial text direction (for `rdf:dirLangString`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Literal {
    lexical: Arc<str>,
    datatype: Arc<str>,
    language: Option<Arc<str>>,
    direction: Option<BaseDirection>,
}

impl Literal {
    /// An `xsd:string` literal.
    pub fn string(lexical: &str) -> Literal {
        Literal {
            lexical: lexical.into(),
            datatype: xsd::STRING.into(),
            language: None,
            direction: None,
        }
    }

    /// A literal of datatype `datatype` (an absolute IRI, but not `rdf:langString` or
    /// `rdf:dirLangString`, which need a language tag). The lexical form is not checked against
    /// the datatype: RDF allows ill-typed literals (see [`super::xsd`]).
    pub fn typed(lexical: &str, datatype: &str) -> Result<Literal> {
        iri::check_absolute(datatype)?;
        if datatype == RDF_LANG_STRING || datatype == RDF_DIR_LANG_STRING {
            return Err(invalid(format!(
                "a literal of datatype <{datatype}> needs a language tag"
            )));
        }
        Ok(Literal {
            lexical: lexical.into(),
            datatype: datatype.into(),
            language: None,
            direction: None,
        })
    }

    /// A language-tagged string (`rdf:langString`); the tag must be well-formed (BCP 47) and is
    /// stored in lower case.
    pub fn lang(lexical: &str, tag: &str) -> Result<Literal> {
        Literal::with_language(lexical, tag, None)
    }

    /// A directional language-tagged string (`rdf:dirLangString`, RDF 1.2).
    pub fn dir_lang(lexical: &str, tag: &str, direction: BaseDirection) -> Result<Literal> {
        Literal::with_language(lexical, tag, Some(direction))
    }

    fn with_language(
        lexical: &str,
        tag: &str,
        direction: Option<BaseDirection>,
    ) -> Result<Literal> {
        if !is_language_tag(tag) {
            return Err(invalid(format!(
                "{tag:?} is not a well-formed language tag (BCP 47)"
            )));
        }
        Ok(Literal::unchecked(
            lexical.into(),
            None,
            Some(tag.to_ascii_lowercase().into()),
            direction,
        ))
    }

    /// Builds a literal from parts already checked: no language means `datatype` (default
    /// `xsd:string`); a language implies `rdf:langString` or `rdf:dirLangString`.
    pub(crate) fn unchecked(
        lexical: Arc<str>,
        datatype: Option<Arc<str>>,
        language: Option<Arc<str>>,
        direction: Option<BaseDirection>,
    ) -> Literal {
        let datatype = match (&language, direction) {
            (Some(_), None) => RDF_LANG_STRING.into(),
            (Some(_), Some(_)) => RDF_DIR_LANG_STRING.into(),
            (None, _) => datatype.unwrap_or_else(|| xsd::STRING.into()),
        };
        Literal {
            lexical,
            datatype,
            language,
            direction,
        }
    }

    /// The lexical form.
    pub fn lexical(&self) -> &str {
        &self.lexical
    }

    /// The datatype IRI.
    pub fn datatype(&self) -> &str {
        &self.datatype
    }

    /// The language tag in lower case, if any.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// The initial text direction, if any.
    pub fn direction(&self) -> Option<BaseDirection> {
        self.direction
    }

    /// The value of a literal of a supported XSD datatype (`None` for other datatypes; an
    /// error for an ill-typed lexical form). See [`super::xsd`].
    pub fn value(&self) -> Option<Result<xsd::Value>> {
        xsd::parse(&self.lexical, &self.datatype)
    }
}

/// An RDF term.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Term {
    /// An absolute IRI.
    Iri(Iri),
    /// A blank node.
    BlankNode(BlankNode),
    /// A literal.
    Literal(Literal),
    /// A triple term (RDF 1.2): a triple used as the object of another triple.
    Triple(Arc<Triple>),
}

impl fmt::Debug for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_ntriples())
    }
}

impl fmt::Display for Term {
    /// The canonical N-Triples form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_ntriples())
    }
}

impl From<Iri> for Term {
    fn from(i: Iri) -> Term {
        Term::Iri(i)
    }
}

impl From<BlankNode> for Term {
    fn from(b: BlankNode) -> Term {
        Term::BlankNode(b)
    }
}

impl From<Literal> for Term {
    fn from(l: Literal) -> Term {
        Term::Literal(l)
    }
}

impl From<Triple> for Term {
    fn from(t: Triple) -> Term {
        Term::Triple(Arc::new(t))
    }
}

impl Term {
    /// An IRI term (`InvalidArgument` unless `iri` is absolute).
    pub fn iri(iri: &str) -> Result<Term> {
        Ok(Term::Iri(Iri::new(iri)?))
    }

    /// A blank node term with `label` (without `_:`).
    pub fn blank(label: &str) -> Result<Term> {
        Ok(Term::BlankNode(BlankNode::new(label)?))
    }

    pub(crate) fn iri_unchecked(iri: Arc<str>) -> Term {
        Term::Iri(Iri(iri))
    }

    pub(crate) fn blank_unchecked(label: Arc<str>) -> Term {
        Term::BlankNode(BlankNode(label))
    }

    /// Whether this term may be a subject or a graph name (an IRI or a blank node).
    pub fn is_resource(&self) -> bool {
        matches!(self, Term::Iri(_) | Term::BlankNode(_))
    }

    /// The IRI, for an IRI term.
    pub fn as_iri(&self) -> Option<&str> {
        match self {
            Term::Iri(i) => Some(i.as_str()),
            _ => None,
        }
    }

    /// How many levels of triple terms this term has: 0 if it is not one.
    pub(crate) fn nesting(&self) -> usize {
        let mut levels = 0;
        let mut term = self;
        while let Term::Triple(t) = term {
            levels += 1;
            term = &t.object;
        }
        levels
    }

    /// Calls `f` with the label of every blank node of this term, also of those inside triple terms,
    /// the subject before the object.
    pub(crate) fn for_each_blank<'t>(&'t self, f: &mut dyn FnMut(&'t Arc<str>)) {
        match self {
            Term::BlankNode(b) => f(b.label_arc()),
            Term::Triple(t) => {
                t.subject().for_each_blank(f);
                t.object().for_each_blank(f);
            }
            _ => {}
        }
    }

    /// Whether this term is or contains a blank node.
    pub(crate) fn has_blank(&self) -> bool {
        match self {
            Term::BlankNode(_) => true,
            Term::Triple(t) => t.subject().has_blank() || t.object().has_blank(),
            _ => false,
        }
    }

    /// This term with every blank node, also inside triple terms, replaced by what `f` makes of its
    /// label (`None`: it stays), in the order of [`Term::for_each_blank`]. Borrowed if all stay.
    pub(crate) fn map_blanks(&self, f: &mut dyn FnMut(&Arc<str>) -> Option<Term>) -> Cow<'_, Term> {
        let new = match self {
            Term::BlankNode(b) => f(b.label_arc()),
            Term::Triple(t) => match (t.subject().map_blanks(f), t.object().map_blanks(f)) {
                (Cow::Borrowed(_), Cow::Borrowed(_)) => None,
                (s, o) => {
                    let p = t.predicate().clone();
                    Some(Term::from(Triple::unchecked(
                        s.into_owned(),
                        p,
                        o.into_owned(),
                    )))
                }
            },
            _ => None,
        };
        new.map_or(Cow::Borrowed(self), Cow::Owned)
    }

    /// The node ID of this term (see the [module documentation](crate::rdf)).
    pub fn to_node_id(&self) -> String {
        let mut out = String::new();
        write_node_id(&mut out, self);
        out
    }

    /// The canonical N-Triples form of this term.
    pub fn to_ntriples(&self) -> String {
        let mut out = String::new();
        write_term(&mut out, self);
        out
    }

    /// The term a node ID denotes: an absolute IRI, `_:label`, or the canonical N-Triples form
    /// of a literal or a triple term. `InvalidArgument` for anything else, including literals
    /// and triple terms that are not written in canonical form (so a term has one node ID).
    pub fn from_node_id(id: &str) -> Result<Term> {
        let not_a_term = |why: &str| invalid(format!("{id:?} is not an RDF term: {why}"));
        if let Some(label) = id.strip_prefix("_:") {
            return BlankNode::new(label)
                .map(Term::BlankNode)
                .map_err(|_| not_a_term("invalid blank node label"));
        }
        if id.starts_with('"') || id.starts_with("<<(") {
            let mut lx = Lexer::new(id);
            let term = lx.nt_term(0).map_err(|e| not_a_term(&e.to_string()))?;
            if !lx.at_end() {
                return Err(not_a_term("unexpected text after the term"));
            }
            if term.to_ntriples() != id {
                return Err(not_a_term(&format!(
                    "not in canonical N-Triples form (that is {})",
                    term.to_ntriples()
                )));
            }
            return Ok(term);
        }
        if iri::is_absolute(id) {
            return Ok(Term::Iri(Iri(id.into())));
        }
        Err(not_a_term(
            "not an absolute IRI, a blank node `_:label`, a literal or a triple term",
        ))
    }
}

/// An RDF triple, as used by triple terms.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Triple {
    subject: Term,
    predicate: Iri,
    object: Term,
}

impl Triple {
    /// A triple; `InvalidArgument` unless the subject is an IRI or a blank node and the triple
    /// term it makes is nested at most [`MAX_NESTING`] levels deep.
    pub fn new(subject: Term, predicate: Iri, object: Term) -> Result<Triple> {
        if !subject.is_resource() {
            return Err(invalid(format!(
                "the subject of a triple must be an IRI or a blank node, not {subject}"
            )));
        }
        if object.nesting() >= MAX_NESTING {
            return Err(invalid(format!(
                "triple terms are nested more than {MAX_NESTING} levels deep"
            )));
        }
        Ok(Triple {
            subject,
            predicate,
            object,
        })
    }

    pub(crate) fn unchecked(subject: Term, predicate: Iri, object: Term) -> Triple {
        Triple {
            subject,
            predicate,
            object,
        }
    }

    /// The subject (an IRI or a blank node).
    pub fn subject(&self) -> &Term {
        &self.subject
    }

    /// The predicate.
    pub fn predicate(&self) -> &Iri {
        &self.predicate
    }

    /// The object.
    pub fn object(&self) -> &Term {
        &self.object
    }
}

/// A quad: a triple in the default graph (`graph` is `None`) or in a named graph.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Quad {
    pub(crate) subject: Term,
    pub(crate) predicate: Iri,
    pub(crate) object: Term,
    pub(crate) graph: Option<Term>,
}

impl Quad {
    /// A quad; `InvalidArgument` unless the subject and the graph name are IRIs or blank nodes.
    pub fn new(subject: Term, predicate: Iri, object: Term, graph: Option<Term>) -> Result<Quad> {
        if !subject.is_resource() {
            return Err(invalid(format!(
                "the subject of a triple must be an IRI or a blank node, not {subject}"
            )));
        }
        if let Some(g) = &graph
            && !g.is_resource()
        {
            return Err(invalid(format!(
                "a graph name must be an IRI or a blank node, not {g}"
            )));
        }
        Ok(Quad {
            subject,
            predicate,
            object,
            graph,
        })
    }

    /// The subject.
    pub fn subject(&self) -> &Term {
        &self.subject
    }

    /// The predicate.
    pub fn predicate(&self) -> &Iri {
        &self.predicate
    }

    /// The object.
    pub fn object(&self) -> &Term {
        &self.object
    }

    /// The graph name, `None` for the default graph.
    pub fn graph(&self) -> Option<&Term> {
        self.graph.as_ref()
    }

    /// The canonical N-Quads line of this quad, with its final line feed.
    pub fn to_nquads(&self) -> String {
        let mut out = String::new();
        write_quad(&mut out, self);
        out
    }
}

/// Appends `<iri>`.
pub(crate) fn write_iri(out: &mut String, iri: &str) {
    out.push('<');
    out.push_str(iri);
    out.push('>');
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Appends `s` with the escapes of canonical N-Triples (without the quotes).
pub(crate) fn write_escaped(out: &mut String, s: &str) {
    let mut start = 0;
    for (i, c) in s.char_indices() {
        let esc: Option<&str> = match c {
            '\u{8}' => Some("\\b"),
            '\t' => Some("\\t"),
            '\n' => Some("\\n"),
            '\u{C}' => Some("\\f"),
            '\r' => Some("\\r"),
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            _ => None,
        };
        let uchar =
            esc.is_none() && matches!(c as u32, 0..=7 | 0xB | 0xE..=0x1F | 0x7F | 0xFFFE | 0xFFFF);
        if esc.is_some() || uchar {
            out.push_str(&s[start..i]);
            match esc {
                Some(e) => out.push_str(e),
                None => {
                    let n = c as u32;
                    out.push_str("\\u");
                    for shift in [12, 8, 4, 0] {
                        out.push(char::from(HEX[((n >> shift) & 15) as usize]));
                    }
                }
            }
            start = i + c.len_utf8();
        }
    }
    out.push_str(&s[start..]);
}

/// Appends the canonical N-Triples form of a literal.
pub(crate) fn write_literal(out: &mut String, l: &Literal) {
    out.push('"');
    write_escaped(out, &l.lexical);
    out.push('"');
    if let Some(lang) = &l.language {
        out.push('@');
        out.push_str(lang);
        if let Some(d) = l.direction {
            out.push_str("--");
            out.push_str(d.as_str());
        }
    } else if &*l.datatype != xsd::STRING {
        out.push_str("^^");
        write_iri(out, &l.datatype);
    }
}

/// Appends the canonical N-Triples form of a term.
pub(crate) fn write_term(out: &mut String, t: &Term) {
    match t {
        Term::Iri(i) => write_iri(out, i.as_str()),
        Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(&b.0);
        }
        Term::Literal(l) => write_literal(out, l),
        Term::Triple(t) => {
            out.push_str("<<( ");
            write_term(out, &t.subject);
            out.push(' ');
            write_iri(out, t.predicate.as_str());
            out.push(' ');
            write_term(out, &t.object);
            out.push_str(" )>>");
        }
    }
}

/// Appends the node ID of a term.
pub(crate) fn write_node_id(out: &mut String, t: &Term) {
    match t {
        Term::Iri(i) => out.push_str(i.as_str()),
        _ => write_term(out, t),
    }
}

/// The node ID of the triple term whose parts have these node IDs, `None` if RDF has no such term:
/// the subject is an IRI or a blank node, and the predicate an IRI.
pub(crate) fn triple_id([s, p, o]: [&str; 3]) -> Option<String> {
    let is_iri = |id: &str| !id.starts_with(['_', '"', '<']);
    if !(is_iri(s) || s.starts_with('_')) || !is_iri(p) {
        return None;
    }
    let mut id = String::with_capacity(s.len() + p.len() + o.len() + 14);
    id.push_str("<<(");
    for part in [s, p, o] {
        id.push(' ');
        if is_iri(part) {
            write_iri(&mut id, part);
        } else {
            id.push_str(part);
        }
    }
    id.push_str(" )>>");
    Some(id)
}

/// Appends the canonical N-Quads line of a quad (with its line feed).
pub(crate) fn write_quad(out: &mut String, q: &Quad) {
    write_term(out, &q.subject);
    out.push(' ');
    write_iri(out, q.predicate.as_str());
    out.push(' ');
    write_term(out, &q.object);
    if let Some(g) = &q.graph {
        out.push(' ');
        write_term(out, g);
    }
    out.push_str(" .\n");
}

/// A borrowed view of the term a node ID denotes, decoded without copying where possible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermRef<'a> {
    /// An IRI.
    Iri(&'a str),
    /// A blank node label (without `_:`).
    BlankNode(&'a str),
    /// A literal.
    Literal(LiteralRef<'a>),
    /// A triple term, as its node ID (decode it with [`Term::from_node_id`]).
    Triple(&'a str),
}

/// A borrowed literal: the lexical form is copied only when it contains escapes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiteralRef<'a> {
    /// The lexical form.
    pub lexical: Cow<'a, str>,
    /// The datatype IRI.
    pub datatype: &'a str,
    /// The language tag (lower case), if any.
    pub language: Option<&'a str>,
    /// The initial text direction, if any.
    pub direction: Option<BaseDirection>,
}

impl<'a> TermRef<'a> {
    /// Decodes a node ID like [`Term::from_node_id`] (with the same checks), borrowing from it.
    pub fn parse(id: &'a str) -> Result<TermRef<'a>> {
        if id.starts_with('"') {
            Term::from_node_id(id)?;
            let parts = LiteralRef::split(id).expect("a literal was read");
            return Ok(TermRef::Literal(parts));
        }
        if id.starts_with("<<(") {
            Term::from_node_id(id)?;
            return Ok(TermRef::Triple(id));
        }
        if let Some(label) = id.strip_prefix("_:") {
            if is_blank_node_label(label) {
                return Ok(TermRef::BlankNode(label));
            }
        } else if iri::is_absolute(id) {
            return Ok(TermRef::Iri(id));
        }
        Term::from_node_id(id).map(|_| unreachable!("rejected above"))
    }
}

impl<'a> LiteralRef<'a> {
    /// Splits the canonical form of a literal, borrowing from it unless it has escapes. `None` for other
    /// terms. Whether the rest is valid is not checked ([`TermRef::parse`] does that).
    #[inline]
    pub(crate) fn split(id: &'a str) -> Option<LiteralRef<'a>> {
        let text = id.strip_prefix('"')?;
        let mut end = text.find('"')?;
        let escaped = text[..end].contains('\\');
        if escaped {
            // The quote can be an escaped one.
            end = 0;
            while *text.as_bytes().get(end)? != b'"' {
                end += if text.as_bytes()[end] == b'\\' { 2 } else { 1 };
            }
        }
        let (body, rest) = (&text[..end], &text[end + 1..]);
        let (datatype, language, direction) = if let Some(dt) = rest.strip_prefix("^^<") {
            (dt.strip_suffix('>')?, None, None)
        } else if let Some(tag) = rest.strip_prefix('@') {
            match tag.split_once("--") {
                Some((tag, dir)) => (RDF_DIR_LANG_STRING, Some(tag), BaseDirection::parse(dir)),
                None => (RDF_LANG_STRING, Some(tag), None),
            }
        } else {
            (xsd::STRING, None, None)
        };
        let lexical = if escaped {
            Cow::Owned(unescape_canonical(body))
        } else {
            Cow::Borrowed(body)
        };
        Some(LiteralRef {
            lexical,
            datatype,
            language,
            direction,
        })
    }
}

/// Decodes the escapes of a canonical lexical form.
pub(crate) fn unescape_canonical(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('b') => out.push('\u{8}'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('f') => out.push('\u{C}'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            _ => {}
        }
    }
    out
}

impl Literal {
    /// Checks a borrowed view and normalizes its language tag to lower case.
    pub fn from_ref(r: &LiteralRef<'_>) -> Result<Literal> {
        match (r.language, r.direction) {
            (None, None) => Self::typed(&r.lexical, r.datatype),
            (Some(tag), None) if r.datatype == RDF_LANG_STRING => Self::lang(&r.lexical, tag),
            (Some(tag), Some(dir)) if r.datatype == RDF_DIR_LANG_STRING => {
                Self::dir_lang(&r.lexical, tag, dir)
            }
            _ => Err(invalid(
                "literal datatype, language and direction disagree".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_tags_follow_bcp47() {
        for ok in [
            "en",
            "EN-us",
            "zh-Hant-TW",
            "sr-Latn-RS",
            "de-CH-1901",
            "sl-rozaj-biske",
            "en-a-bbb-x-a-ccc",
            "x-whatever",
            "i-klingon",
            "zh-min-nan",
            "es-419",
            "zh-yue",
            "abcdefgh",
            "en-GB-oed",
        ] {
            assert!(is_language_tag(ok), "{ok}");
        }
        for bad in [
            "",
            "e",
            "abcdefghi",
            "en-",
            "-en",
            "en--us",
            "en-a",
            "en-a-b",
            "1en",
            "en_us",
            "é",
            "en-x",
            "en-12345678901",
        ] {
            assert!(!is_language_tag(bad), "{bad}");
        }
    }

    #[test]
    fn escapes_are_canonical() {
        let mut out = String::new();
        write_escaped(
            &mut out,
            "a\u{0}\u{7}\u{8}\t\n\u{B}\u{C}\r\u{E}\u{1F}\"\\\u{7F}\u{FFFE}\u{FFFF}é\u{10000}",
        );
        assert_eq!(
            out,
            "a\\u0000\\u0007\\b\\t\\n\\u000B\\f\\r\\u000E\\u001F\\\"\\\\\\u007F\\uFFFE\\uFFFFé\u{10000}"
        );
        assert_eq!(
            unescape_canonical(&out),
            "a\u{0}\u{7}\u{8}\t\n\u{B}\u{C}\r\u{E}\u{1F}\"\\\u{7F}\u{FFFE}\u{FFFF}é\u{10000}"
        );
    }

    #[test]
    fn node_ids_are_unique_and_canonical() {
        let lit = Term::from(Literal::dir_lang("x\ny", "AR", BaseDirection::Rtl).unwrap());
        assert_eq!(lit.to_node_id(), "\"x\\ny\"@ar--rtl");
        assert_eq!(Term::from_node_id("\"x\\ny\"@ar--rtl").unwrap(), lit);
        for bad in [
            "\"x\"@AR",
            "\"x\"^^<http://www.w3.org/2001/XMLSchema#string>",
            "\"\\u0041\"",
            "<http://a>",
            "<<(<http://a> <http://b> <http://c>)>>",
            "_:",
            "_:a.",
            "relative",
            "\"x\" ",
        ] {
            assert!(Term::from_node_id(bad).is_err(), "{bad}");
        }
        let tt = "<<( _:b <http://p> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> )>>";
        let t = Term::from_node_id(tt).unwrap();
        assert_eq!(t.to_node_id(), tt);
        assert!(matches!(TermRef::parse(tt).unwrap(), TermRef::Triple(_)));
        match TermRef::parse("\"a\\\"b\"^^<http://x/dt>").unwrap() {
            TermRef::Literal(l) => {
                assert_eq!(l.lexical, "a\"b");
                assert_eq!(l.datatype, "http://x/dt");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn literal_node_ids_split_into_parts() {
        let l = LiteralRef::split("\"a b\"@en-gb").unwrap();
        assert_eq!(
            (l.lexical.as_ref(), l.datatype, l.language),
            ("a b", RDF_LANG_STRING, Some("en-gb"))
        );
        let l = LiteralRef::split("\"x\"@ar--rtl").unwrap();
        assert_eq!((l.datatype, l.language), (RDF_DIR_LANG_STRING, Some("ar")));
        let l = LiteralRef::split("\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>").unwrap();
        assert_eq!((l.lexical.as_ref(), l.datatype), ("1", xsd::INTEGER));
        let l = LiteralRef::split("\"a\\nb\\\"\"").unwrap();
        assert_eq!((l.lexical.as_ref(), l.datatype), ("a\nb\"", xsd::STRING));
        assert!(LiteralRef::split("http://ex/a").is_none());
        assert!(LiteralRef::split("<<( _:b <http://p> \"1\" )>>").is_none());
        // The parts make the same literal as the parser reads.
        for text in [
            "",
            "a",
            "é\u{10000}",
            "a\"b",
            "\\",
            "\\\"",
            "x\u{0}\u{FFFE}\n",
            "--@^^<",
        ] {
            for id in [
                Literal::string(text),
                Literal::lang(text, "en-GB").unwrap(),
                Literal::dir_lang(text, "ar", BaseDirection::Rtl).unwrap(),
                Literal::typed(text, "http://x/dt").unwrap(),
            ]
            .map(|l| Term::from(l).to_node_id())
            {
                let parts = LiteralRef::split(&id).unwrap();
                let literal = Term::from(Literal::from_ref(&parts).unwrap());
                assert_eq!(literal, Term::from_node_id(&id).unwrap(), "{id}");
            }
        }
        // What is no term has parts or none, but does not panic.
        for bad in [
            "\"",
            "\"a",
            "\"a\\",
            "\"a\\\"",
            "\"\\é",
            "\"a\"^^<",
            "\"a\"^^<http://x",
        ] {
            assert!(LiteralRef::split(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn triple_terms_nest_at_most_max_nesting_levels() {
        let p = Iri::new("http://p").unwrap();
        let s = Term::iri("http://s").unwrap();
        let mut t = Term::iri("http://o").unwrap();
        for _ in 0..MAX_NESTING {
            t = Triple::new(s.clone(), p.clone(), t).unwrap().into();
        }
        assert!(Triple::new(s.clone(), p.clone(), t.clone()).is_err());
        let id = t.to_node_id();
        assert_eq!(Term::from_node_id(&id).unwrap(), t);
        let deeper = format!("<<( <http://s> <http://p> {id} )>>");
        assert!(Term::from_node_id(&deeper).is_err());
    }
}
