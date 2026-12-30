//! RDF/XML 1.1 and 1.2 parser and serializer.
//!
//! Reading implements the full W3C RDF 1.1 XML Syntax grammar plus RDF 1.2 (`rdf:version`,
//! `its:dir`, `rdf:parseType="Triple"`, `rdf:annotation` and `rdf:annotationNodeID`) over the
//! streaming XML 1.0 + Namespaces parser in [`super::xml`], without stack recursion.
//!
//! Writing produces deterministic, readable RDF/XML: subjects grouped, a `rdf:type` IRI used as
//! the typed node element name where legal, only used prefixes declared, single-use blank nodes
//! written inline, well-formed resource lists written with `rdf:parseType="Collection"`, and
//! RDF 1.2 attributes emitted only when RDF 1.2 constructs occur. Datasets that RDF/XML cannot
//! express (named graphs, predicates without a trailing XML local name or reserved syntax names,
//! characters forbidden by XML 1.0) fail upfront before anything is written.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::dataset::Dataset;
use super::iri::{self, Prefixes};
use super::lex::Interner;
use super::term::{
    BaseDirection, Iri, Literal, MAX_NESTING, Quad, RDF, RDF_DIR_LANG_STRING, RDF_FIRST,
    RDF_LANG_STRING, RDF_NIL, RDF_REIFIES, RDF_REST, RDF_TYPE, Term, Triple, is_language_tag,
};
use super::xml::{
    XML_NS, XMLNS_NS, XmlAttr, XmlEvent, XmlParser, XmlStart, is_canonical_xml_literal, is_ncname,
    is_ncname_char, is_ncname_start, is_xml_char, is_xml_space, write_c14n_attr, write_c14n_text,
};
use super::xsd;
use crate::cancel;
use crate::error::{Error, Result};

const ITS_NS: &str = "http://www.w3.org/2005/11/its";
const RDF_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#RDF";
const RDF_DESCRIPTION: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Description";
const RDF_ID: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#ID";
const RDF_ABOUT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#about";
const RDF_NODE_ID: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nodeID";
const RDF_RESOURCE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#resource";
const RDF_DATATYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#datatype";
const RDF_PARSE_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#parseType";
const RDF_LI: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#li";
const RDF_VERSION: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#version";
const RDF_ANNOTATION: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#annotation";
const RDF_ANNOTATION_NODE_ID: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#annotationNodeID";
const RDF_XML_LITERAL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#XMLLiteral";
const RDF_STATEMENT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#Statement";
const RDF_SUBJECT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#subject";
const RDF_PREDICATE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#predicate";
const RDF_OBJECT: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#object";

/// Local names in `rdf:` forbidden as node element names (`coreSyntaxTerms | li | oldTerms`).
fn is_forbidden_node_element(iri: &str) -> bool {
    let Some(local) = iri.strip_prefix(RDF) else {
        return false;
    };
    matches!(
        local,
        "RDF"
            | "ID"
            | "about"
            | "annotation"
            | "annotationNodeID"
            | "parseType"
            | "resource"
            | "nodeID"
            | "datatype"
            | "version"
            | "li"
            | "aboutEach"
            | "aboutEachPrefix"
            | "bagID"
    )
}

/// Local names in `rdf:` forbidden as property element names (`coreSyntaxTerms | Description | oldTerms`).
fn is_forbidden_property_element(iri: &str) -> bool {
    let Some(local) = iri.strip_prefix(RDF) else {
        return false;
    };
    matches!(
        local,
        "Description"
            | "RDF"
            | "ID"
            | "about"
            | "annotation"
            | "annotationNodeID"
            | "parseType"
            | "resource"
            | "nodeID"
            | "datatype"
            | "version"
            | "aboutEach"
            | "aboutEachPrefix"
            | "bagID"
    )
}

/// Local names in `rdf:` forbidden as property attributes (`coreSyntaxTerms | Description | li | oldTerms`).
fn is_forbidden_rdf_attribute(iri: &str) -> bool {
    let Some(local) = iri.strip_prefix(RDF) else {
        return false;
    };
    matches!(
        local,
        "RDF" | "Description" | "li" | "aboutEach" | "aboutEachPrefix" | "bagID"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RdfVersion {
    V11,
    V12Basic,
    V12,
}

impl RdfVersion {
    fn supports_its_dir(self) -> bool {
        matches!(self, RdfVersion::V12Basic | RdfVersion::V12)
    }

    fn supports_triple_term(self) -> bool {
        matches!(self, RdfVersion::V12)
    }
}

#[derive(Clone)]
struct ScopeCtx {
    base: Option<Arc<str>>,
    language: Option<Arc<str>>,
    direction: Option<BaseDirection>,
    version: RdfVersion,
}

#[derive(PartialEq, Eq)]
enum ParseType {
    None,
    Resource,
    Collection,
    Literal,
    Triple,
}

type RdfAttr = (String, String, usize);

enum Frame {
    RdfRoot {
        ctx: ScopeCtx,
    },
    Node {
        subject: Term,
        ctx: ScopeCtx,
        li_counter: u64,
    },
    PropEmpty,
    PropOpen {
        subject: Term,
        predicate: Iri,
        ctx: ScopeCtx,
        datatype: Option<Iri>,
        reify_id: Option<Iri>,
        annotation: Option<Term>,
        child_node: Option<Term>,
        text: String,
        offset: usize,
    },
    PropCollection {
        subject: Term,
        predicate: Iri,
        ctx: ScopeCtx,
        reify_id: Option<Iri>,
        annotation: Option<Term>,
        items: Vec<Term>,
        offset: usize,
    },
    PropTriple {
        subject: Term,
        predicate: Iri,
        ctx: ScopeCtx,
        reify_id: Option<Iri>,
        annotation: Option<Term>,
        triples: Vec<(Term, Iri, Term)>,
        offset: usize,
    },
}

impl Frame {
    fn ctx(&self) -> Option<&ScopeCtx> {
        match self {
            Frame::RdfRoot { ctx }
            | Frame::Node { ctx, .. }
            | Frame::PropOpen { ctx, .. }
            | Frame::PropCollection { ctx, .. }
            | Frame::PropTriple { ctx, .. } => Some(ctx),
            Frame::PropEmpty => None,
        }
    }
}

/// Parses an RDF/XML document and delivers quads in document order to `sink`. `declared` gets the prefixes of
/// the document.
pub(crate) fn parse<F>(
    text: &str,
    base: Option<&str>,
    dropped: Option<&super::Dropped>,
    declared: Option<&mut Prefixes>,
    iris: &mut Interner,
    sink: F,
) -> Result<()>
where
    F: FnMut(Quad) -> Result<()>,
{
    let mut xml = XmlParser::new(text)?;
    xml.declared = declared.as_ref().map(|_| Prefixes::new());
    let base_arc = base.map(|b| iris.intern(b));
    let mut parser = Parser {
        text,
        dropped,
        xml,
        root_ctx: ScopeCtx {
            base: base_arc,
            language: None,
            direction: None,
            version: RdfVersion::V11,
        },
        stack: Vec::new(),
        seen_ids: HashSet::new(),
        labels: Interner::default(),
        dot_node_ids: HashMap::new(),
        reserved: None,
        next_blank: 0,
        iris,
        sink,
    };
    parser.run()?;
    if let (Some(declared), Some(found)) = (declared, parser.xml.declared) {
        *declared = found;
    }
    Ok(())
}

struct Parser<'a, 'i, F> {
    text: &'a str,
    dropped: Option<&'a super::Dropped>,
    xml: XmlParser<'a>,
    root_ctx: ScopeCtx,
    stack: Vec<Frame>,
    seen_ids: HashSet<Arc<str>>,
    labels: Interner,
    /// Blank node identifiers from `rdf:nodeID` that end in `.` (valid XML `NCName`, not valid
    /// N-Triples `BLANK_NODE_LABEL`) mapped to a distinct generated blank node label.
    dot_node_ids: HashMap<String, Arc<str>>,
    reserved: Option<HashSet<u64>>,
    next_blank: u64,
    iris: &'i mut Interner,
    sink: F,
}

/// Collects numbers `n` of any `g<n>` token in `s` so generated `g0`, `g1`, ... never collide
/// with a `rdf:nodeID="g0"` or `rdf:annotationNodeID="g0"` anywhere in the document.
fn collect_g_numbers(s: &str, out: &mut HashSet<u64>) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'g'
            && (i == 0 || !is_ncname_char(s[..i].chars().next_back().unwrap_or(' ')))
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            let start = i + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            let after_ok = s[end..].chars().next().is_none_or(|c| !is_ncname_char(c));
            if after_ok && let Ok(n) = s[start..end].parse::<u64>() {
                out.insert(n);
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

/// Adds the numbers `n` of the blank nodes that the attributes of the document name `g<n>` when their references are
/// replaced: `g&#48;` is `g0`.
fn collect_expanded_g_numbers(text: &str, out: &mut HashSet<u64>) {
    let Ok(mut xml) = XmlParser::new(text) else {
        return;
    };
    // An error also ends the document for the parser that asks for the numbers.
    while let Ok(event) = xml.next_event() {
        match event {
            XmlEvent::Start(start) => {
                for a in &start.attrs {
                    if a.namespace == RDF
                        && matches!(a.local.as_str(), "nodeID" | "annotationNodeID")
                    {
                        collect_g_numbers(&a.value, out);
                    }
                }
            }
            XmlEvent::Eof => return,
            XmlEvent::End { .. } | XmlEvent::Text { .. } => {}
        }
    }
}

impl<'a, F> Parser<'a, '_, F>
where
    F: FnMut(Quad) -> Result<()>,
{
    fn current_ctx(&self) -> &ScopeCtx {
        self.stack
            .iter()
            .rev()
            .find_map(Frame::ctx)
            .unwrap_or(&self.root_ctx)
    }

    fn fresh_blank_arc(&mut self) -> Arc<str> {
        if self.reserved.is_none() {
            let mut set = HashSet::new();
            collect_g_numbers(self.text, &mut set);
            // The document is read twice only if it can have such an attribute: ontologies use entities for their
            // namespaces, and seldom name a blank node.
            let names_blank_nodes = |s: &str| s.contains("odeID");
            if self.text.contains('&')
                && (names_blank_nodes(self.text) || self.xml.entity_values().any(names_blank_nodes))
            {
                collect_expanded_g_numbers(self.text, &mut set);
            }
            self.reserved = Some(set);
        }
        let reserved = self.reserved.as_ref().expect("initialized");
        while reserved.contains(&self.next_blank) {
            self.next_blank += 1;
        }
        let label: Arc<str> = format!("g{}", self.next_blank).into();
        self.next_blank += 1;
        label
    }

    fn fresh_blank(&mut self) -> Term {
        Term::blank_unchecked(self.fresh_blank_arc())
    }

    fn node_id_term(&mut self, id: &str, offset: usize) -> Result<Term> {
        if !is_ncname(id) {
            return self
                .xml
                .err(offset, format!("{id:?} is not a valid XML NCName"));
        }
        if id.ends_with('.') {
            let arc = match self.dot_node_ids.get(id) {
                Some(existing) => existing.clone(),
                None => {
                    let fresh = self.fresh_blank_arc();
                    self.dot_node_ids.insert(id.to_string(), fresh.clone());
                    fresh
                }
            };
            return Ok(Term::blank_unchecked(arc));
        }
        Ok(Term::blank_unchecked(self.labels.intern(id)))
    }

    fn check_iri(&mut self, s: &str, offset: usize) -> Result<Iri> {
        if let Some(a) = self.iris.get(s) {
            return Ok(Iri::unchecked(a));
        }
        if !iri::is_absolute(s) {
            return self
                .xml
                .err(offset, format!("{s:?} is not a valid absolute IRI"));
        }
        Ok(Iri::unchecked(self.iris.intern(s)))
    }

    fn resolve_iri(&mut self, base: Option<&str>, raw: &str, offset: usize) -> Result<Iri> {
        if !raw.is_empty()
            && let Some(a) = self.iris.get(raw)
        {
            return Ok(Iri::unchecked(a));
        }
        if iri::is_absolute(raw) {
            return Ok(Iri::unchecked(self.iris.intern(raw)));
        }
        if !iri::is_reference(raw) {
            return self
                .xml
                .err(offset, format!("{raw:?} is not a valid IRI reference"));
        }
        let Some(b) = base else {
            return self.xml.err(
                offset,
                format!(
                    "relative IRI reference {raw:?} without a base IRI (pass base or use xml:base)"
                ),
            );
        };
        match iri::resolve(b, raw) {
            Ok(resolved) => Ok(Iri::unchecked(self.iris.intern(&resolved))),
            Err(e) => self.xml.err(offset, format!("cannot resolve {raw:?}: {e}")),
        }
    }

    fn claim_rdf_id(&mut self, base: Option<&str>, id: &str, offset: usize) -> Result<Iri> {
        if !is_ncname(id) {
            return self.xml.err(
                offset,
                format!("rdf:ID value {id:?} is not a valid XML NCName"),
            );
        }
        let frag = format!("#{id}");
        let iri = self.resolve_iri(base, &frag, offset)?;
        if !self.seen_ids.insert(iri.as_arc().clone()) {
            return self.xml.err(
                offset,
                format!("duplicate rdf:ID resolving to <{}>", iri.as_str()),
            );
        }
        Ok(iri)
    }

    fn rdf_iri(&mut self, full: &str) -> Iri {
        Iri::unchecked(self.iris.intern(full))
    }

    fn make_plain_literal(&self, value: String, ctx: &ScopeCtx) -> Term {
        let direction = if ctx.language.is_some() && ctx.version.supports_its_dir() {
            ctx.direction
        } else {
            None
        };
        Term::Literal(Literal::unchecked(
            value.into(),
            None,
            ctx.language.clone(),
            direction,
        ))
    }

    fn emit_raw(&mut self, subject: Term, predicate: Iri, object: Term) -> Result<()> {
        cancel::poll();
        for frame in self.stack.iter_mut().rev() {
            if let Frame::PropTriple { triples, .. } = frame {
                triples.push((subject, predicate, object));
                return Ok(());
            }
        }
        (self.sink)(Quad {
            subject,
            predicate,
            object,
            graph: None,
        })
    }

    fn emit_statement(
        &mut self,
        subject: Term,
        predicate: Iri,
        object: Term,
        reify_id: Option<Iri>,
        annotation: Option<Term>,
        offset: usize,
    ) -> Result<()> {
        self.emit_raw(subject.clone(), predicate.clone(), object.clone())?;
        if let Some(reifier) = annotation {
            if object.nesting() >= MAX_NESTING {
                return self.xml.err(
                    offset,
                    format!("triple terms are nested more than {MAX_NESTING} levels deep"),
                );
            }
            let tt =
                Triple::new(subject.clone(), predicate.clone(), object.clone()).map_err(|e| {
                    Error::RdfSyntax {
                        message: e.to_string(),
                        line: 1,
                        column: 1,
                        offset,
                    }
                })?;
            let reifies = self.rdf_iri(RDF_REIFIES);
            self.emit_raw(reifier, reifies, Term::Triple(Arc::new(tt)))?;
        }
        if let Some(stmt_iri) = reify_id {
            let stmt = Term::Iri(stmt_iri);
            let rdf_type = self.rdf_iri(RDF_TYPE);
            let rdf_statement = Term::Iri(self.rdf_iri(RDF_STATEMENT));
            let rdf_subject = self.rdf_iri(RDF_SUBJECT);
            let rdf_predicate = self.rdf_iri(RDF_PREDICATE);
            let rdf_object = self.rdf_iri(RDF_OBJECT);
            self.emit_raw(stmt.clone(), rdf_type, rdf_statement)?;
            self.emit_raw(stmt.clone(), rdf_subject, subject)?;
            self.emit_raw(stmt.clone(), rdf_predicate, Term::Iri(predicate))?;
            self.emit_raw(stmt, rdf_object, object)?;
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        loop {
            match self.xml.next_event()? {
                XmlEvent::Eof => return Ok(()),
                XmlEvent::Start(start) => self.on_start(start)?,
                XmlEvent::Text { text, offset } => self.on_text(text, offset)?,
                XmlEvent::End { offset } => self.on_end(offset)?,
            }
        }
    }

    /// Processes scope attributes (`xml:base`, `xml:lang`, `rdf:version`, `its:dir`, `its:version`,
    /// reserved `xml*` attributes) and returns `(new_ctx, remaining_rdf_attributes)`.
    fn extract_scope_and_attrs(&mut self, attrs: Vec<XmlAttr>) -> Result<(ScopeCtx, Vec<RdfAttr>)> {
        let inherited = self.current_ctx().clone();
        let mut base = inherited.base.clone();
        let mut language = inherited.language.clone();
        let mut version = inherited.version;
        let mut raw_its_dir: Option<(String, usize)> = None;
        let mut rdf_attrs: Vec<(String, String, usize)> = Vec::new();
        let mut seen_rdf_iris: HashSet<String> = HashSet::new();

        for a in attrs {
            if a.namespace == XML_NS {
                match a.local.as_str() {
                    "lang" => {
                        if a.value.is_empty() {
                            language = None;
                        } else {
                            if !is_language_tag(&a.value) {
                                return self.xml.err(
                                    a.offset,
                                    format!(
                                        "{:?} is not a well-formed language tag (BCP 47)",
                                        a.value
                                    ),
                                );
                            }
                            language = Some(a.value.to_ascii_lowercase().into());
                        }
                    }
                    "base" => {
                        let resolved =
                            self.resolve_iri(inherited.base.as_deref(), &a.value, a.offset)?;
                        base = Some(resolved.as_arc().clone());
                    }
                    _ => {}
                }
                continue;
            }
            // Reserved XML names (§5.1.2): prefix starting with `xml` or unprefixed local starting with `xml`.
            if start_with_xml_ci(&a.prefix) || (a.prefix.is_empty() && start_with_xml_ci(&a.local))
            {
                continue;
            }
            if a.namespace == ITS_NS && a.local == "dir" {
                raw_its_dir = Some((a.value, a.offset));
                continue;
            }
            if a.namespace == ITS_NS && a.local == "version" {
                continue;
            }

            let attr_iri = if !a.namespace.is_empty() {
                if a.namespace.len() > RDF.len() && a.namespace.starts_with(RDF) {
                    return self.xml.err(
                        a.offset,
                        format!(
                            "namespace {:?} extends the RDF namespace IRI, which is forbidden",
                            a.namespace
                        ),
                    );
                }
                format!("{}{}", a.namespace, a.local)
            } else if matches!(
                a.local.as_str(),
                "ID" | "about" | "parseType" | "resource" | "type" | "version"
            ) {
                format!("{RDF}{}", a.local)
            } else {
                return self.xml.err(
                    a.offset,
                    format!(
                        "unprefixed attribute {:?} is not allowed in RDF/XML",
                        a.local
                    ),
                );
            };

            if !seen_rdf_iris.insert(attr_iri.clone()) {
                return self
                    .xml
                    .err(a.offset, format!("duplicate RDF attribute <{attr_iri}>"));
            }
            if attr_iri == RDF_VERSION {
                version = match a.value.as_str() {
                    "1.1" => RdfVersion::V11,
                    "1.2-basic" => RdfVersion::V12Basic,
                    "1.2" => RdfVersion::V12,
                    other => {
                        return self.xml.err(
                            a.offset,
                            format!(
                                "unsupported rdf:version {other:?} (expected \"1.1\", \"1.2-basic\" or \"1.2\")"
                            ),
                        );
                    }
                };
                continue;
            }
            rdf_attrs.push((attr_iri, a.value, a.offset));
        }

        let direction = if version.supports_its_dir() {
            match raw_its_dir {
                Some((val, at)) => match val.as_str() {
                    "" => None,
                    "ltr" => Some(BaseDirection::Ltr),
                    "rtl" => Some(BaseDirection::Rtl),
                    other => {
                        return self.xml.err(
                            at,
                            format!("its:dir must be \"ltr\", \"rtl\" or \"\", not {other:?}"),
                        );
                    }
                },
                None => inherited.direction,
            }
        } else {
            inherited.direction
        };

        Ok((
            ScopeCtx {
                base,
                language,
                direction,
                version,
            },
            rdf_attrs,
        ))
    }

    fn on_start(&mut self, start: XmlStart) -> Result<()> {
        if start.namespace.is_empty() {
            return self.xml.err(
                start.offset,
                format!("element <{}> has no XML namespace", start.local),
            );
        }
        if start.namespace.len() > RDF.len() && start.namespace.starts_with(RDF) {
            return self.xml.err(
                start.offset,
                format!(
                    "namespace {:?} extends the RDF namespace IRI, which is forbidden",
                    start.namespace
                ),
            );
        }
        let elem_iri_str = format!("{}{}", start.namespace, start.local);
        let (ctx, attrs) = self.extract_scope_and_attrs(start.attrs)?;

        match self.stack.last() {
            None => {
                if elem_iri_str == RDF_RDF {
                    if let Some((bad, _, at)) = attrs.first() {
                        return self.xml.err(
                            *at,
                            format!("attribute <{bad}> is not allowed on <rdf:RDF>"),
                        );
                    }
                    self.stack.push(Frame::RdfRoot { ctx });
                } else {
                    self.start_node_element(&elem_iri_str, start.offset, ctx, attrs)?;
                }
            }
            Some(
                Frame::RdfRoot { .. } | Frame::PropCollection { .. } | Frame::PropTriple { .. },
            ) => {
                self.start_node_element(&elem_iri_str, start.offset, ctx, attrs)?;
            }
            Some(Frame::PropOpen {
                datatype,
                child_node,
                text,
                ..
            }) => {
                if datatype.is_some() {
                    return self.xml.err(
                        start.offset,
                        "a property element with rdf:datatype cannot contain child elements",
                    );
                }
                if child_node.is_some() {
                    return self.xml.err(
                        start.offset,
                        "a property element can contain at most one node element (use rdf:parseType=\"Collection\" for a list)",
                    );
                }
                if !text.bytes().all(is_xml_space) {
                    return self.xml.err(
                        start.offset,
                        "mixed text and child element inside property element",
                    );
                }
                self.start_node_element(&elem_iri_str, start.offset, ctx, attrs)?;
            }
            Some(Frame::PropEmpty) => {
                return self.xml.err(
                    start.offset,
                    "child elements are not allowed inside an empty property element (with rdf:resource, rdf:nodeID or property attributes)",
                );
            }
            Some(Frame::Node { .. }) => {
                self.start_property_element(&elem_iri_str, start.offset, ctx, attrs)?;
            }
        }
        Ok(())
    }

    fn start_node_element(
        &mut self,
        elem_iri_str: &str,
        offset: usize,
        ctx: ScopeCtx,
        attrs: Vec<(String, String, usize)>,
    ) -> Result<()> {
        if is_forbidden_node_element(elem_iri_str) {
            return self.xml.err(
                offset,
                format!("<{elem_iri_str}> is forbidden as a node element name"),
            );
        }
        let elem_iri = self.check_iri(elem_iri_str, offset)?;

        let mut id_attr: Option<(String, usize)> = None;
        let mut node_id_attr: Option<(String, usize)> = None;
        let mut about_attr: Option<(String, usize)> = None;
        let mut type_attr: Option<(String, usize)> = None;
        let mut prop_attrs: Vec<(Iri, String)> = Vec::new();

        for (auri, aval, aoff) in attrs {
            if is_forbidden_rdf_attribute(&auri) {
                return self
                    .xml
                    .err(aoff, format!("attribute <{auri}> is forbidden in RDF/XML"));
            }
            match auri.as_str() {
                RDF_ID => id_attr = Some((aval, aoff)),
                RDF_NODE_ID => node_id_attr = Some((aval, aoff)),
                RDF_ABOUT => about_attr = Some((aval, aoff)),
                RDF_TYPE => type_attr = Some((aval, aoff)),
                RDF_RESOURCE
                | RDF_DATATYPE
                | RDF_PARSE_TYPE
                | RDF_ANNOTATION
                | RDF_ANNOTATION_NODE_ID => {
                    return self.xml.err(
                        aoff,
                        format!("attribute <{auri}> is not allowed on a node element"),
                    );
                }
                _ => {
                    let p = self.check_iri(&auri, aoff)?;
                    prop_attrs.push((p, aval));
                }
            }
        }

        let subject = match (id_attr, node_id_attr, about_attr) {
            (Some((id, at)), None, None) => {
                Term::Iri(self.claim_rdf_id(ctx.base.as_deref(), &id, at)?)
            }
            (None, Some((nid, at)), None) => self.node_id_term(&nid, at)?,
            (None, None, Some((about, at))) => {
                Term::Iri(self.resolve_iri(ctx.base.as_deref(), &about, at)?)
            }
            (None, None, None) => self.fresh_blank(),
            _ => {
                return self.xml.err(
                    offset,
                    "at most one of rdf:ID, rdf:nodeID and rdf:about may appear on a node element",
                );
            }
        };

        if elem_iri.as_str() != RDF_DESCRIPTION {
            let rdf_type = self.rdf_iri(RDF_TYPE);
            self.emit_raw(subject.clone(), rdf_type, Term::Iri(elem_iri))?;
        }
        if let Some((tval, tat)) = type_attr {
            let t_iri = self.resolve_iri(ctx.base.as_deref(), &tval, tat)?;
            let rdf_type = self.rdf_iri(RDF_TYPE);
            self.emit_raw(subject.clone(), rdf_type, Term::Iri(t_iri))?;
        }
        for (p_iri, val) in prop_attrs {
            let lit = self.make_plain_literal(val, &ctx);
            self.emit_raw(subject.clone(), p_iri, lit)?;
        }

        self.stack.push(Frame::Node {
            subject,
            ctx,
            li_counter: 0,
        });
        Ok(())
    }

    fn start_property_element(
        &mut self,
        elem_iri_str: &str,
        offset: usize,
        ctx: ScopeCtx,
        attrs: Vec<(String, String, usize)>,
    ) -> Result<()> {
        if is_forbidden_property_element(elem_iri_str) {
            return self.xml.err(
                offset,
                format!("<{elem_iri_str}> is forbidden as a property element name"),
            );
        }
        let parent_subject = match self.stack.last_mut() {
            Some(Frame::Node { subject, .. }) => subject.clone(),
            _ => unreachable!("start_property_element only called under Frame::Node"),
        };
        let predicate = if elem_iri_str == RDF_LI {
            let Some(Frame::Node { li_counter, .. }) = self.stack.last_mut() else {
                unreachable!()
            };
            *li_counter += 1;
            let expanded = format!("{RDF}_{}", *li_counter);
            self.rdf_iri(&expanded)
        } else {
            self.check_iri(elem_iri_str, offset)?
        };

        let mut id_attr: Option<(String, usize)> = None;
        let mut resource_attr: Option<(String, usize)> = None;
        let mut node_id_attr: Option<(String, usize)> = None;
        let mut datatype_attr: Option<(String, usize)> = None;
        let mut parse_type = ParseType::None;
        let mut parse_type_at = offset;
        let mut annotation_attr: Option<(String, usize)> = None;
        let mut annotation_node_id_attr: Option<(String, usize)> = None;
        let mut type_attr: Option<(String, usize)> = None;
        let mut prop_attrs: Vec<(Iri, String)> = Vec::new();

        for (auri, aval, aoff) in attrs {
            if is_forbidden_rdf_attribute(&auri) {
                return self
                    .xml
                    .err(aoff, format!("attribute <{auri}> is forbidden in RDF/XML"));
            }
            match auri.as_str() {
                RDF_ABOUT => {
                    return self
                        .xml
                        .err(aoff, "rdf:about is not allowed on a property element");
                }
                RDF_ID => id_attr = Some((aval, aoff)),
                RDF_RESOURCE => resource_attr = Some((aval, aoff)),
                RDF_NODE_ID => node_id_attr = Some((aval, aoff)),
                RDF_DATATYPE => datatype_attr = Some((aval, aoff)),
                RDF_ANNOTATION => annotation_attr = Some((aval, aoff)),
                RDF_ANNOTATION_NODE_ID => annotation_node_id_attr = Some((aval, aoff)),
                RDF_PARSE_TYPE => {
                    parse_type_at = aoff;
                    parse_type = match aval.as_str() {
                        "Resource" => ParseType::Resource,
                        "Collection" => ParseType::Collection,
                        "Triple" => ParseType::Triple,
                        _ => ParseType::Literal,
                    };
                }
                RDF_TYPE => type_attr = Some((aval, aoff)),
                _ => {
                    let p = self.check_iri(&auri, aoff)?;
                    prop_attrs.push((p, aval));
                }
            }
        }

        if annotation_attr.is_some() && annotation_node_id_attr.is_some() {
            return self.xml.err(
                offset,
                "cannot specify both rdf:annotation and rdf:annotationNodeID on the same property element",
            );
        }

        let reify_id = match id_attr {
            Some((id, at)) => Some(self.claim_rdf_id(ctx.base.as_deref(), &id, at)?),
            None => None,
        };
        let annotation = if let Some((ann, at)) = annotation_attr {
            Some(Term::Iri(self.resolve_iri(
                ctx.base.as_deref(),
                &ann,
                at,
            )?))
        } else if let Some((nid, at)) = annotation_node_id_attr {
            Some(self.node_id_term(&nid, at)?)
        } else {
            None
        };

        if parse_type != ParseType::None {
            if resource_attr.is_some()
                || node_id_attr.is_some()
                || datatype_attr.is_some()
                || type_attr.is_some()
                || !prop_attrs.is_empty()
            {
                return self.xml.err(
                    parse_type_at,
                    "rdf:parseType cannot be combined with rdf:resource, rdf:nodeID, rdf:datatype or property attributes",
                );
            }
            match parse_type {
                ParseType::Resource => {
                    let blank = self.fresh_blank();
                    self.emit_statement(
                        parent_subject,
                        predicate,
                        blank.clone(),
                        reify_id,
                        annotation,
                        offset,
                    )?;
                    self.stack.push(Frame::Node {
                        subject: blank,
                        ctx,
                        li_counter: 0,
                    });
                }
                ParseType::Collection => {
                    self.stack.push(Frame::PropCollection {
                        subject: parent_subject,
                        predicate,
                        ctx,
                        reify_id,
                        annotation,
                        items: Vec::new(),
                        offset,
                    });
                }
                ParseType::Literal => {
                    let canonical = self.xml.read_canonical_xml_literal()?;
                    let dt = self.rdf_iri(RDF_XML_LITERAL);
                    let lit = Term::Literal(Literal::unchecked(
                        canonical.into(),
                        Some(dt.as_arc().clone()),
                        None,
                        None,
                    ));
                    self.emit_statement(
                        parent_subject,
                        predicate,
                        lit,
                        reify_id,
                        annotation,
                        offset,
                    )?;
                }
                ParseType::Triple => {
                    if ctx.version.supports_triple_term() {
                        let depth = self
                            .stack
                            .iter()
                            .filter(|f| matches!(f, Frame::PropTriple { .. }))
                            .count();
                        if depth >= MAX_NESTING {
                            return self.xml.err(
                                parse_type_at,
                                format!(
                                    "triple terms are nested more than {MAX_NESTING} levels deep"
                                ),
                            );
                        }
                    } else if let Some(dropped) = self.dropped {
                        dropped.record(
                            self.text,
                            parse_type_at,
                            super::DropReason::UnknownParseType,
                            "Triple",
                        )?;
                    }
                    self.stack.push(Frame::PropTriple {
                        subject: parent_subject,
                        predicate,
                        ctx,
                        reify_id,
                        annotation,
                        triples: Vec::new(),
                        offset,
                    });
                }
                ParseType::None => unreachable!(),
            }
            return Ok(());
        }

        if let Some((dt_raw, dt_at)) = datatype_attr {
            if resource_attr.is_some()
                || node_id_attr.is_some()
                || type_attr.is_some()
                || !prop_attrs.is_empty()
            {
                return self.xml.err(
                    dt_at,
                    "rdf:datatype cannot be combined with rdf:resource, rdf:nodeID or property attributes",
                );
            }
            let dt = self.resolve_iri(ctx.base.as_deref(), &dt_raw, dt_at)?;
            if dt.as_str() == RDF_LANG_STRING || dt.as_str() == RDF_DIR_LANG_STRING {
                return self.xml.err(
                    dt_at,
                    format!(
                        "explicit datatype <{}> is not allowed without a language tag",
                        dt.as_str()
                    ),
                );
            }
            self.stack.push(Frame::PropOpen {
                subject: parent_subject,
                predicate,
                ctx,
                datatype: Some(dt),
                reify_id,
                annotation,
                child_node: None,
                text: String::new(),
                offset,
            });
            return Ok(());
        }

        if resource_attr.is_some()
            || node_id_attr.is_some()
            || type_attr.is_some()
            || !prop_attrs.is_empty()
        {
            let target = match (resource_attr, node_id_attr) {
                (Some((res, rat)), None) => {
                    Term::Iri(self.resolve_iri(ctx.base.as_deref(), &res, rat)?)
                }
                (None, Some((nid, nat))) => self.node_id_term(&nid, nat)?,
                (None, None) => self.fresh_blank(),
                (Some((_, rat)), Some(_)) => {
                    return self.xml.err(
                        rat,
                        "cannot specify both rdf:resource and rdf:nodeID on the same property element",
                    );
                }
            };
            for (p_iri, val) in prop_attrs {
                let lit = self.make_plain_literal(val, &ctx);
                self.emit_raw(target.clone(), p_iri, lit)?;
            }
            if let Some((tval, tat)) = type_attr {
                let t_iri = self.resolve_iri(ctx.base.as_deref(), &tval, tat)?;
                let rdf_type = self.rdf_iri(RDF_TYPE);
                self.emit_raw(target.clone(), rdf_type, Term::Iri(t_iri))?;
            }
            self.emit_statement(
                parent_subject,
                predicate,
                target,
                reify_id,
                annotation,
                offset,
            )?;
            self.stack.push(Frame::PropEmpty);
            return Ok(());
        }

        self.stack.push(Frame::PropOpen {
            subject: parent_subject,
            predicate,
            ctx,
            datatype: None,
            reify_id,
            annotation,
            child_node: None,
            text: String::new(),
            offset,
        });
        Ok(())
    }

    fn on_text(&mut self, text: String, offset: usize) -> Result<()> {
        match self.stack.last_mut() {
            Some(Frame::PropOpen {
                child_node,
                text: buf,
                ..
            }) => {
                if child_node.is_some() && !text.bytes().all(is_xml_space) {
                    return self.xml.err(
                        offset,
                        "mixed text and child element inside property element",
                    );
                }
                buf.push_str(&text);
                Ok(())
            }
            Some(Frame::PropEmpty) => {
                if !text.bytes().all(is_xml_space) {
                    return self.xml.err(
                        offset,
                        "character data is not allowed inside an empty property element",
                    );
                }
                Ok(())
            }
            _ => {
                if !text.bytes().all(is_xml_space) {
                    return self.xml.err(offset, format!("unexpected text {text:?}"));
                }
                Ok(())
            }
        }
    }

    fn on_end(&mut self, _end_offset: usize) -> Result<()> {
        let Some(frame) = self.stack.pop() else {
            return Ok(());
        };
        match frame {
            Frame::RdfRoot { .. } | Frame::PropEmpty => {}
            Frame::Node { subject, .. } => match self.stack.last_mut() {
                Some(Frame::PropOpen { child_node, .. }) => {
                    *child_node = Some(subject);
                }
                Some(Frame::PropCollection { items, .. }) => {
                    items.push(subject);
                }
                _ => {}
            },
            Frame::PropOpen {
                subject,
                predicate,
                ctx,
                datatype,
                reify_id,
                annotation,
                child_node,
                text,
                offset,
            } => {
                let obj = if let Some(node) = child_node {
                    node
                } else if let Some(dt) = datatype {
                    Term::Literal(Literal::unchecked(
                        text.into(),
                        Some(dt.as_arc().clone()),
                        None,
                        None,
                    ))
                } else {
                    self.make_plain_literal(text, &ctx)
                };
                self.emit_statement(subject, predicate, obj, reify_id, annotation, offset)?;
            }
            Frame::PropCollection {
                subject,
                predicate,
                reify_id,
                annotation,
                items,
                offset,
                ..
            } => {
                let rdf_nil = Term::Iri(self.rdf_iri(RDF_NIL));
                if items.is_empty() {
                    self.emit_statement(subject, predicate, rdf_nil, reify_id, annotation, offset)?;
                } else {
                    let cells: Vec<Term> = (0..items.len()).map(|_| self.fresh_blank()).collect();
                    self.emit_statement(
                        subject,
                        predicate,
                        cells[0].clone(),
                        reify_id,
                        annotation,
                        offset,
                    )?;
                    let rdf_first = self.rdf_iri(RDF_FIRST);
                    let rdf_rest = self.rdf_iri(RDF_REST);
                    for (i, item) in items.into_iter().enumerate() {
                        self.emit_raw(cells[i].clone(), rdf_first.clone(), item)?;
                        let next = cells.get(i + 1).cloned().unwrap_or_else(|| rdf_nil.clone());
                        self.emit_raw(cells[i].clone(), rdf_rest.clone(), next)?;
                    }
                }
            }
            Frame::PropTriple {
                subject,
                predicate,
                ctx,
                reify_id,
                annotation,
                mut triples,
                offset,
            } => {
                // (Without the version, the statement is left out: W3C test `rdf12-xml-tt-01`.)
                if ctx.version.supports_triple_term() {
                    if triples.len() != 1 {
                        return self.xml.err(
                            offset,
                            format!(
                                "rdf:parseType=\"Triple\" must contain exactly 1 triple, found {}",
                                triples.len()
                            ),
                        );
                    }
                    let (ts, tp, to) = triples.pop().expect("len == 1");
                    if to.nesting() >= MAX_NESTING {
                        return self.xml.err(
                            offset,
                            format!("triple terms are nested more than {MAX_NESTING} levels deep"),
                        );
                    }
                    let tt = Triple::new(ts, tp, to).map_err(|e| Error::RdfSyntax {
                        message: e.to_string(),
                        line: 1,
                        column: 1,
                        offset,
                    })?;
                    self.emit_statement(
                        subject,
                        predicate,
                        Term::Triple(Arc::new(tt)),
                        reify_id,
                        annotation,
                        offset,
                    )?;
                }
            }
        }
        Ok(())
    }
}

fn start_with_xml_ci(s: &str) -> bool {
    s.len() >= 3 && s.as_bytes()[..3].eq_ignore_ascii_case(b"xml")
}

// ============================================================================
// RDF/XML Serializer
// ============================================================================

const MAX_INLINE: usize = 32;

#[derive(Default)]
struct Usage {
    object_of: Vec<usize>,
    subject_of: Vec<usize>,
    elsewhere: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Labelled,
    Inline,
    Free,
    ListHead,
    ListCell,
    Annotation,
}

fn blank_label(t: &Term) -> Option<&str> {
    match t {
        Term::BlankNode(b) => Some(b.label()),
        _ => None,
    }
}

fn check_xml_chars(s: &str, what: &str) -> Result<()> {
    if let Some(bad) = s.chars().find(|&c| !is_xml_char(c)) {
        return Err(Error::InvalidArgument(format!(
            "{what} contains character U+{:04X}, which XML 1.0 forbids and RDF/XML cannot represent",
            bad as u32
        )));
    }
    Ok(())
}

fn check_term_xml_chars(t: &Term) -> Result<()> {
    match t {
        Term::Iri(i) => check_xml_chars(i.as_str(), "an IRI"),
        Term::BlankNode(b) => check_xml_chars(b.label(), "a blank node label"),
        Term::Literal(l) => {
            check_xml_chars(l.lexical(), "a literal")?;
            check_xml_chars(l.datatype(), "a datatype IRI")
        }
        Term::Triple(tr) => {
            check_term_xml_chars(tr.subject())?;
            check_xml_chars(tr.predicate().as_str(), "a predicate IRI")?;
            check_term_xml_chars(tr.object())
        }
    }
}

/// Splits an IRI `iri` into `(namespace_iri, local_ncname)` suitable for an XML element QName,
/// preferring a namespace already bound in `ns_to_prefix`.
fn split_element_iri<'a>(
    iri: &'a str,
    ns_to_prefix: &HashMap<String, String>,
) -> Option<(&'a str, &'a str)> {
    // First try longest matching registered namespace whose remainder is a valid NCName.
    let mut best: Option<(&'a str, &'a str)> = None;
    for ns in ns_to_prefix.keys() {
        let ns = ns.as_str();
        if let Some(local) = iri.strip_prefix(ns)
            && is_ncname(local)
            && valid_element_namespace(ns)
            && best.is_none_or(|(b_ns, _)| ns.len() > b_ns.len())
        {
            let iri_ns = &iri[..ns.len()];
            best = Some((iri_ns, local));
        }
    }
    if best.is_some() {
        return best;
    }

    // General split (RDF/XML §7): longest trailing NCNameChar suffix, advancing to NCNameStartChar.
    let mut split = iri.len();
    for (i, c) in iri.char_indices().rev() {
        if is_ncname_char(c) {
            split = i;
        } else {
            break;
        }
    }
    for (rel, c) in iri[split..].char_indices() {
        let at = split + rel;
        let ns = &iri[..at];
        let local = &iri[at..];
        if is_ncname_start(c) && !ns.is_empty() && valid_element_namespace(ns) {
            return Some((ns, local));
        }
    }
    None
}

fn valid_element_namespace(ns: &str) -> bool {
    ns != XML_NS
        && ns != XMLNS_NS
        && !(ns.len() > RDF.len() && ns.starts_with(RDF))
        && iri::is_absolute(ns)
}

fn validate_predicate_iri(p: &str, ns_to_prefix: &HashMap<String, String>) -> Result<()> {
    check_xml_chars(p, "a predicate IRI")?;
    if is_forbidden_property_element(p) || p == RDF_LI {
        return Err(Error::InvalidArgument(format!(
            "predicate <{p}> is a reserved RDF/XML syntax name and cannot be written in RDF/XML"
        )));
    }
    if split_element_iri(p, ns_to_prefix).is_none() {
        return Err(Error::InvalidArgument(format!(
            "predicate <{p}> has no XML local name at its end and cannot be written in RDF/XML"
        )));
    }
    Ok(())
}

fn validate_triple_predicates(tr: &Triple, ns_to_prefix: &HashMap<String, String>) -> Result<()> {
    validate_predicate_iri(tr.predicate().as_str(), ns_to_prefix)?;
    if let Term::Triple(sub) = tr.object() {
        validate_triple_predicates(sub, ns_to_prefix)?;
    }
    Ok(())
}

/// Serializes `dataset` as readable, deterministic RDF/XML.
pub(crate) fn write(dataset: &Dataset, prefixes: &Prefixes) -> Result<String> {
    if let Some(g) = dataset.graph_names().first() {
        return Err(Error::InvalidArgument(format!(
            "the dataset has named graphs (such as {g}); write it as N-Quads or TriG"
        )));
    }

    // The namespaces with a prefix that XML allows. Not the empty one, because an element without a namespace
    // in an XML literal would get one, and none that begins with `xml`, which is reserved.
    let mut ns_to_prefix: HashMap<String, String> = HashMap::new();
    let mut taken_prefixes: HashSet<String> =
        HashSet::from(["rdf".into(), "xml".into(), "xmlns".into(), "its".into()]);
    ns_to_prefix.insert(RDF.into(), "rdf".into());

    for (pfx, ns) in prefixes.iter() {
        if ns == RDF || !valid_element_namespace(ns) || ns_to_prefix.contains_key(ns) {
            continue;
        }
        if !pfx.is_empty()
            && is_ncname(pfx)
            && !start_with_xml_ci(pfx)
            && taken_prefixes.insert(pfx.to_string())
        {
            ns_to_prefix.insert(ns.to_string(), pfx.to_string());
        }
    }

    let quads = dataset.quads();
    let mut checked_preds: HashSet<&str> = HashSet::new();
    for q in quads {
        cancel::poll();
        check_term_xml_chars(&q.subject)?;
        if checked_preds.insert(q.predicate.as_str()) {
            validate_predicate_iri(q.predicate.as_str(), &ns_to_prefix)?;
        }
        check_term_xml_chars(&q.object)?;
        if let Term::Triple(tr) = &q.object {
            validate_triple_predicates(tr, &ns_to_prefix)?;
        }
    }

    if quads.is_empty() {
        return Ok(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/>\n"
                .into(),
        );
    }

    let mut w = XmlWriter {
        quads,
        ns_to_prefix,
        qname_cache: HashMap::new(),
        taken_prefixes,
        next_ns: 1,
        used_prefixes: BTreeMap::new(),
        used_rdf12: false,
        used_its: false,
        shapes: HashMap::new(),
        usage: HashMap::new(),
        annotations: HashMap::new(),
        lists: HashMap::new(),
        bnode_ids: HashMap::new(),
        body: String::new(),
    };
    w.prepare();
    w.write_all();
    Ok(w.finish())
}

struct XmlWriter<'d> {
    quads: &'d [Quad],
    ns_to_prefix: HashMap<String, String>,
    qname_cache: HashMap<&'d str, Option<(String, String, String)>>,
    taken_prefixes: HashSet<String>,
    next_ns: usize,
    used_prefixes: BTreeMap<String, String>,
    used_rdf12: bool,
    used_its: bool,
    shapes: HashMap<&'d str, Shape>,
    usage: HashMap<&'d str, Usage>,
    /// At most one primary blank-node annotation reifier per asserted quad index.
    annotations: HashMap<usize, &'d str>,
    lists: HashMap<&'d str, Vec<&'d Term>>,
    bnode_ids: HashMap<&'d str, String>,
    body: String,
}

impl<'d> XmlWriter<'d> {
    fn prepare(&mut self) {
        let quads = self.quads;
        let mut usage: HashMap<&'d str, Usage> = HashMap::new();
        fn mark_nested<'d>(t: &'d Term, usage: &mut HashMap<&'d str, Usage>) {
            match t {
                Term::BlankNode(b) => usage.entry(b.label()).or_default().elsewhere = true,
                Term::Triple(tr) => {
                    mark_nested(tr.subject(), usage);
                    mark_nested(tr.object(), usage);
                }
                _ => {}
            }
        }
        for (i, q) in quads.iter().enumerate() {
            cancel::poll();
            if let Some(b) = blank_label(&q.subject) {
                usage.entry(b).or_default().subject_of.push(i);
            }
            match &q.object {
                Term::BlankNode(b) => usage.entry(b.label()).or_default().object_of.push(i),
                Term::Triple(tr) => {
                    mark_nested(tr.subject(), &mut usage);
                    mark_nested(tr.object(), &mut usage);
                }
                _ => {}
            }
        }

        let mut labels: Vec<&'d str> = usage.keys().copied().collect();
        cancel::sort(&mut labels);

        // Map every blank node label to a collision-free XML NCName.
        let mut taken_ncnames: HashSet<String> = labels
            .iter()
            .copied()
            .filter(|l| is_ncname(l))
            .map(str::to_string)
            .collect();
        for &b in &labels {
            let nc = if is_ncname(b) {
                b.to_string()
            } else {
                let mut candidate = format!("n_{b}");
                let mut k = 1usize;
                while !taken_ncnames.insert(candidate.clone()) {
                    candidate = format!("n_{b}_{k}");
                    k += 1;
                }
                candidate
            };
            self.bnode_ids.insert(b, nc);
        }

        // Primary annotation reifiers: blank node used only as subject, with one `rdf:reifies`
        // pointing to an asserted quad that has no primary reifier yet.
        let mut shapes: HashMap<&'d str, Shape> = HashMap::new();
        let mut annotations: HashMap<usize, &'d str> = HashMap::new();
        for &b in &labels {
            cancel::poll();
            let u = &usage[b];
            if u.elsewhere || !u.object_of.is_empty() || u.subject_of.is_empty() {
                continue;
            }
            let reifies: Vec<usize> = u
                .subject_of
                .iter()
                .copied()
                .filter(|&i| quads[i].predicate.as_str() == RDF_REIFIES)
                .collect();
            let [r] = reifies[..] else { continue };
            let Term::Triple(t) = &quads[r].object else {
                continue;
            };
            let asserted = Quad {
                subject: t.subject().clone(),
                predicate: t.predicate().clone(),
                object: t.object().clone(),
                graph: None,
            };
            if let Ok(at) = quads.binary_search(&asserted)
                && !annotations.contains_key(&at)
            {
                shapes.insert(b, Shape::Annotation);
                annotations.insert(at, b);
            }
        }

        // Well-formed resource collections (`parseType="Collection"` requires IRI/blank items!).
        let is_cell = |b: &str, shapes: &HashMap<&str, Shape>| -> Option<(&'d Term, &'d Term)> {
            let u = usage.get(b)?;
            if u.elsewhere
                || u.object_of.len() != 1
                || u.subject_of.len() != 2
                || shapes.contains_key(b)
            {
                return None;
            }
            let (mut first, mut rest) = (None, None);
            for &i in &u.subject_of {
                if annotations.contains_key(&i) {
                    return None;
                }
                match quads[i].predicate.as_str() {
                    RDF_FIRST => first = Some(&quads[i].object),
                    RDF_REST => rest = Some(&quads[i].object),
                    _ => return None,
                }
            }
            let f = first?;
            if !matches!(f, Term::Iri(_) | Term::BlankNode(_)) {
                return None;
            }
            Some((f, rest?))
        };

        let mut lists: HashMap<&'d str, Vec<&'d Term>> = HashMap::new();
        let mut list_cells: HashMap<&'d str, Vec<&'d str>> = HashMap::new();
        for &b in &labels {
            cancel::poll();
            if is_cell(b, &shapes).is_none() {
                continue;
            }
            let referer = &quads[usage[b].object_of[0]];
            if referer.predicate.as_str() == RDF_REST
                && blank_label(&referer.subject).is_some_and(|p| is_cell(p, &shapes).is_some())
            {
                continue;
            }
            let mut items = Vec::new();
            let mut cells = vec![b];
            let mut cur = b;
            let mut seen: HashSet<&str> = HashSet::new();
            let valid = loop {
                cancel::poll();
                if !seen.insert(cur) {
                    break false;
                }
                let Some((first, rest)) = is_cell(cur, &shapes) else {
                    break false;
                };
                items.push(first);
                if rest.as_iri() == Some(RDF_NIL) {
                    break true;
                }
                match blank_label(rest) {
                    Some(next)
                        if usage[next].object_of.len() == 1
                            && quads[usage[next].object_of[0]].predicate.as_str() == RDF_REST =>
                    {
                        cells.push(next);
                        cur = next;
                    }
                    _ => break false,
                }
            };
            if valid {
                shapes.insert(b, Shape::ListHead);
                for &c in &cells[1..] {
                    shapes.insert(c, Shape::ListCell);
                }
                lists.insert(b, items);
                list_cells.insert(b, cells);
            }
        }

        // A `ListHead` whose single referrer is the `rdf:first` of another `ListHead`/`ListCell`
        // cannot be written as `parseType="Collection"` directly (collection items in RDF/XML are
        // node elements, not property elements), so demote such nested inner heads to normal cells.
        let mut demote_heads: Vec<&'d str> = Vec::new();
        for &head in lists.keys() {
            let ref_q = &quads[usage[head].object_of[0]];
            if ref_q.predicate.as_str() == RDF_FIRST
                && blank_label(&ref_q.subject).is_some_and(|s| {
                    matches!(shapes.get(s), Some(Shape::ListHead | Shape::ListCell))
                })
            {
                demote_heads.push(head);
            }
        }
        cancel::sort(&mut demote_heads);
        for head in demote_heads {
            lists.remove(head);
            if let Some(cells) = list_cells.remove(head) {
                for c in cells {
                    shapes.remove(c);
                }
            }
        }

        // Single-use inline blank nodes and free top-level blank nodes.
        for &b in &labels {
            cancel::poll();
            if shapes.contains_key(b) {
                continue;
            }
            let u = &usage[b];
            if u.elsewhere || u.object_of.len() > 1 {
                continue;
            }
            shapes.insert(
                b,
                if u.object_of.is_empty() {
                    Shape::Free
                } else {
                    Shape::Inline
                },
            );
        }

        self.shapes = shapes;
        self.annotations = annotations;
        self.lists = lists;
        self.usage = usage;
        self.bound_nesting(&labels, &list_cells);
    }

    fn shape(&self, t: &Term) -> Shape {
        blank_label(t)
            .and_then(|b| self.shapes.get(b).copied())
            .unwrap_or(Shape::Labelled)
    }

    fn demote<'a>(
        &mut self,
        b: &'d str,
        list_cells: &'a HashMap<&'d str, Vec<&'d str>>,
    ) -> Vec<&'d str> {
        if self.shapes.get(b) == Some(&Shape::ListHead) {
            self.lists.remove(b);
            let cells = list_cells.get(b).cloned().unwrap_or_else(|| vec![b]);
            for &c in &cells {
                self.shapes.insert(c, Shape::Labelled);
            }
            cells
        } else {
            self.shapes.insert(b, Shape::Labelled);
            vec![b]
        }
    }

    fn nested_children(&self, rows: &[usize]) -> Vec<&'d str> {
        let mut out = Vec::new();
        for &i in rows {
            let q = &self.quads[i];
            if let Some(b) = blank_label(&q.object)
                && matches!(self.shapes.get(b), Some(Shape::Inline | Shape::ListHead))
            {
                out.push(b);
            }
        }
        out
    }

    fn bound_nesting(&mut self, labels: &[&'d str], list_cells: &HashMap<&'d str, Vec<&'d str>>) {
        let quads = self.quads;
        let all: Vec<usize> = (0..quads.len()).collect();
        let mut depth: HashMap<&'d str, usize> = HashMap::new();
        let mut stack: Vec<(&'d str, usize)> = Vec::new();

        for rows in all.chunk_by(|&a, &b| quads[a].subject == quads[b].subject) {
            cancel::poll_by(rows.len());
            let subject = &quads[rows[0]].subject;
            match self.shape(subject) {
                Shape::Labelled | Shape::Free | Shape::Annotation => {
                    stack.extend(self.nested_children(rows).into_iter().map(|c| (c, 1)));
                }
                _ => continue,
            }
        }

        self.explore_nesting(&mut stack, &mut depth, list_cells);

        for &b in labels {
            if matches!(self.shapes.get(b), Some(Shape::Inline | Shape::ListHead))
                && !depth.contains_key(b)
            {
                for top in self.demote(b, list_cells) {
                    depth.insert(top, 0);
                    let rows = self.usage[top].subject_of.clone();
                    stack.extend(self.nested_children(&rows).into_iter().map(|c| (c, 1)));
                }
                self.explore_nesting(&mut stack, &mut depth, list_cells);
            }
        }
    }

    fn explore_nesting(
        &mut self,
        stack: &mut Vec<(&'d str, usize)>,
        depth: &mut HashMap<&'d str, usize>,
        list_cells: &HashMap<&'d str, Vec<&'d str>>,
    ) {
        while let Some((b, d)) = stack.pop() {
            cancel::poll();
            if depth.contains_key(b) {
                continue;
            }
            if d > MAX_INLINE {
                for top in self.demote(b, list_cells) {
                    depth.insert(top, 0);
                    let rows = self.usage[top].subject_of.clone();
                    stack.extend(self.nested_children(&rows).into_iter().map(|c| (c, 1)));
                }
                continue;
            }
            depth.insert(b, d);
            let children = if self.shapes.get(b) == Some(&Shape::ListHead) {
                self.lists[b]
                    .iter()
                    .filter_map(|t| blank_label(t))
                    .filter(|x| {
                        matches!(self.shapes.get(*x), Some(Shape::Inline | Shape::ListHead))
                    })
                    .collect()
            } else {
                let rows = self.usage[b].subject_of.clone();
                self.nested_children(&rows)
            };
            stack.extend(children.into_iter().map(|c| (c, d + 1)));
        }
    }

    fn qname_for(&mut self, iri: &'d str) -> Option<String> {
        if let Some(cached) = self.qname_cache.get(iri) {
            if let Some((pfx, ns, qname)) = cached {
                if pfx != "rdf" && !self.used_prefixes.contains_key(pfx) {
                    self.used_prefixes.insert(pfx.clone(), ns.clone());
                }
                return Some(qname.clone());
            }
            return None;
        }
        let Some((ns, local)) = split_element_iri(iri, &self.ns_to_prefix) else {
            self.qname_cache.insert(iri, None);
            return None;
        };
        let pfx = if let Some(existing) = self.ns_to_prefix.get(ns) {
            existing.clone()
        } else {
            let mut candidate;
            loop {
                candidate = format!("ns{}", self.next_ns);
                self.next_ns += 1;
                if self.taken_prefixes.insert(candidate.clone()) {
                    break;
                }
            }
            self.ns_to_prefix.insert(ns.to_string(), candidate.clone());
            candidate
        };
        if pfx != "rdf" {
            self.used_prefixes.insert(pfx.clone(), ns.to_string());
        }
        let qname = format!("{pfx}:{local}");
        self.qname_cache
            .insert(iri, Some((pfx, ns.to_string(), qname.clone())));
        Some(qname)
    }

    /// Picks a typed node element tag (`Some((tag_qname, consumed_quad_idx))`) if `rows` has an
    /// unannotated `rdf:type` triple with a representable class IRI != `rdf:Description`.
    fn choose_typed_tag(&mut self, rows: &[usize]) -> Option<(String, usize)> {
        for &i in rows {
            if self.annotations.contains_key(&i) {
                continue;
            }
            let q = &self.quads[i];
            if q.predicate.as_str() == RDF_TYPE
                && let Term::Iri(class_iri) = &q.object
            {
                let c = class_iri.as_str();
                if c != RDF_DESCRIPTION
                    && !is_forbidden_node_element(c)
                    && let Some(qname) = self.qname_for(c)
                {
                    return Some((qname, i));
                }
            }
        }
        None
    }

    fn indent(&mut self, level: usize) {
        for _ in 0..level {
            self.body.push_str("  ");
        }
    }

    fn write_all(&mut self) {
        let quads = self.quads;
        let all: Vec<usize> = (0..quads.len()).collect();
        for group in all.chunk_by(|&a, &b| quads[a].subject == quads[b].subject) {
            cancel::poll();
            let s = &quads[group[0]].subject;
            match self.shape(s) {
                Shape::Labelled => self.write_node_element(s, group, true, 1),
                Shape::Free => self.write_node_element(s, group, false, 1),
                Shape::Annotation => {
                    // Emit remaining properties of the annotation reifier (excluding `rdf:reifies`,
                    // which `rdf:annotationNodeID` on the annotated property element already emits!).
                    let extra: Vec<usize> = group
                        .iter()
                        .copied()
                        .filter(|&i| quads[i].predicate.as_str() != RDF_REIFIES)
                        .collect();
                    if !extra.is_empty() {
                        self.write_node_element(s, &extra, true, 1);
                    }
                }
                Shape::Inline | Shape::ListHead | Shape::ListCell => {}
            }
        }
    }

    fn write_node_element(
        &mut self,
        subject: &'d Term,
        rows: &[usize],
        with_identity: bool,
        level: usize,
    ) {
        let typed = self.choose_typed_tag(rows);
        let (tag, skip_idx) = match typed {
            Some((qname, idx)) => (qname, Some(idx)),
            None => ("rdf:Description".to_string(), None),
        };
        let remaining: Vec<usize> = rows
            .iter()
            .copied()
            .filter(|&i| Some(i) != skip_idx)
            .collect();

        self.indent(level);
        self.body.push('<');
        self.body.push_str(&tag);
        if with_identity {
            match subject {
                Term::Iri(i) => {
                    self.body.push_str(" rdf:about=\"");
                    write_c14n_attr(&mut self.body, i.as_str());
                    self.body.push('"');
                }
                Term::BlankNode(b) => {
                    let nc = &self.bnode_ids[b.label()];
                    self.body.push_str(" rdf:nodeID=\"");
                    self.body.push_str(nc);
                    self.body.push('"');
                }
                _ => unreachable!("subjects are IRIs or blank nodes"),
            }
        }
        if remaining.is_empty() {
            self.body.push_str("/>\n");
            return;
        }
        self.body.push_str(">\n");
        for qi in remaining {
            self.write_property_element(qi, level + 1);
        }
        self.indent(level);
        self.body.push_str("</");
        self.body.push_str(&tag);
        self.body.push_str(">\n");
    }

    fn write_property_element(&mut self, qi: usize, level: usize) {
        cancel::poll();
        let p_iri = self.quads[qi].predicate.as_str();
        let prop_tag = self
            .qname_for(p_iri)
            .expect("validated all predicates upfront");
        let ann_nc = self.annotations.get(&qi).map(|&b| {
            self.used_rdf12 = true;
            self.bnode_ids[b].clone()
        });
        let obj = &self.quads[qi].object;
        self.write_property_with_object(&prop_tag, obj, ann_nc.as_deref(), level);
    }

    fn write_property_with_object(
        &mut self,
        prop_tag: &str,
        obj: &'d Term,
        ann_node_id: Option<&str>,
        level: usize,
    ) {
        self.indent(level);
        self.body.push('<');
        self.body.push_str(prop_tag);
        if let Some(nc) = ann_node_id {
            self.body.push_str(" rdf:annotationNodeID=\"");
            self.body.push_str(nc);
            self.body.push('"');
        }

        match obj {
            Term::Iri(i) => {
                self.body.push_str(" rdf:resource=\"");
                write_c14n_attr(&mut self.body, i.as_str());
                self.body.push_str("\"/>\n");
            }
            Term::BlankNode(b) => {
                let label = b.label();
                match self.shapes.get(label).copied().unwrap_or(Shape::Labelled) {
                    Shape::Inline => {
                        let sub_rows = self.usage[label].subject_of.clone();
                        if sub_rows.is_empty() {
                            self.body.push_str(" rdf:parseType=\"Resource\"/>\n");
                        } else if let Some((typed_tag, skip_idx)) = self.choose_typed_tag(&sub_rows)
                        {
                            let rem: Vec<usize> =
                                sub_rows.into_iter().filter(|&i| i != skip_idx).collect();
                            self.body.push_str(">\n");
                            self.indent(level + 1);
                            self.body.push('<');
                            self.body.push_str(&typed_tag);
                            if rem.is_empty() {
                                self.body.push_str("/>\n");
                            } else {
                                self.body.push_str(">\n");
                                for r in rem {
                                    self.write_property_element(r, level + 2);
                                }
                                self.indent(level + 1);
                                self.body.push_str("</");
                                self.body.push_str(&typed_tag);
                                self.body.push_str(">\n");
                            }
                            self.indent(level);
                            self.body.push_str("</");
                            self.body.push_str(prop_tag);
                            self.body.push_str(">\n");
                        } else {
                            self.body.push_str(" rdf:parseType=\"Resource\">\n");
                            for r in sub_rows {
                                self.write_property_element(r, level + 1);
                            }
                            self.indent(level);
                            self.body.push_str("</");
                            self.body.push_str(prop_tag);
                            self.body.push_str(">\n");
                        }
                    }
                    Shape::ListHead => {
                        let items = self.lists[label].clone();
                        self.body.push_str(" rdf:parseType=\"Collection\">\n");
                        for item in items {
                            self.write_collection_item(item, level + 1);
                        }
                        self.indent(level);
                        self.body.push_str("</");
                        self.body.push_str(prop_tag);
                        self.body.push_str(">\n");
                    }
                    _ => {
                        let nc = &self.bnode_ids[label];
                        self.body.push_str(" rdf:nodeID=\"");
                        self.body.push_str(nc);
                        self.body.push_str("\"/>\n");
                    }
                }
            }
            Term::Literal(l) => {
                self.write_literal_tail(prop_tag, l, level);
            }
            Term::Triple(tr) => {
                self.used_rdf12 = true;
                self.body.push_str(" rdf:parseType=\"Triple\">\n");
                self.write_triple_term_node(tr, level + 1);
                self.indent(level);
                self.body.push_str("</");
                self.body.push_str(prop_tag);
                self.body.push_str(">\n");
            }
        }
    }

    fn write_collection_item(&mut self, item: &'d Term, level: usize) {
        cancel::poll();
        match item {
            Term::Iri(i) => {
                self.indent(level);
                self.body.push_str("<rdf:Description rdf:about=\"");
                write_c14n_attr(&mut self.body, i.as_str());
                self.body.push_str("\"/>\n");
            }
            Term::BlankNode(b) => {
                let label = b.label();
                if self.shapes.get(label) == Some(&Shape::Inline) {
                    let sub_rows = self.usage[label].subject_of.clone();
                    self.write_node_element(item, &sub_rows, false, level);
                } else {
                    self.indent(level);
                    let nc = &self.bnode_ids[label];
                    self.body.push_str("<rdf:Description rdf:nodeID=\"");
                    self.body.push_str(nc);
                    self.body.push_str("\"/>\n");
                }
            }
            _ => unreachable!("collection items are filtered to IRIs and blank nodes"),
        }
    }

    fn write_triple_term_node(&mut self, tr: &'d Triple, level: usize) {
        self.indent(level);
        self.body.push_str("<rdf:Description");
        match tr.subject() {
            Term::Iri(i) => {
                self.body.push_str(" rdf:about=\"");
                write_c14n_attr(&mut self.body, i.as_str());
                self.body.push('"');
            }
            Term::BlankNode(b) => {
                let nc = &self.bnode_ids[b.label()];
                self.body.push_str(" rdf:nodeID=\"");
                self.body.push_str(nc);
                self.body.push('"');
            }
            _ => unreachable!("triple term subjects are IRIs or blank nodes"),
        }
        self.body.push_str(">\n");
        let p_tag = self
            .qname_for(tr.predicate().as_str())
            .expect("validated triple term predicate upfront");
        self.write_property_with_object(&p_tag, tr.object(), None, level + 1);
        self.indent(level);
        self.body.push_str("</rdf:Description>\n");
    }

    fn write_literal_tail(&mut self, prop_tag: &str, l: &Literal, level: usize) {
        let lex = l.lexical();
        if let Some(lang) = l.language() {
            self.body.push_str(" xml:lang=\"");
            write_c14n_attr(&mut self.body, lang);
            self.body.push('"');
            if let Some(dir) = l.direction() {
                self.used_rdf12 = true;
                self.used_its = true;
                self.body.push_str(" its:dir=\"");
                self.body.push_str(dir.as_str());
                self.body.push('"');
            }
        } else if l.datatype() == RDF_XML_LITERAL && is_canonical_xml_literal(lex, level + 1) {
            self.body.push_str(" rdf:parseType=\"Literal\">");
            self.body.push_str(lex);
            self.body.push_str("</");
            self.body.push_str(prop_tag);
            self.body.push_str(">\n");
            return;
        } else if l.datatype() != xsd::STRING {
            self.body.push_str(" rdf:datatype=\"");
            write_c14n_attr(&mut self.body, l.datatype());
            self.body.push('"');
        }
        if lex.is_empty() {
            self.body.push_str("/>\n");
        } else {
            self.body.push('>');
            write_c14n_text(&mut self.body, lex);
            self.body.push_str("</");
            self.body.push_str(prop_tag);
            self.body.push_str(">\n");
        }
    }

    fn finish(self) -> String {
        let mut out = String::with_capacity(self.body.len() + 192);
        out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<rdf:RDF\n  xmlns:rdf=\"");
        out.push_str(RDF);
        out.push('"');
        if self.used_its {
            out.push_str("\n  xmlns:its=\"");
            out.push_str(ITS_NS);
            out.push('"');
        }
        for (pfx, ns) in &self.used_prefixes {
            out.push_str("\n  xmlns:");
            out.push_str(pfx);
            out.push_str("=\"");
            write_c14n_attr(&mut out, ns);
            out.push('"');
        }
        if self.used_rdf12 {
            out.push_str("\n  rdf:version=\"1.2\"");
        }
        if self.used_its {
            out.push_str("\n  its:version=\"2.0\"");
        }
        out.push_str(">\n");
        out.push_str(&self.body);
        out.push_str("</rdf:RDF>\n");
        out
    }
}
