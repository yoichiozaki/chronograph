//! The validation report as an RDF graph (`sh:ValidationReport`).

use std::collections::HashMap;
use std::sync::Arc;

use super::ValidationResult;
use super::explain::Details;
use super::path::Path;
use super::sparql::MARK;
use super::vocab::*;
use crate::error::Result;
use crate::rdf::blank::{Labels, add_labels};
use crate::rdf::dataset::{labels_apart, relabel_id};
use crate::rdf::{Dataset, Iri, Literal, Quad, RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term, xsd};
use crate::sparql::store::with_labels;

struct Writer {
    quads: Vec<Quad>,
    used: Labels,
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

    fn path(&mut self, path: &Path) -> Result<Term> {
        let unary = |w: &mut Writer, p: &str, inner: &Path| {
            let b = w.blank("p");
            let t = w.path(inner)?;
            w.add(&b, p, t);
            Ok(b)
        };
        match path {
            Path::Predicate(p) => Term::iri(p),
            Path::Inverse(inner) => unary(self, INVERSE_PATH, inner),
            Path::ZeroOrMore(inner) => unary(self, ZERO_OR_MORE_PATH, inner),
            Path::OneOrMore(inner) => unary(self, ONE_OR_MORE_PATH, inner),
            Path::ZeroOrOne(inner) => unary(self, ZERO_OR_ONE_PATH, inner),
            Path::Sequence(items) => self.list(items),
            Path::Alternative(items) => {
                let b = self.blank("p");
                let list = self.list(items)?;
                self.add(&b, ALTERNATIVE_PATH, list);
                Ok(b)
            }
        }
    }

    fn list(&mut self, items: &[Path]) -> Result<Term> {
        let nil = Term::iri(RDF_NIL).expect("rdf:nil");
        let nodes: Vec<Term> = items.iter().map(|_| self.blank("l")).collect();
        for (i, item) in items.iter().enumerate() {
            let t = self.path(item)?;
            self.add(&nodes[i], RDF_FIRST, t);
            let rest = nodes.get(i + 1).cloned().unwrap_or_else(|| nil.clone());
            self.add(&nodes[i], RDF_REST, rest);
        }
        Ok(nodes.into_iter().next().unwrap_or(nil))
    }

    /// Describes `r` as `node`. `new` has other labels for blank nodes of the shapes graph.
    fn result(
        &mut self,
        node: &Term,
        r: &ValidationResult,
        new: &HashMap<Arc<str>, Arc<str>>,
    ) -> Result<()> {
        crate::cancel::poll_by(16);
        let of_shapes = |id: &str| match relabel_id(id, new) {
            Some(id) => term(&id),
            None => term(id),
        };
        let mut unmarked = |label: &str| {
            let own = label.strip_prefix(MARK)?;
            Some(new.get(own).map_or(own, |label| label).to_string())
        };
        self.add(node, RDF_TYPE, Term::iri(VALIDATION_RESULT)?);
        self.add(node, FOCUS_NODE, term(&r.focus_node)?);
        if let Some(path) = &r.path {
            let t = self.path(path)?;
            self.add(node, RESULT_PATH, t);
        }
        let marked = r.marked.as_ref();
        let own = marked.and_then(|v| with_labels(v, &mut unmarked));
        if let Some(v) = own.as_deref().or(r.value.as_deref()) {
            self.add(node, VALUE, term(v)?);
        }
        self.add(node, SOURCE_SHAPE, of_shapes(&r.source_shape)?);
        if let Some(c) = &r.source_constraint {
            self.add(node, SOURCE_CONSTRAINT, of_shapes(c)?);
        }
        self.add(node, SOURCE_CONSTRAINT_COMPONENT, term(&r.component)?);
        self.add(node, RESULT_SEVERITY, term(&r.severity)?);
        for m in r.messages.iter() {
            self.add(node, RESULT_MESSAGE, term(m)?);
        }
        Ok(())
    }
}

fn term(id: &str) -> Result<Term> {
    Term::from_node_id(id)
}

/// The labels of the blank nodes in the results: those of the data and those of the shapes graph.
fn labels<'r>(results: impl IntoIterator<Item = &'r ValidationResult>) -> [Labels; 2] {
    let [mut data, mut shapes] = [Labels::new(), Labels::new()];
    for r in results {
        crate::cancel::poll_by(4);
        add_labels(&r.focus_node, &mut data);
        add_labels(&r.source_shape, &mut shapes);
        if let Some(c) = &r.source_constraint {
            add_labels(c, &mut shapes);
        }
        match (&r.marked, &r.value) {
            (Some(v), _) => {
                with_labels(v, &mut |label| {
                    match label.strip_prefix(MARK) {
                        Some(own) => shapes.insert(own.into()),
                        None => data.insert(label.into()),
                    };
                    None
                });
            }
            (None, Some(v)) => add_labels(v, &mut data),
            (None, None) => {}
        }
    }
    [data, shapes]
}

/// The labels that blank nodes of the data and of the shapes graph have in the results.
pub(crate) fn in_both<'r>(results: impl IntoIterator<Item = &'r ValidationResult>) -> Labels {
    let [data, shapes] = labels(results);
    data.intersection(&shapes).cloned().collect()
}

/// The quads of the report graph: `_:report a sh:ValidationReport ; sh:conforms ... ;
/// sh:result ...`, one blank node per result with its path structure, in the order of
/// `results`. The blank nodes of the shapes graph with the labels `apart` get other ones, because
/// the data has these for blank nodes of its own. Generated labels avoid those that the results use,
/// also inside triple terms.
///
/// The results of `details` follow, each with one blank node, to which `sh:detail` leads from those that
/// it explains.
pub(crate) fn quads(
    conforms: bool,
    results: &[ValidationResult],
    apart: &Labels,
    details: Option<&Details>,
) -> Result<Vec<Quad>> {
    let inside = details.map_or(&[][..], |d| &d.results);
    let [mut used, shapes] = labels(results.iter().chain(inside));
    used.extend(shapes.iter().cloned());
    let new = labels_apart(apart, &used);
    used.extend(new.values().cloned());
    let mut w = Writer {
        quads: Vec::new(),
        used,
        next: 0,
    };
    let report = w.blank("report");
    w.add(&report, RDF_TYPE, Term::iri(VALIDATION_REPORT)?);
    let value = if conforms { "true" } else { "false" };
    // Shapes that are compiled have been checked.
    for (p, value) in [(CONFORMS, value), (SHAPES_GRAPH_WELL_FORMED, "true")] {
        let value = Literal::typed(value, xsd::BOOLEAN)?;
        w.add(&report, p, Term::Literal(value));
    }
    let mut nodes = Vec::with_capacity(results.len());
    for r in results {
        let node = w.blank("result");
        w.add(&report, RESULT, node.clone());
        w.result(&node, r, &new)?;
        nodes.push(node);
    }
    let Some(d) = details else {
        return Ok(w.quads);
    };
    let mut reasons = Vec::with_capacity(inside.len());
    for r in inside {
        let node = w.blank("detail");
        w.result(&node, r, &new)?;
        reasons.push(node);
    }
    let of_results = nodes.iter().zip(&d.of_results);
    for (node, of) in of_results.chain(reasons.iter().zip(&d.of_details)) {
        for &reason in of {
            w.add(node, DETAIL, reasons[reason].clone());
        }
    }
    Ok(w.quads)
}

/// The report graph as a dataset.
pub(crate) fn dataset(
    conforms: bool,
    results: &[ValidationResult],
    apart: &Labels,
    details: Option<&Details>,
) -> Result<Dataset> {
    let quads = quads(conforms, results, apart, details)?;
    Ok(Dataset::from_quads(quads))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::error::Error;

    /// No validation gives such a result, because an edge without a predicate is no triple.
    #[test]
    fn focus_nodes_are_stored_under_their_fnv_1a_hash() {
        let key = super::super::key;
        assert_eq!(key(7, "foobar"), [7, 0x8594_4171, 0xf739_67e8]);
        assert_eq!(key(0, ""), [0, 0xcbf2_9ce4, 0x8422_2325]);
    }

    #[test]
    fn a_path_that_no_graph_can_have_is_an_error() {
        let report = |predicate: &str| {
            let steps =
                ["urn:p", predicate].map(|p| Path::Inverse(Path::Predicate(p.into()).into()));
            let result = ValidationResult {
                focus_node: "urn:a".into(),
                path: Some(Arc::new(Path::Sequence(steps.into()))),
                value: None,
                marked: None,
                source_shape: "_:s".into(),
                component: CLOSED_COMPONENT.into(),
                source_constraint: None,
                severity: VIOLATION.into(),
                messages: Arc::new([]),
            };
            quads(false, &[result], &Labels::new(), None)
        };
        assert!(report("urn:q").is_ok());
        let refused = report("knows");
        assert!(matches!(&refused, Err(Error::InvalidArgument(why)) if why.contains("\"knows\"")));
    }
}
