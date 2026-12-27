//! The validation report as an RDF graph (`sh:ValidationReport`).

use std::collections::HashSet;
use std::sync::Arc;

use super::ValidationResult;
use super::path::Path;
use super::vocab::*;
use crate::error::Result;
use crate::rdf::mapping::mark_blanks;
use crate::rdf::{Dataset, Iri, Literal, Quad, RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term, xsd};

struct Writer {
    quads: Vec<Quad>,
    used: HashSet<Arc<str>>,
    next: usize,
}

impl Writer {
    fn blank(&mut self, prefix: &str) -> Term {
        loop {
            self.next += 1;
            let label = format!("{prefix}{}", self.next);
            if !self.used.contains(&*label) {
                return Term::blank(&label).expect("a valid label");
            }
        }
    }

    fn add(&mut self, s: &Term, p: &str, o: Term) {
        self.quads.push(
            Quad::new(s.clone(), Iri::new(p).expect("an IRI"), o, None).expect("a valid quad"),
        );
    }

    fn path(&mut self, path: &Path) -> Term {
        let unary = |w: &mut Writer, p: &str, inner: &Path| {
            let b = w.blank("p");
            let t = w.path(inner);
            w.add(&b, p, t);
            b
        };
        match path {
            Path::Predicate(p) => Term::iri(p).expect("a predicate IRI"),
            Path::Inverse(inner) => unary(self, INVERSE_PATH, inner),
            Path::ZeroOrMore(inner) => unary(self, ZERO_OR_MORE_PATH, inner),
            Path::OneOrMore(inner) => unary(self, ONE_OR_MORE_PATH, inner),
            Path::ZeroOrOne(inner) => unary(self, ZERO_OR_ONE_PATH, inner),
            Path::Sequence(items) => self.list(items),
            Path::Alternative(items) => {
                let b = self.blank("p");
                let list = self.list(items);
                self.add(&b, ALTERNATIVE_PATH, list);
                b
            }
        }
    }

    fn list(&mut self, items: &[Path]) -> Term {
        let nil = Term::iri(RDF_NIL).expect("rdf:nil");
        let nodes: Vec<Term> = items.iter().map(|_| self.blank("l")).collect();
        for (i, item) in items.iter().enumerate() {
            let t = self.path(item);
            self.add(&nodes[i], RDF_FIRST, t);
            let rest = nodes.get(i + 1).cloned().unwrap_or_else(|| nil.clone());
            self.add(&nodes[i], RDF_REST, rest);
        }
        nodes.into_iter().next().unwrap_or(nil)
    }
}

fn term(id: &str) -> Result<Term> {
    Term::from_node_id(id)
}

/// The quads of the report graph: `_:report a sh:ValidationReport ; sh:conforms ... ;
/// sh:result ...`, one blank node per result with its path structure, in the order of
/// `results`. Generated blank node labels avoid the labels the results use, also inside triple
/// terms.
pub(crate) fn quads(conforms: bool, results: &[ValidationResult]) -> Result<Vec<Quad>> {
    let mut used = HashSet::new();
    for r in results {
        crate::cancel::poll_by(4);
        let nodes = [
            Some(&r.focus_node),
            r.value.as_ref(),
            Some(&r.source_shape),
            r.source_constraint.as_ref(),
        ];
        for id in nodes.into_iter().flatten() {
            mark_blanks(&term(id)?, &mut used);
        }
    }
    let mut w = Writer {
        quads: Vec::new(),
        used,
        next: 0,
    };
    let report = w.blank("report");
    w.add(&report, RDF_TYPE, Term::iri(VALIDATION_REPORT)?);
    let value = if conforms { "true" } else { "false" };
    w.add(
        &report,
        CONFORMS,
        Term::Literal(Literal::typed(value, xsd::BOOLEAN)?),
    );
    for r in results {
        crate::cancel::poll_by(16);
        let node = w.blank("result");
        w.add(&report, RESULT, node.clone());
        w.add(&node, RDF_TYPE, Term::iri(VALIDATION_RESULT)?);
        w.add(&node, FOCUS_NODE, term(&r.focus_node)?);
        if let Some(path) = &r.path {
            let t = w.path(path);
            w.add(&node, RESULT_PATH, t);
        }
        if let Some(v) = &r.value {
            w.add(&node, VALUE, term(v)?);
        }
        w.add(&node, SOURCE_SHAPE, term(&r.source_shape)?);
        if let Some(c) = &r.source_constraint {
            w.add(&node, SOURCE_CONSTRAINT, term(c)?);
        }
        w.add(&node, SOURCE_CONSTRAINT_COMPONENT, term(&r.component)?);
        w.add(&node, RESULT_SEVERITY, term(&r.severity)?);
        for m in r.messages.iter() {
            w.add(&node, RESULT_MESSAGE, term(m)?);
        }
    }
    Ok(w.quads)
}

/// The report graph as a dataset.
pub(crate) fn dataset(conforms: bool, results: &[ValidationResult]) -> Result<Dataset> {
    Ok(Dataset::from_quads(quads(conforms, results)?))
}
