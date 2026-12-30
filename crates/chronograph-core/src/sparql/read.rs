//! Reading query results that another program has written: the SPARQL 1.1 Query Results JSON, XML and
//! TSV formats, with the triple terms and base directions that `results` and `formats` write.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::parser::check_variable_name;
use super::results::{QueryResult, Solutions};
use crate::cancel::{self, Large};
use crate::error::{Error, Result};
use crate::rdf::jsonld::json::{self, Json, Value};
use crate::rdf::lex::{Interner, Lexer, syntax_error};
use crate::rdf::writer::turtle_number;
use crate::rdf::xml::{XML_NS, XmlEvent, XmlParser, XmlStart};
use crate::rdf::{
    BaseDirection, Iri, Literal, MAX_NESTING, RDF_DIR_LANG_STRING, RDF_LANG_STRING, Term, Triple,
    is_blank_node_label, xsd,
};

/// A format that [`read_results`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResultsFormat {
    /// SPARQL 1.1 Query Results JSON Format.
    Json,
    /// SPARQL Query Results XML Format.
    Xml,
    /// SPARQL 1.1 Query Results TSV Format.
    Tsv,
}

impl ResultsFormat {
    /// The format with a name: `json`, `srj`, `xml`, `srx`, `tsv` (case-insensitive) or a media type
    /// (`application/sparql-results+json`, `application/sparql-results+xml`,
    /// `text/tab-separated-values`). `InvalidArgument` for any other, and for CSV, whose values have no
    /// types: nothing tells an IRI from a string there.
    pub fn from_name(name: &str) -> Result<ResultsFormat> {
        match name.to_ascii_lowercase().as_str() {
            "json" | "srj" | "application/sparql-results+json" => Ok(ResultsFormat::Json),
            "xml" | "srx" | "application/sparql-results+xml" => Ok(ResultsFormat::Xml),
            "tsv" | "text/tab-separated-values" => Ok(ResultsFormat::Tsv),
            "csv" | "text/csv" => Err(Error::InvalidArgument(
                "results in CSV cannot be read back: the format has no types, so an IRI, a blank node \
                 and a string look the same; ask for \"json\", \"xml\" or \"tsv\""
                    .into(),
            )),
            _ => Err(Error::InvalidArgument(format!(
                "unknown results format {name:?} (expected \"json\", \"xml\" or \"tsv\")"
            ))),
        }
    }
}

/// Reads the result of a `SELECT` or an `ASK` query from a results format (`ASK` has no form in TSV).
/// It is never a [`QueryResult::Graph`].
///
/// Terms are checked as in an RDF document: IRIs are absolute, language tags well-formed (and in lower
/// case), and triple terms nest up to [`MAX_NESTING`] levels. Blank nodes keep their labels, except
/// that one no RDF syntax can write (JSON and XML allow any text) becomes `b0`, `b1`, ..., leaving out
/// the labels of the document.
///
/// [`Error::RdfSyntax`] with the position for malformed input. `LimitExceeded` for a table that is
/// mostly unbound variables and much larger than the document.
///
/// ```
/// use chronograph_core::sparql::{ResultsFormat, read_results};
///
/// let result = read_results("?who\t?age\n<http://ex/ann>\t41\n", ResultsFormat::Tsv)?;
/// let rows = result.solutions().unwrap();
/// assert_eq!(rows.get(0, "who").unwrap().as_iri(), Some("http://ex/ann"));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn read_results(text: &str, format: ResultsFormat) -> Result<QueryResult> {
    let table = Table {
        text,
        variables: Vec::new(),
        columns: HashMap::new(),
        rows: Large::new(Vec::new()),
        labels: HashSet::new(),
        foreign: Vec::new(),
    };
    match format {
        ResultsFormat::Json => table.json(),
        ResultsFormat::Xml => table.xml(),
        ResultsFormat::Tsv => table.tsv(),
    }
}

/// The objects around a term in JSON, and the two that each triple term adds.
const JSON_DEPTH: usize = 2 * MAX_NESTING + 8;

const NO_VARIABLES: &str = "the answer of an ASK has no variables";
const RESULTS_NS: &str = "http://www.w3.org/2005/sparql-results#";
const ITS_NS: &str = "http://www.w3.org/2005/11/its";

/// What has been read.
struct Table<'a> {
    text: &'a str,
    variables: Vec<String>,
    columns: HashMap<String, usize>,
    rows: Large<Vec<Vec<Option<Term>>>>,
    /// The labels of blank nodes.
    labels: HashSet<Arc<str>>,
    /// Those among them that RDF does not have, in the order in which they came.
    foreign: Vec<Arc<str>>,
}

impl Table<'_> {
    fn error(&self, at: usize, message: impl Into<String>) -> Error {
        syntax_error(self.text, at, message)
    }

    /// The error of a value that stands at `at`.
    fn located(&self, at: usize) -> impl Fn(Error) -> Error {
        move |e| match e {
            Error::InvalidArgument(message) => self.error(at, message),
            e => e,
        }
    }

    fn declare(&mut self, name: &str, at: usize) -> Result<()> {
        check_variable_name(name).map_err(self.located(at))?;
        let column = self.variables.len();
        if self.columns.insert(name.to_owned(), column).is_some() {
            return Err(self.error(at, format!("the variable ?{name} is there twice")));
        }
        self.variables.push(name.to_owned());
        Ok(())
    }

    /// Adds a solution without values. The formats leave out what is unbound, so a small document could
    /// stand for a table that no memory holds.
    fn row(&mut self) -> Result<()> {
        cancel::poll();
        let most = self.text.len().saturating_mul(16).max(1 << 20);
        if (self.rows.len() + 1).saturating_mul(self.variables.len()) > most {
            return Err(Error::LimitExceeded(format!(
                "the results have more than {most} places for values, mostly unbound: too many for \
                 a document of {} bytes",
                self.text.len()
            )));
        }
        self.rows.push(vec![None; self.variables.len()]);
        Ok(())
    }

    /// Gives a variable its value in the last solution.
    fn bind(&mut self, name: &str, term: Term, at: usize) -> Result<()> {
        let Some(&column) = self.columns.get(name) else {
            return Err(self.error(at, format!("the variable ?{name} is not in the head")));
        };
        let place = self.rows.last_mut().map(|row| &mut row[column]);
        if place.and_then(|place| place.replace(term)).is_some() {
            return Err(self.error(at, format!("?{name} has two values in one solution")));
        }
        Ok(())
    }

    fn iri(&self, iri: &str, at: usize) -> Result<Term> {
        Term::iri(iri).map_err(self.located(at))
    }

    fn blank(&mut self, label: &str) -> Term {
        let label = match self.labels.get(label) {
            Some(known) => known.clone(),
            None => {
                let new: Arc<str> = label.into();
                self.labels.insert(new.clone());
                if !is_blank_node_label(label) {
                    self.foreign.push(new.clone());
                }
                new
            }
        };
        Term::blank_unchecked(label)
    }

    fn literal(
        &self,
        lexical: &str,
        datatype: Option<&str>,
        language: Option<&str>,
        direction: Option<&str>,
        at: usize,
    ) -> Result<Term> {
        let literal = match (language, direction) {
            (Some(tag), _) => {
                let implied = match direction {
                    Some(_) => RDF_DIR_LANG_STRING,
                    None => RDF_LANG_STRING,
                };
                if let Some(other) = datatype.filter(|&d| d != implied) {
                    let message =
                        format!("a literal with a language tag cannot have the datatype <{other}>");
                    return Err(self.error(at, message));
                }
                match direction {
                    None => Literal::lang(lexical, tag),
                    Some(d) => {
                        let d = BaseDirection::parse(d).ok_or_else(|| {
                            self.error(at, format!("the base direction {d:?} is not ltr or rtl"))
                        })?;
                        Literal::dir_lang(lexical, tag, d)
                    }
                }
            }
            (None, Some(_)) => {
                return Err(self.error(at, "a base direction needs a language tag"));
            }
            (None, None) => Literal::typed(lexical, datatype.unwrap_or(xsd::STRING)),
        };
        literal.map(Term::Literal).map_err(self.located(at))
    }

    fn triple(&self, subject: Term, predicate: Term, object: Term, at: usize) -> Result<Term> {
        let Term::Iri(predicate) = predicate else {
            return Err(self.error(at, "the predicate of a triple term must be an IRI"));
        };
        let triple = Triple::new(subject, predicate, object).map_err(self.located(at))?;
        Ok(Term::from(triple))
    }

    fn solutions(mut self) -> QueryResult {
        if !self.foreign.is_empty() {
            let mut names = HashMap::new();
            let mut numbered = (0u64..).map(|n| Arc::from(format!("b{n}")));
            for label in std::mem::take(&mut self.foreign) {
                let new = numbered.find(|name| !self.labels.contains(name));
                names.insert(label, new.expect("a label that is not taken"));
            }
            for row in self.rows.iter_mut() {
                cancel::poll();
                for term in row.iter_mut().flatten() {
                    let mut new =
                        |label: &Arc<str>| names.get(label).cloned().map(Term::blank_unchecked);
                    if let Cow::Owned(new) = term.map_blanks(&mut new) {
                        *term = new;
                    }
                }
            }
        }
        QueryResult::Solutions(Solutions {
            variables: self.variables,
            rows: self.rows.into_inner(),
        })
    }

    // ----- JSON -----

    fn json(mut self) -> Result<QueryResult> {
        let document = json::parse_results(self.text, JSON_DEPTH)?;
        let head = self.member(&document, "head")?;
        if head.object().is_none() {
            return Err(self.error(head.at, "\"head\" must be an object"));
        }
        let optional = |name: &str| {
            let member = head.object().and_then(|o| o.get(name));
            member.map(|member| self.array(member)).transpose()
        };
        for link in optional("link")?.into_iter().flatten() {
            self.string(link)?;
        }
        let variables = optional("vars")?;
        let boolean = document.object().and_then(|o| o.get("boolean"));
        let results = document.object().and_then(|o| o.get("results"));
        let results = match (boolean, results) {
            (Some(value), None) => {
                if let Some(name) = variables.and_then(<[Json]>::first) {
                    return Err(self.error(name.at, NO_VARIABLES));
                }
                return match value.boolean() {
                    Some(b) => Ok(QueryResult::Boolean(b)),
                    None => Err(self.error(value.at, "\"boolean\" must be true or false")),
                };
            }
            (None, Some(results)) => results,
            (Some(_), Some(results)) => {
                return Err(self.error(results.at, "both \"boolean\" and \"results\""));
            }
            (None, None) => {
                let message = "expected \"results\" or \"boolean\" beside \"head\"";
                return Err(self.error(document.at, message));
            }
        };
        for name in self.array(self.member(head, "vars")?)? {
            self.declare(self.string(name)?, name.at)?;
        }
        for solution in self.array(self.member(results, "bindings")?)? {
            let Some(bindings) = solution.object() else {
                return Err(self.error(solution.at, "a solution must be an object"));
            };
            self.row()?;
            for (name, value) in bindings {
                let term = self.json_term(value)?;
                self.bind(name, term, value.at)?;
            }
        }
        Ok(self.solutions())
    }

    fn member<'j>(&self, of: &'j Json, name: &str) -> Result<&'j Json> {
        match of.object() {
            None => Err(self.error(of.at, format!("expected an object with {name:?}"))),
            Some(o) => o
                .get(name)
                .ok_or_else(|| self.error(of.at, format!("the object has no {name:?}"))),
        }
    }

    fn array<'j>(&self, of: &'j Json) -> Result<&'j [Json]> {
        match &of.value {
            Value::Array(items) => Ok(items),
            _ => Err(self.error(of.at, "expected an array")),
        }
    }

    fn string<'j>(&self, of: &'j Json) -> Result<&'j str> {
        of.string()
            .ok_or_else(|| self.error(of.at, "expected a string"))
    }

    fn json_term(&mut self, term: &Json) -> Result<Term> {
        let kind = self.member(term, "type")?;
        let value = self.member(term, "value")?;
        match self.string(kind)? {
            "uri" => self.iri(self.string(value)?, value.at),
            "bnode" => {
                let label = self.string(value)?;
                Ok(self.blank(label))
            }
            // (The second is from the format before SPARQL 1.1.)
            "literal" | "typed-literal" => {
                let optional = |name: &str| {
                    let member = term.object().and_then(|o| o.get(name));
                    member.map(|member| self.string(member)).transpose()
                };
                self.literal(
                    self.string(value)?,
                    optional("datatype")?,
                    optional("xml:lang")?,
                    optional("its:dir")?,
                    term.at,
                )
            }
            "triple" => {
                let subject = self.json_term(self.member(value, "subject")?)?;
                let predicate = self.json_term(self.member(value, "predicate")?)?;
                let object = self.json_term(self.member(value, "object")?)?;
                self.triple(subject, predicate, object, term.at)
            }
            other => {
                let message = format!(
                    "unknown type of term {other:?} (expected \"uri\", \"bnode\", \"literal\" or \
                     \"triple\")"
                );
                Err(self.error(kind.at, message))
            }
        }
    }

    // ----- XML -----

    fn xml(mut self) -> Result<QueryResult> {
        let mut xml = Xml(XmlParser::new(self.text)?);
        let XmlEvent::Start(root) = xml.0.next_event()? else {
            return Err(self.error(0, "expected the element <sparql>"));
        };
        self.named(&root, &["sparql"])?;
        let head = xml.child(root.offset, "<head>")?;
        self.named(&head, &["head"])?;
        let mut variable = None;
        while let Some(item) = xml.next()? {
            if self.named(&item, &["variable", "link"])? == "variable" {
                self.declare(self.needed(&item, "name")?, item.offset)?;
                variable.get_or_insert(item.offset);
            } else {
                self.needed(&item, "href")?;
            }
            xml.close()?;
        }
        let body = xml.child(root.offset, "<results> or <boolean>")?;
        let result = if self.named(&body, &["results", "boolean"])? == "boolean" {
            if let Some(at) = variable {
                return Err(self.error(at, NO_VARIABLES));
            }
            match trim(&xml.text()?) {
                "true" | "1" => QueryResult::Boolean(true),
                "false" | "0" => QueryResult::Boolean(false),
                other => {
                    let message = format!("<boolean> must hold true or false, not {other:?}");
                    return Err(self.error(body.offset, message));
                }
            }
        } else {
            while let Some(solution) = xml.next()? {
                self.named(&solution, &["result"])?;
                self.row()?;
                while let Some(binding) = xml.next()? {
                    self.named(&binding, &["binding"])?;
                    let value = xml.child(binding.offset, "a term")?;
                    let term = self.xml_term(&mut xml, &value)?;
                    self.bind(self.needed(&binding, "name")?, term, binding.offset)?;
                    xml.close()?;
                }
            }
            self.solutions()
        };
        xml.close()?;
        // What may stand behind the root element is checked too.
        while !matches!(xml.0.next_event()?, XmlEvent::Eof) {}
        Ok(result)
    }

    /// The name of an element, which must be one of these.
    fn named<'x>(&self, element: &'x XmlStart, names: &[&str]) -> Result<&'x str> {
        if element.namespace == RESULTS_NS && names.contains(&element.local.as_str()) {
            return Ok(&element.local);
        }
        let expected: Vec<String> = names.iter().map(|name| format!("<{name}>")).collect();
        let message = format!(
            "expected {} of the namespace {RESULTS_NS}, found <{}> of {:?}",
            expected.join(" or "),
            element.local,
            element.namespace
        );
        Err(self.error(element.offset, message))
    }

    fn needed<'x>(&self, element: &'x XmlStart, name: &str) -> Result<&'x str> {
        attribute(element, "", name).ok_or_else(|| {
            let message = format!("<{}> needs the attribute {name:?}", element.local);
            self.error(element.offset, message)
        })
    }

    /// The term of an element that has been opened, up to its end.
    fn xml_term(&mut self, xml: &mut Xml<'_>, element: &XmlStart) -> Result<Term> {
        let at = element.offset;
        match self.named(element, &["uri", "bnode", "literal", "triple"])? {
            "uri" => self.iri(trim(&xml.text()?), at),
            "bnode" => {
                let label = xml.text()?;
                Ok(self.blank(trim(&label)))
            }
            "literal" => self.literal(
                &xml.text()?,
                attribute(element, "", "datatype"),
                attribute(element, XML_NS, "lang"),
                attribute(element, ITS_NS, "dir"),
                at,
            ),
            _ => {
                let mut part = |name: &str| {
                    let part = xml.child(at, &format!("<{name}>"))?;
                    self.named(&part, &[name])?;
                    let value = xml.child(part.offset, "a term")?;
                    let term = self.xml_term(xml, &value)?;
                    xml.close()?;
                    Ok::<_, Error>(term)
                };
                let (subject, predicate, object) =
                    (part("subject")?, part("predicate")?, part("object")?);
                xml.close()?;
                self.triple(subject, predicate, object, at)
            }
        }
    }

    // ----- TSV -----

    fn tsv(mut self) -> Result<QueryResult> {
        let lx = Lexer::document(self.text);
        if lx.at_end() {
            return Err(self.error(0, "expected a line with the variables"));
        }
        let mut iris = Interner::default();
        let (mut at, mut header) = (lx.pos, true);
        // (The last line can be without a line break.)
        while at < self.text.len() {
            let rest = &self.text[at..];
            let line = rest.split_once('\n').map_or(rest, |(line, _)| line);
            let next = at + line.len() + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            if header {
                self.tsv_header(line, at)?;
                header = false;
            } else {
                self.row()?;
                self.tsv_row(line, at, &mut iris)?;
            }
            at = next;
        }
        Ok(self.solutions())
    }

    fn tsv_header(&mut self, line: &str, mut at: usize) -> Result<()> {
        if line.is_empty() {
            return Ok(());
        }
        for field in line.split('\t') {
            let Some(name) = field.strip_prefix(['?', '$']) else {
                return Err(self.error(at, format!("expected a variable like ?x, found {field:?}")));
            };
            self.declare(name, at)?;
            at += field.len() + 1;
        }
        Ok(())
    }

    fn tsv_row(&mut self, line: &str, mut at: usize, iris: &mut Interner) -> Result<()> {
        let columns = self.variables.len();
        // Without variables, a solution is an empty line, which is one empty field.
        let fields = line.bytes().filter(|&b| b == b'\t').count() + 1;
        if fields != columns.max(1) || (columns == 0 && !line.is_empty()) {
            let message = format!("a line with {fields} values for {columns} variables");
            return Err(self.error(at, message));
        }
        for (column, field) in line.split('\t').enumerate() {
            cancel::poll();
            let end = at + field.len();
            if !field.is_empty() {
                // A term ends where its field does, whatever stands behind that.
                let mut lx = Lexer::new(&self.text[..end]);
                lx.pos = at;
                let term = tsv_term(&mut lx, 0, iris).map_err(|e| self.whole(e))?;
                if lx.pos != end {
                    let message = format!("unexpected {} after the term", lx.found());
                    return Err(self.error(lx.pos, message));
                }
                let place = self.rows.last_mut().map(|row| &mut row[column]);
                *place.expect("the row of this line") = Some(term);
            }
            at = end + 1;
        }
        Ok(())
    }

    /// An error of a part of the document as one of the document.
    fn whole(&self, e: Error) -> Error {
        match e {
            Error::RdfSyntax {
                message, offset, ..
            } => self.error(offset, message),
            e => e,
        }
    }
}

fn attribute<'x>(element: &'x XmlStart, namespace: &str, local: &str) -> Option<&'x str> {
    let mut attributes = element.attrs.iter();
    let found = attributes.find(|a| a.namespace == namespace && a.local == local);
    found.map(|a| a.value.as_str())
}

/// `text` without the white space of XML around it. Other spaces of Unicode can be part of an IRI.
fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\r', '\n'])
}

/// The elements of a document, without the white space between them.
struct Xml<'a>(XmlParser<'a>);

impl Xml<'_> {
    /// The next element inside the current one, or none at its end.
    fn next(&mut self) -> Result<Option<XmlStart>> {
        loop {
            match self.0.next_event()? {
                XmlEvent::Start(element) => return Ok(Some(element)),
                XmlEvent::End { .. } | XmlEvent::Eof => return Ok(None),
                XmlEvent::Text { text, offset } => {
                    if !trim(&text).is_empty() {
                        return self.0.err(offset, "unexpected text between elements");
                    }
                }
            }
        }
    }

    /// The next element inside the one that starts at `parent`.
    fn child(&mut self, parent: usize, what: &str) -> Result<XmlStart> {
        match self.next()? {
            Some(element) => Ok(element),
            None => self
                .0
                .err(parent, format!("expected {what} in this element")),
        }
    }

    /// The end of the current element.
    fn close(&mut self) -> Result<()> {
        match self.next()? {
            None => Ok(()),
            Some(element) => {
                let message = format!("unexpected element <{}>", element.local);
                self.0.err(element.offset, message)
            }
        }
    }

    /// The text of the current element, up to its end.
    fn text(&mut self) -> Result<String> {
        let mut out = String::new();
        loop {
            match self.0.next_event()? {
                XmlEvent::Text { text, .. } => out.push_str(&text),
                XmlEvent::End { .. } | XmlEvent::Eof => return Ok(out),
                XmlEvent::Start(element) => {
                    let message = format!("unexpected element <{}> in text", element.local);
                    return self.0.err(element.offset, message);
                }
            }
        }
    }
}

/// A term in the syntax of Turtle, without what needs a prologue or stands for several triples.
fn tsv_term(lx: &mut Lexer<'_>, depth: usize, iris: &mut Interner) -> Result<Term> {
    let start = lx.pos;
    match lx.peek() {
        Some(b'"' | b'\'') => {
            let lexical = lx.string(true)?;
            let literal = if lx.starts_with("^^") {
                lx.pos += 2;
                let at = lx.pos;
                if lx.peek() != Some(b'<') {
                    return Err(lx.error(at, "expected a datatype IRI after '^^'"));
                }
                let raw = lx.iriref()?;
                let datatype = lx.absolute_iri(&raw, at, iris)?;
                Literal::typed(&lexical, &datatype)
            } else if lx.peek() == Some(b'@') {
                let (tag, direction) = lx.lang_dir()?;
                match direction {
                    Some(d) => Literal::dir_lang(&lexical, &tag, d),
                    None => Literal::lang(&lexical, &tag),
                }
            } else {
                Ok(Literal::string(&lexical))
            };
            literal
                .map(Term::Literal)
                .map_err(|e| lx.error(start, e.to_string()))
        }
        Some(b'<') if lx.starts_with("<<(") => {
            if depth >= MAX_NESTING {
                let message =
                    format!("triple terms are nested more than {MAX_NESTING} levels deep");
                return Err(lx.error(start, message));
            }
            lx.pos += 3;
            lx.skip_spaces();
            let subject = tsv_term(lx, depth + 1, iris)?;
            lx.skip_spaces();
            let at = lx.pos;
            let Term::Iri(predicate) = tsv_term(lx, depth + 1, iris)? else {
                return Err(lx.error(at, "the predicate of a triple term must be an IRI"));
            };
            lx.skip_spaces();
            let object = tsv_term(lx, depth + 1, iris)?;
            lx.skip_spaces();
            if !lx.starts_with(")>>") {
                let message = format!("expected ')>>', found {}", lx.found());
                return Err(lx.error(lx.pos, message));
            }
            lx.pos += 3;
            triple_at(lx, start, subject, predicate, object)
        }
        Some(b'+' | b'-' | b'.' | b'0'..=b'9' | b't' | b'f') => {
            let rest = &lx.text[start..];
            let word = rest.split([' ', ')']).next().unwrap_or(rest);
            let datatype = match word {
                "true" | "false" => xsd::BOOLEAN,
                _ => turtle_number(word)
                    .ok_or_else(|| lx.error(start, format!("{word:?} is no RDF term")))?,
            };
            lx.pos += word.len();
            let literal = Literal::typed(word, datatype);
            literal
                .map(Term::Literal)
                .map_err(|e| lx.error(start, e.to_string()))
        }
        _ => lx.nt_term_with(depth, iris),
    }
}

fn triple_at(lx: &Lexer<'_>, at: usize, s: Term, p: Iri, o: Term) -> Result<Term> {
    match Triple::new(s, p, o) {
        Ok(triple) => Ok(Term::from(triple)),
        Err(e) => Err(lx.error(at, e.to_string())),
    }
}
