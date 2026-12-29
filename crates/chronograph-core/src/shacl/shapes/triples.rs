//! Indexes the triples of the shapes graph and orders its blank nodes.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::cancel;
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::once::Once;
use crate::rdf::dataset::{is_content_label, quad_has_blank, stable_labels};
use crate::rdf::{Iri, Quad, RDF_TYPE, Term};
use crate::shacl::SH;
use crate::shacl::vocab::RDFS_SUB_CLASS_OF;

/// Pairs of node IDs by node ID: `(predicate, object)` by subject, `(predicate, subject)` by
/// object, `(subject, object)` by predicate.
type Pairs = HashMap<Arc<str>, Vec<(Arc<str>, Arc<str>)>>;

/// The triples of the shapes graph, indexed both ways and sorted by node IDs. Where an order decides about
/// something, terms come in that of [`Triples::compare`], which does not depend on how the blank nodes of
/// shapes are called.
#[derive(Default)]
pub(crate) struct Triples {
    pub(crate) name: Arc<str>,
    out: Pairs,
    inc: Pairs,
    by_predicate: Pairs,
    /// Labels for the blank nodes of shapes that follow from what the graph says about them, computed
    /// when two of them are compared.
    stable: Once<HashMap<Arc<str>, Arc<str>>>,
}

impl Triples {
    pub(crate) fn new(triples: Vec<[Arc<str>; 3]>, name: Arc<str>) -> Self {
        let mut t = Triples {
            name,
            ..Triples::default()
        };
        for [s, p, o] in triples {
            t.out
                .entry(s.clone())
                .or_default()
                .push((p.clone(), o.clone()));
            t.inc
                .entry(o.clone())
                .or_default()
                .push((p.clone(), s.clone()));
            t.by_predicate.entry(p).or_default().push((s, o));
        }
        let both = t.out.values_mut().chain(t.inc.values_mut());
        for v in both.chain(t.by_predicate.values_mut()) {
            v.sort();
            v.dedup();
        }
        t
    }

    pub(super) fn for_queries(&self, shapes: &[super::Shape]) -> Option<super::GraphTriples> {
        if !shapes
            .iter()
            .flat_map(|s| &s.constraints)
            .any(|c| matches!(c, super::Constraint::Sparql(c) if c.reads_shapes()))
        {
            return None;
        }
        let mut triples: Vec<_> = self
            .out
            .iter()
            .flat_map(|(s, pairs)| {
                pairs
                    .iter()
                    .map(move |(p, o)| [s.clone(), p.clone(), o.clone()])
            })
            .collect();
        triples.sort_unstable();
        Some(super::GraphTriples {
            name: self.name.clone(),
            triples: triples.into(),
        })
    }

    /// Stable labels for the blank nodes that the shapes lead to (those of other data can be many), as
    /// [`stable_labels`] gives them to a document. None if they have such labels, as in a snapshot of a
    /// document, or if they are too much alike to be told apart in a reasonable time.
    fn stable_labels(&self) -> HashMap<Arc<str>, Arc<str>> {
        let of_shapes =
            |triples: &&Vec<(Arc<str>, _)>| triples.iter().any(|(p, _)| p.starts_with(SH));
        let described = self.out.iter().filter(|(_, triples)| of_shapes(triples));
        let mut queue: Vec<&Arc<str>> = described.map(|(s, _)| s).collect();
        let mut seen: HashSet<&Arc<str>> = HashSet::new();
        let mut quads: Vec<Quad> = Vec::new();
        while let Some(s) = queue.pop() {
            if !seen.insert(s) {
                continue;
            }
            for (p, o) in self.triples_of(s) {
                cancel::poll();
                if o.starts_with("_:") {
                    queue.push(o);
                }
                let terms = (Term::from_node_id(s), Iri::new(p), Term::from_node_id(o));
                if let (Ok(s), Ok(p), Ok(o)) = terms
                    && let Ok(quad) = Quad::new(s, p, o, None)
                    && quad_has_blank(&quad)
                {
                    quads.push(quad);
                }
            }
        }
        let mut labels = seen.iter().filter_map(|s| s.strip_prefix("_:"));
        if labels.all(is_content_label) {
            return HashMap::new();
        }
        cancel::sort(&mut quads);
        stable_labels(&quads.iter().collect::<Vec<_>>(), None).unwrap_or_default()
    }

    /// The order of two terms: that of their node IDs, except for two blank nodes.
    pub(super) fn compare(&self, a: &Arc<str>, b: &Arc<str>) -> Ordering {
        match (a.strip_prefix("_:"), b.strip_prefix("_:")) {
            (Some(one), Some(other)) if one != other => {
                let stable = self.stable.get_or_init(|| self.stable_labels());
                (stable.get(one), one).cmp(&(stable.get(other), other))
            }
            _ => a.cmp(b),
        }
    }

    /// These terms in order.
    pub(super) fn sorted(&self, terms: impl IntoIterator<Item = Arc<str>>) -> Vec<Arc<str>> {
        let mut out: Vec<Arc<str>> = terms.into_iter().collect();
        out.sort_by(|a, b| self.compare(a, b));
        out
    }

    /// The triples with subject `s` as `(predicate, object)`, sorted by node IDs.
    pub(crate) fn triples_of(&self, s: &str) -> &[(Arc<str>, Arc<str>)] {
        self.out.get(s).map_or(&[], Vec::as_slice)
    }

    /// The objects of `(s, p, ?)`, in order.
    pub(crate) fn objects(&self, s: &str, p: &str) -> Vec<Arc<str>> {
        let found = self.triples_of(s).iter().filter(|(q, _)| &**q == p);
        self.sorted(found.map(|(_, o)| o.clone()))
    }

    /// The subjects of `(?, p, o)`, sorted by node IDs.
    pub(crate) fn subjects(&self, p: &str, o: &str) -> Vec<Arc<str>> {
        self.inc.get(o).map_or_else(Vec::new, |v| {
            v.iter()
                .filter(|(q, _)| &**q == p)
                .map(|(_, s)| s.clone())
                .collect()
        })
    }

    /// Every `(s, o)` with predicate `p`, sorted by node IDs.
    pub(crate) fn with_predicate(&self, p: &str) -> &[(Arc<str>, Arc<str>)] {
        self.by_predicate.get(p).map_or(&[], Vec::as_slice)
    }

    /// The triples as a graph of their own.
    pub(super) fn snapshot(&self) -> Result<Snapshot> {
        let mut g = Graph::new_multi(true);
        let none = std::iter::empty::<(&str, crate::Value)>;
        for (s, triples) in &self.out {
            for (p, o) in triples {
                for node in [s, o] {
                    if !g.has_node(node) {
                        g.add_node(node)?;
                    }
                }
                g.add_parallel_edge(s, o, Some(p), 1, none())?;
            }
        }
        Ok(g.commit(""))
    }

    /// The SHACL instances of `class` (`rdf:type/rdfs:subClassOf*`).
    pub(crate) fn instances(&self, class: &str) -> BTreeSet<Arc<str>> {
        let mut classes: HashSet<Arc<str>> = HashSet::new();
        let mut queue: VecDeque<Arc<str>> = VecDeque::from([Arc::from(class)]);
        while let Some(c) = queue.pop_front() {
            if classes.insert(c.clone()) {
                queue.extend(self.subjects(RDFS_SUB_CLASS_OF, &c));
            }
        }
        classes
            .iter()
            .flat_map(|c| self.subjects(RDF_TYPE, c))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdf::{Format, Graphs, ParseOptions, load_into};
    use crate::shacl::ShapesGraph;
    use crate::shacl::shapes::compile;

    #[test]
    fn blank_nodes_are_labelled_when_two_of_them_are_compared() {
        let labelled = |graph: &ShapesGraph| {
            let triples = graph.join().unwrap().triples;
            compile(&triples).unwrap();
            triples.stable.get().map(|labels| labels.len())
        };
        let parse = |ttl: &str| {
            let ttl = format!("PREFIX sh: <{SH}> PREFIX : <urn:> {ttl}");
            let document = ShapesGraph::parse(&ttl, Format::Turtle, None).unwrap();
            let mut g = Graph::new_multi(true);
            load_into(&mut g, &ttl, Format::Turtle, &ParseOptions::default()).unwrap();
            let snapshot = ShapesGraph::from_snapshot(&g.commit(""), &Graphs::default()).unwrap();
            [document, snapshot]
        };
        let members = "[ sh:class :C ; sh:nodeKind sh:IRI ] ".repeat(40);
        for graph in parse(&format!(":S sh:targetNode :a ; sh:or ( {members} ) .")) {
            assert_eq!(labelled(&graph), None);
        }
        // Two values of one property have an order: a document says nothing about it, but a snapshot has
        // got its labels from the content.
        let two = ":S sh:targetNode :a ; sh:not [ sh:class :C ] , [ sh:class :D ] .";
        assert_eq!(parse(two).each_ref().map(labelled), [Some(2), Some(0)]);
    }
}
