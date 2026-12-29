//! Indexes the triples of the shapes graph and orders its blank nodes.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::cancel;
use crate::error::Result;
use crate::graph::{Graph, Snapshot};
use crate::rdf::dataset::{quad_has_blank, stable_labels};
use crate::rdf::{Iri, Quad, RDF_TYPE, Term};
use crate::shacl::SH;
use crate::shacl::vocab::RDFS_SUB_CLASS_OF;

/// Pairs of node IDs by node ID: `(predicate, object)` by subject, `(predicate, subject)` by
/// object, `(subject, object)` by predicate.
type Pairs = HashMap<Arc<str>, Vec<(Arc<str>, Arc<str>)>>;

/// The triples of the shapes graph, indexed both ways. Terms come in the order of their node IDs, and the
/// blank nodes of shapes in the order of `stable`, so that no order depends on how they are called.
#[derive(Default)]
pub(crate) struct Triples {
    pub(crate) name: Arc<str>,
    out: Pairs,
    inc: Pairs,
    by_predicate: Pairs,
    /// Labels for the blank nodes of shapes that follow from what the graph says about them.
    stable: HashMap<Arc<str>, Arc<str>>,
}

impl Triples {
    pub(crate) fn new(
        triples: impl IntoIterator<Item = (Arc<str>, Arc<str>, Arc<str>)>,
        graphs: &crate::rdf::Graphs,
    ) -> Self {
        let mut names = graphs.iter();
        let name = match (names.next(), names.next()) {
            (Some(Some(iri)), None) if !iri.starts_with("_:") => Arc::from(iri),
            _ => Arc::from("urn:chronograph:shapes"),
        };
        let mut t = Triples {
            name,
            ..Triples::default()
        };
        for (s, p, o) in triples {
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
        for v in t.lists() {
            v.sort();
            v.dedup();
        }
        let stable = t.stable_labels();
        if !stable.is_empty() {
            for v in t.lists() {
                v.sort_by(|(a, b), (c, d)| {
                    place(a, &stable)
                        .cmp(&place(c, &stable))
                        .then_with(|| place(b, &stable).cmp(&place(d, &stable)))
                });
            }
            t.stable = stable;
        }
        t
    }

    fn lists(&mut self) -> impl Iterator<Item = &mut Vec<(Arc<str>, Arc<str>)>> {
        let both = self.out.values_mut().chain(self.inc.values_mut());
        both.chain(self.by_predicate.values_mut())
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
    /// [`stable_labels`] gives them to a document. None if they are too much alike to be told apart in a
    /// reasonable time.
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
        cancel::sort(&mut quads);
        stable_labels(&quads.iter().collect::<Vec<_>>(), None).unwrap_or_default()
    }

    /// These terms in order.
    pub(super) fn sorted(&self, terms: BTreeSet<Arc<str>>) -> Vec<Arc<str>> {
        let mut out: Vec<Arc<str>> = terms.into_iter().collect();
        out.sort_by(|a, b| place(a, &self.stable).cmp(&place(b, &self.stable)));
        out
    }

    /// The triples with subject `s` as `(predicate, object)`, sorted.
    pub(crate) fn triples_of(&self, s: &str) -> &[(Arc<str>, Arc<str>)] {
        self.out.get(s).map_or(&[], Vec::as_slice)
    }

    /// The objects of `(s, p, ?)`, sorted.
    pub(crate) fn objects(&self, s: &str, p: &str) -> Vec<Arc<str>> {
        self.triples_of(s)
            .iter()
            .filter(|(q, _)| &**q == p)
            .map(|(_, o)| o.clone())
            .collect()
    }

    /// The subjects of `(?, p, o)`, sorted.
    pub(crate) fn subjects(&self, p: &str, o: &str) -> Vec<Arc<str>> {
        self.inc.get(o).map_or_else(Vec::new, |v| {
            v.iter()
                .filter(|(q, _)| &**q == p)
                .map(|(_, s)| s.clone())
                .collect()
        })
    }

    /// Every `(s, o)` with predicate `p`, sorted.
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

/// Where a term is in the order of [`Triples`].
fn place<'a>(
    id: &'a str,
    stable: &'a HashMap<Arc<str>, Arc<str>>,
) -> (&'a str, Option<&'a Arc<str>>, &'a str) {
    match id.strip_prefix("_:") {
        Some(label) => ("_:", stable.get(label), label),
        None => (id, None, ""),
    }
}
