//! Selections of the graphs of a dataset.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::mapping::{graph_name, split_key};
use crate::attrs::Attrs;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::VersionMeta;

/// The graphs of a dataset that are read as one RDF graph: the default graph, a named graph, or
/// the union of several.
///
/// A union holds every triple of its graphs once, and a blank node that occurs in several of them
/// is one node. A graph that a snapshot does not hold is empty there, so a selection keeps its
/// meaning as versions add and remove graphs. Shapes ([`Shapes::from_snapshot_graphs`]),
/// validators ([`Validator::build_on`]) and reasoners ([`Reasoner::build_on`]) take one.
///
/// [`Shapes::from_snapshot_graphs`]: crate::shacl::Shapes::from_snapshot_graphs
/// [`Validator::build_on`]: crate::shacl::Validator::build_on
/// [`Reasoner::build_on`]: crate::ontology::Reasoner::build_on
///
/// ```
/// use chronograph_core::rdf::Graphs;
///
/// let both = Graphs::union([Some("urn:data"), None, Some("urn:data")])?;
/// assert_eq!(both.iter().collect::<Vec<_>>(), [None, Some("urn:data")]);
/// assert_eq!(Graphs::union([None])?, Graphs::default());
/// assert!(Graphs::named("\"no graph name\"").is_err());
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Graphs {
    default: bool,
    /// Node IDs, sorted.
    named: Arc<[Arc<str>]>,
}

impl Default for Graphs {
    /// The default graph.
    fn default() -> Self {
        Graphs {
            default: true,
            named: Arc::new([]),
        }
    }
}

impl Graphs {
    /// The named graph with node ID `graph` (an IRI or `_:label`; `InvalidArgument` otherwise).
    pub fn named(graph: &str) -> Result<Self> {
        Graphs::union([Some(graph)])
    }

    /// The union of the graphs with these node IDs, where `None` is the default graph. The order
    /// does not matter, and neither do repetitions. `InvalidArgument` for a name that is no IRI
    /// and no blank node, and without any graph.
    pub fn union<'g>(graphs: impl IntoIterator<Item = Option<&'g str>>) -> Result<Self> {
        let mut default = false;
        let mut named = BTreeSet::new();
        for graph in graphs {
            match graph {
                None => default = true,
                Some(id) => {
                    graph_name(id)?;
                    named.insert(Arc::from(id));
                }
            }
        }
        if !default && named.is_empty() {
            return Err(Error::InvalidArgument(
                "a selection of graphs needs at least one graph".into(),
            ));
        }
        Ok(Graphs {
            default,
            named: named.into_iter().collect(),
        })
    }

    /// The graphs: `None` for the default graph, if it is one of them, and then the node IDs of
    /// the named graphs, sorted.
    pub fn iter(&self) -> impl Iterator<Item = Option<&str>> + '_ {
        let default = self.default.then_some(None);
        default
            .into_iter()
            .chain(self.named.iter().map(|g| Some(&**g)))
    }

    /// Whether a graph is one of them (`None` for the default graph).
    pub fn contains(&self, graph: Option<&str>) -> bool {
        match graph {
            None => self.default,
            Some(id) => self.named.binary_search_by(|g| (**g).cmp(id)).is_ok(),
        }
    }

    /// The predicate of the triple that a parallel edge with this key is, if the triple is in one
    /// of the graphs.
    pub(crate) fn predicate_of<'k>(&self, key: &'k str) -> Option<&'k str> {
        let (predicate, graph) = split_key(key);
        self.contains(graph).then_some(predicate)
    }

    /// Whether one of the parallel edges `records` between two nodes is a triple with the
    /// predicate `p` in one of the graphs.
    pub(crate) fn hold(&self, records: &Attrs, p: &str) -> bool {
        self.default && records.contains_key(p)
            || !self.named.is_empty() && records.keys().any(|k| self.predicate_of(k) == Some(p))
    }
}

/// The triples of a selection of graphs along a path of commits. In a union several graphs can have
/// a parallel edge for one triple, so a commit that removes one of these edges, or moves a triple from
/// graph to graph, need not take a triple away.
pub(crate) struct Held<'a> {
    graphs: &'a Graphs,
    old: &'a Snapshot,
    /// The parallel edges that the commits have made or removed so far, and whether they are there.
    now: HashMap<(Handle, Handle), BTreeMap<Arc<str>, bool>>,
}

impl<'a> Held<'a> {
    pub(crate) fn new(old: &'a Snapshot, graphs: &'a Graphs) -> Self {
        Held {
            graphs,
            old,
            now: HashMap::new(),
        }
    }

    fn is_union(&self) -> bool {
        self.graphs.iter().nth(1).is_some()
    }

    /// Follows a commit.
    pub(crate) fn follow(&mut self, meta: &VersionMeta) {
        if !self.is_union() {
            return;
        }
        for c in meta.delta.edge_attrs() {
            if self.graphs.predicate_of(&c.key).is_some() {
                let edges = self.now.entry((c.u, c.v)).or_default();
                edges.insert(c.key.clone(), c.after.is_some());
            }
        }
    }

    /// Whether the graphs have the triple of a parallel edge that the last commit removed, whose
    /// predicate is `p`, all the same.
    pub(crate) fn has(&self, ends: (Handle, Handle), p: &str) -> bool {
        if !self.is_union() {
            return false;
        }
        let of_p = |key: &str| self.graphs.predicate_of(key) == Some(p);
        let now = self.now.get(&ends);
        if now.is_some_and(|now| now.iter().any(|(key, there)| *there && of_p(key))) {
            return true;
        }
        let state = self.old.state();
        let before = (state.contains(ends.0) && state.contains(ends.1))
            .then(|| state.edge_attr_map(ends))
            .flatten();
        let untouched = |key: &str| now.is_none_or(|now| !now.contains_key(key));
        before.is_some_and(|edges| edges.keys().any(|key| of_p(key) && untouched(key)))
    }
}
