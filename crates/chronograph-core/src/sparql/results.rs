//! Query results: solutions as typed rows of RDF terms, booleans and graphs, and the SPARQL 1.1
//! Query Results JSON Format (the other formats are in `formats`).

use std::collections::HashSet;

use super::parser::check_variable_name;
use crate::cancel;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rdf::{self, Dataset, Iri, Literal, Quad, Term, Triple};

/// The solutions of a `SELECT` query: the projected variables (without `?`) and one row per
/// solution, with `None` for an unbound variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Solutions {
    pub(crate) variables: Vec<String>,
    pub(crate) rows: Vec<Vec<Option<Term>>>,
}

impl Solutions {
    /// Solutions from elsewhere, for example to write them in a results format. `InvalidArgument` for a
    /// name that no variable can have or that comes twice, and for a row that does not have one value for
    /// each variable.
    pub fn new(variables: Vec<String>, rows: Vec<Vec<Option<Term>>>) -> Result<Solutions> {
        let mut names = HashSet::new();
        for v in &variables {
            check_variable_name(v)?;
            if !names.insert(v) {
                return Err(Error::InvalidArgument(format!(
                    "the variable ?{v} is there twice"
                )));
            }
        }
        if let Some(row) = rows.iter().find(|row| row.len() != variables.len()) {
            return Err(Error::InvalidArgument(format!(
                "a row has {} values for {} variables",
                row.len(),
                variables.len()
            )));
        }
        Ok(Solutions { variables, rows })
    }

    /// The variables, in the order of the `SELECT` clause.
    pub fn variables(&self) -> &[String] {
        &self.variables
    }

    /// The rows, in the order of the solutions.
    pub fn rows(&self) -> &[Vec<Option<Term>>] {
        &self.rows
    }

    /// Number of solutions.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether there is no solution.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The value of `variable` in solution `row` (`None` if unbound or not projected).
    pub fn get(&self, row: usize, variable: &str) -> Option<&Term> {
        let col = self.variables.iter().position(|v| v == variable)?;
        self.rows.get(row)?.get(col)?.as_ref()
    }

    /// The solutions in the SPARQL 1.1 Query Results JSON Format.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"head\":{\"vars\":[");
        for (i, v) in self.variables.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_string(&mut out, v);
        }
        out.push_str("]},\"results\":{\"bindings\":[");
        for (i, row) in self.rows.iter().enumerate() {
            cancel::poll();
            if i > 0 {
                out.push(',');
            }
            out.push('{');
            let mut first = true;
            for (v, t) in self.variables.iter().zip(row) {
                let Some(t) = t else { continue };
                if !first {
                    out.push(',');
                }
                first = false;
                json_string(&mut out, v);
                out.push(':');
                json_term(&mut out, t);
            }
            out.push('}');
        }
        out.push_str("]}}");
        out
    }
}

/// An asserted triple in a result graph. Unlike a triple term, the assertion itself
/// adds no nesting level. Use `Term::try_from` to check that it fits as a term.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Assertion(pub(super) Term, pub(super) Iri, pub(super) Term);

impl Assertion {
    /// The subject (an IRI or a blank node).
    pub fn subject(&self) -> &Term {
        &self.0
    }

    /// The predicate.
    pub fn predicate(&self) -> &Iri {
        &self.1
    }

    /// The object.
    pub fn object(&self) -> &Term {
        &self.2
    }
}

impl TryFrom<Assertion> for Term {
    type Error = Error;

    fn try_from(Assertion(s, p, o): Assertion) -> Result<Self> {
        Triple::new(s, p, o).map(Term::from)
    }
}

/// The result of a query: solutions (`SELECT`), a boolean (`ASK`) or triples (`CONSTRUCT`,
/// `DESCRIBE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryResult {
    /// The solutions of a `SELECT` query.
    Solutions(Solutions),
    /// The answer of an `ASK` query.
    Boolean(bool),
    /// The triples of a `CONSTRUCT` or `DESCRIBE` query, without duplicates, in the order they
    /// were first produced.
    Graph(Vec<Assertion>),
}

impl QueryResult {
    /// The result in the SPARQL 1.1 Query Results JSON Format (`SELECT` and `ASK`);
    /// `InvalidArgument` for a graph, which has an RDF syntax instead (see
    /// [`QueryResult::to_snapshot`]).
    pub fn to_json(&self) -> Result<String> {
        match self {
            QueryResult::Solutions(s) => Ok(s.to_json()),
            QueryResult::Boolean(b) => Ok(format!("{{\"head\":{{}},\"boolean\":{b}}}")),
            QueryResult::Graph(_) => Err(not_a_result_set()),
        }
    }

    /// The solutions of a `SELECT` query.
    pub fn solutions(&self) -> Option<&Solutions> {
        match self {
            QueryResult::Solutions(s) => Some(s),
            _ => None,
        }
    }

    /// The answer of an `ASK` query.
    pub fn boolean(&self) -> Option<bool> {
        match self {
            QueryResult::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The triples of a `CONSTRUCT` or `DESCRIBE` query.
    pub fn triples(&self) -> Option<&[Assertion]> {
        match self {
            QueryResult::Graph(t) => Some(t),
            _ => None,
        }
    }

    /// The dataset of a `CONSTRUCT` or `DESCRIBE` result (its default graph).
    pub fn to_dataset(&self) -> Result<Dataset> {
        let QueryResult::Graph(triples) = self else {
            return Err(Error::InvalidArgument(
                "only CONSTRUCT and DESCRIBE results are graphs".into(),
            ));
        };
        let triples = triples.iter().inspect(|_| cancel::poll());
        Ok(Dataset::from_quads(triples.map(|t| Quad {
            subject: t.subject().clone(),
            predicate: t.predicate().clone(),
            object: t.object().clone(),
            graph: None,
        })))
    }

    /// A `CONSTRUCT` or `DESCRIBE` result as the root snapshot of a new lineage, under the
    /// RDF mapping (stable blank node labels, annotations folded).
    pub fn to_snapshot(&self, message: &str) -> Result<Snapshot> {
        rdf::from_dataset(&self.to_dataset()?, None, message)
    }
}

/// Why a graph has no results format.
pub(super) fn not_a_result_set() -> Error {
    Error::InvalidArgument(
        "CONSTRUCT and DESCRIBE results are graphs, not result sets: write them with \
         rdf::write or make a snapshot with to_snapshot"
            .into(),
    )
}

pub(crate) fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_literal(out: &mut String, l: &Literal) {
    out.push_str("{\"type\":\"literal\",\"value\":");
    json_string(out, l.lexical());
    if let Some(lang) = l.language() {
        out.push_str(",\"xml:lang\":");
        json_string(out, lang);
        if let Some(d) = l.direction() {
            out.push_str(",\"its:dir\":");
            json_string(out, d.as_str());
        }
    } else if l.datatype() != rdf::xsd::STRING {
        out.push_str(",\"datatype\":");
        json_string(out, l.datatype());
    }
    out.push('}');
}

/// A term as an RDF term object of the JSON results format (triple terms as in SPARQL 1.2:
/// `{"type": "triple", "value": {"subject", "predicate", "object"}}`).
pub(crate) fn json_term(out: &mut String, t: &Term) {
    match t {
        Term::Iri(i) => {
            out.push_str("{\"type\":\"uri\",\"value\":");
            json_string(out, i.as_str());
            out.push('}');
        }
        Term::BlankNode(b) => {
            out.push_str("{\"type\":\"bnode\",\"value\":");
            json_string(out, b.label());
            out.push('}');
        }
        Term::Literal(l) => json_literal(out, l),
        Term::Triple(tr) => {
            out.push_str("{\"type\":\"triple\",\"value\":{\"subject\":");
            json_term(out, tr.subject());
            out.push_str(",\"predicate\":");
            json_term(out, &Term::Iri(tr.predicate().clone()));
            out.push_str(",\"object\":");
            json_term(out, tr.object());
            out.push_str("}}");
        }
    }
}
