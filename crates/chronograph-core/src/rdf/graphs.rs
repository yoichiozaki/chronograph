//! Selections of the graphs of a dataset.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::mapping::{graph_name, key_of, split_key, with_predicate};
use crate::attrs::Attrs;
use crate::cancel::poll;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::Handle;
use crate::version::VersionMeta;

/// What to write or canonicalize. Merging graphs keeps each triple once and
/// preserves the identity of blank nodes shared by several graphs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GraphSelection {
    /// Keep the whole dataset, including graph names.
    #[default]
    Dataset,
    /// Merge every graph into the default graph.
    Union,
    /// Merge just these graphs into the default graph.
    Selected(Graphs),
}

impl GraphSelection {
    pub(super) fn contains(&self, name: Option<&super::Term>) -> bool {
        let Self::Selected(graphs) = self else {
            return true;
        };
        match name {
            None => graphs.contains(None),
            Some(term) => match term.as_iri() {
                Some(iri) => graphs.contains(Some(iri)),
                None => graphs.contains(Some(&term.to_node_id())),
            },
        }
    }
}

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

    /// Named graphs, whose names are known to be ones. (Without any, the selection has no triple.)
    pub(crate) fn of_names(names: BTreeSet<Arc<str>>) -> Self {
        Graphs {
            default: false,
            named: names.into_iter().collect(),
        }
    }

    /// How many graphs these are.
    pub(crate) fn len(&self) -> usize {
        usize::from(self.default) + self.named.len()
    }

    /// The graph at this position of [`Graphs::iter`].
    pub(crate) fn get(&self, i: usize) -> Option<Option<&str>> {
        match i.checked_sub(usize::from(self.default)) {
            None => Some(None),
            Some(i) => self.named.get(i).map(|g| Some(&**g)),
        }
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
    /// predicate `p`, an IRI, in one of the graphs.
    pub(crate) fn hold(&self, records: &Attrs, p: &str) -> bool {
        self.default && records.contains_key(p)
            || !self.named.is_empty() && records.keys().any(|k| self.predicate_of(k) == Some(p))
    }

    /// The keys of the edges that can be triples with the predicate `p` in these graphs, one for each
    /// graph, and none if `p` is no predicate.
    pub(crate) fn keys(&self, p: &str) -> impl Iterator<Item = String> {
        self.iter().filter_map(move |graph| key_of(p, graph))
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
    /// The triples of the edges that the last commit removed, as far as another edge has them: their
    /// predicates by the ends.
    kept: HashMap<(Handle, Handle), BTreeSet<Arc<str>>>,
}

/// The first `loss` that a commit on `path`, which starts at `old`, has. It is asked with the triples
/// that the graphs have all the same.
pub(crate) fn first_loss<T>(
    old: &Snapshot,
    path: &[&VersionMeta],
    graphs: &Graphs,
    mut loss: impl FnMut(&VersionMeta, &Held<'_>) -> Option<T>,
) -> Option<T> {
    let mut held = Held {
        graphs,
        old,
        now: HashMap::new(),
        kept: HashMap::new(),
    };
    path.iter().find_map(|meta| {
        held.follow(meta);
        loss(meta, &held)
    })
}

impl Held<'_> {
    /// Follows a commit.
    fn follow(&mut self, meta: &VersionMeta) {
        self.kept.clear();
        let is_union = self.graphs.len() > 1;
        if !is_union {
            return;
        }
        let mut removed: HashMap<(Handle, Handle), BTreeSet<Arc<str>>> = HashMap::new();
        for c in meta.delta.edge_attrs() {
            poll();
            let Some(p) = self.graphs.predicate_of(&c.key) else {
                continue;
            };
            let (ends, there) = ((c.u, c.v), c.after.is_some());
            let edges = self.now.entry(ends).or_default();
            edges.insert(c.key.clone(), there);
            if !there {
                removed.entry(ends).or_default().insert(p.into());
            }
        }
        for (&ends, predicates) in &mut removed {
            poll();
            predicates.retain(|p| self.has(ends, p));
        }
        self.kept = removed;
    }

    /// Whether one of the graphs has the triple with the predicate `p` between these nodes now.
    fn has(&self, ends: (Handle, Handle), p: &str) -> bool {
        let of_p = |key: &str| self.graphs.predicate_of(key) == Some(p);
        let now = self.now.get(&ends);
        let mut touched = now.into_iter().flat_map(|now| with_predicate(now, p));
        if touched.any(|(key, there)| *there && of_p(key)) {
            return true;
        }
        let state = self.old.state();
        let before = (state.contains(ends.0) && state.contains(ends.1))
            .then(|| state.edge_attr_map(ends))
            .flatten();
        let mut before = before
            .into_iter()
            .flat_map(|edges| with_predicate(edges, p));
        before.any(|(key, _)| of_p(key) && now.is_none_or(|now| !now.contains_key(key)))
    }

    /// Whether the graphs have the triple of a parallel edge that the last commit removed, whose
    /// predicate is `p`, all the same.
    pub(crate) fn keep(&self, ends: (Handle, Handle), p: &str) -> bool {
        self.kept.get(&ends).is_some_and(|kept| kept.contains(p))
    }
}
