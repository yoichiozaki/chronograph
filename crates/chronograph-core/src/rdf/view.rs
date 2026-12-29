//! Triple-level read access to a snapshot that holds RDF.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use super::check::check_edge;
use super::mapping::{edge_key, require_rdf_graph, split_key};
use super::term::Term;
use crate::attrs::{Attrs, empty_attrs};
use crate::cancel;
use crate::error::Result;
use crate::graph::Snapshot;
use crate::multi::decode_record;
use crate::once::Once;
use crate::symbols::Handle;

/// One quad of a snapshot that holds RDF: node IDs of the subject and the object, the
/// predicate, the graph name's node ID (`None` for the default graph) and the annotation
/// attributes of the triple. Cloning is cheap (shared strings).
///
/// A snapshot can hold parallel edges that are no triples, and a view gives them like the others;
/// [`RdfQuad::check`] tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RdfQuad {
    subject: Arc<str>,
    object: Arc<str>,
    key: Arc<str>,
    attrs: Arc<Attrs>,
}

impl RdfQuad {
    /// The subject's node ID.
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// The predicate IRI.
    pub fn predicate(&self) -> &str {
        split_key(&self.key).0
    }

    /// The object's node ID.
    pub fn object(&self) -> &str {
        &self.object
    }

    /// The node ID of the graph name, `None` for the default graph.
    pub fn graph(&self) -> Option<&str> {
        split_key(&self.key).1
    }

    /// The key of the parallel edge that stores this quad.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The annotation attributes (empty if the triple has none).
    pub fn annotations(&self) -> &Arc<Attrs> {
        &self.attrs
    }

    /// `InvalidArgument` with the reason unless the parallel edge is a quad of RDF: its key is a
    /// predicate IRI, alone or with a space and the name of a graph, its subject an IRI or a blank
    /// node, and its object a term.
    pub fn check(&self) -> Result<()> {
        check_edge(&self.subject, &self.object, &self.key)
    }

    /// The subject, the predicate and the object as terms (the node IDs decoded).
    pub fn terms(&self) -> Result<(Term, Term, Term)> {
        Ok((
            Term::from_node_id(&self.subject)?,
            Term::from_node_id(self.predicate())?,
            Term::from_node_id(&self.object)?,
        ))
    }
}

/// Triple access to a snapshot that holds RDF (a directed multigraph, see [`super::parse`]):
/// every quad, the quads of a subject, a predicate or an object, and membership tests.
///
/// Creating a view is `O(1)`. For `d` distinct neighbors and `k` matching records, a subject
/// lookup sorts the neighbors (`O(log n + d log d + k)`). An object lookup searches each
/// incoming subject's bucket (`O(log n + d log n + k)`), where `n` is the node count.
/// Membership searches one bucket and its `p` parallel keys (`O(log n + log p)`).
/// The first predicate lookup indexes `m` records in expected `O(b log b + m)` time for `b`
/// distinct subject-object pairs, without sorting isolated nodes. Later lookups take expected
/// `O(1)` time. These bounds count string operations as constant time.
///
/// ```
/// use chronograph_core::rdf::{self, Format, ParseOptions, RdfView};
///
/// let s = rdf::parse(
///     "<http://ex/a> <http://ex/p> <http://ex/b> , \"x\" .",
///     Format::Turtle,
///     &ParseOptions::default(),
///     "",
/// )?;
/// let view = RdfView::new(&s)?;
/// assert_eq!(view.quads().len(), 2);
/// assert!(view.contains("http://ex/a", "http://ex/p", "\"x\"", None));
/// assert_eq!(view.quads_with_predicate("http://ex/p").len(), 2);
/// assert_eq!(view.quads_with_object("http://ex/b")[0].subject(), "http://ex/a");
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Debug)]
pub struct RdfView {
    snapshot: Snapshot,
    by_predicate: Once<HashMap<Arc<str>, Vec<RdfQuad>>>,
}

impl RdfView {
    /// A view of `snapshot` (`RequiresDirected` / `RequiresMultigraph` otherwise).
    pub fn new(snapshot: &Snapshot) -> Result<RdfView> {
        require_rdf_graph(snapshot.is_directed(), snapshot.is_multigraph())?;
        Ok(RdfView {
            snapshot: snapshot.clone(),
            by_predicate: Once::default(),
        })
    }

    /// The snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    fn quads_of_edge(&self, h: Handle, v: Handle, records: &Attrs, out: &mut Vec<RdfQuad>) {
        let names = self.snapshot.names();
        let (subject, object) = (names.arc(h), names.arc(v));
        for (key, rec) in records.iter() {
            cancel::poll();
            let attrs = decode_record(rec).map_or_else(empty_attrs, |(_, a)| a);
            out.push(RdfQuad {
                subject: subject.clone(),
                object: object.clone(),
                key: key.clone(),
                attrs,
            });
        }
    }

    fn append_subject(&self, h: Handle, out: &mut Vec<RdfQuad>) {
        let Some(bucket) = self.snapshot.state().edge_attr_bucket(h) else {
            return;
        };
        // Buckets are in handle order, but the keys of each pair are already in ID order.
        let names = self.snapshot.names();
        let mut pairs: Vec<_> = bucket.iter().collect();
        cancel::sort_by(&mut pairs, |a, b| names.get(a.0).cmp(names.get(b.0)));
        for (v, records) in pairs {
            self.quads_of_edge(h, *v, records, out);
        }
    }

    /// Every quad, sorted by subject, object and edge key (UTF-8 order of node IDs).
    pub fn quads(&self) -> Vec<RdfQuad> {
        let names = self.snapshot.names();
        let state = self.snapshot.state();
        let mut out = Vec::with_capacity(self.snapshot.edge_count());
        let mut subjects = Vec::new();
        state.edge_attrs.for_each(|h, _| subjects.push(h as Handle));
        cancel::sort_by(&mut subjects, |&a, &b| names.get(a).cmp(names.get(b)));
        for h in subjects {
            self.append_subject(h, &mut out);
        }
        out
    }

    /// The quads of one graph: the default graph for `None`, else the graph with that node ID.
    pub fn graph(&self, graph: Option<&str>) -> Vec<RdfQuad> {
        let mut out = self.quads();
        out.retain(|q| q.graph() == graph);
        out
    }

    /// The node IDs of the named graphs, sorted.
    pub fn graph_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for q in self.quads() {
            if let Some(g) = q.graph() {
                names.insert(g.to_string());
            }
        }
        names.into_iter().collect()
    }

    /// The quads with subject `subject` (empty if it is not a node), sorted by object and key.
    pub fn quads_with_subject(&self, subject: &str) -> Vec<RdfQuad> {
        let Some(h) = self.snapshot.find(subject) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        self.append_subject(h, &mut out);
        out
    }

    /// The quads with object `object` (empty if it is not a node), sorted by subject and key.
    pub fn quads_with_object(&self, object: &str) -> Vec<RdfQuad> {
        let Some(h) = self.snapshot.find(object) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let state = self.snapshot.state();
        for a in state.inc(h) {
            if let Some(records) = state.edge_attr_map((a.node, h)) {
                self.quads_of_edge(a.node, h, records, &mut out);
            }
        }
        out
    }

    /// The quads with predicate `predicate` (in every graph), sorted like [`RdfView::quads`].
    pub fn quads_with_predicate(&self, predicate: &str) -> &[RdfQuad] {
        let index = self.by_predicate.get_or_init(|| {
            let mut index: HashMap<Arc<str>, Vec<RdfQuad>> = HashMap::new();
            for q in self.quads() {
                cancel::poll();
                index.entry(q.predicate().into()).or_default().push(q);
            }
            index
        });
        index.get(predicate).map_or(&[], Vec::as_slice)
    }

    fn record(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
        graph: Option<&str>,
    ) -> Option<Arc<Attrs>> {
        let (hs, ho) = (self.snapshot.find(subject)?, self.snapshot.find(object)?);
        let records = self.snapshot.state().edge_attr_map((hs, ho))?;
        let key = edge_key(predicate, graph);
        if split_key(&key) != (predicate, graph) {
            // `predicate` has a space, and the key would be that of a quad in a named graph.
            return None;
        }
        decode_record(records.get(key.as_str())?).map(|(_, a)| a)
    }

    /// Whether the quad is in the snapshot.
    pub fn contains(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
        graph: Option<&str>,
    ) -> bool {
        self.record(subject, predicate, object, graph).is_some()
    }

    /// The annotation attributes of a quad (`None` if the quad is not in the snapshot).
    pub fn annotations(
        &self,
        subject: &str,
        predicate: &str,
        object: &str,
        graph: Option<&str>,
    ) -> Option<Arc<Attrs>> {
        self.record(subject, predicate, object, graph)
    }
}
