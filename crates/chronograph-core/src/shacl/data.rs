//! Triple access to the data graph of a snapshot: one graph of the dataset it holds (the
//! default graph or a named graph), read straight from the persistent adjacency, so every
//! version is read without an index of its own.

use std::sync::Arc;

use crate::graph::Snapshot;
use crate::symbols::{Handle, NamesView};

/// The data graph of a snapshot. `work` counters count the adjacency entries examined.
pub(crate) struct Data<'a> {
    snapshot: &'a Snapshot,
    names: NamesView,
    graph: Option<&'a str>,
}

impl<'a> Data<'a> {
    pub(crate) fn new(snapshot: &'a Snapshot, graph: Option<&'a str>) -> Data<'a> {
        Data {
            snapshot,
            names: snapshot.names(),
            graph,
        }
    }

    /// The predicate of a parallel-edge key if the triple belongs to the data graph.
    pub(crate) fn predicate_of<'k>(&self, key: &'k str) -> Option<&'k str> {
        match (key.split_once(' '), self.graph) {
            (None, None) => Some(key),
            (Some((p, g)), Some(want)) if g == want => Some(p),
            _ => None,
        }
    }

    fn has_key(&self, records: &crate::attrs::Attrs, p: &str) -> bool {
        match self.graph {
            None => records.contains_key(p),
            Some(g) => records.keys().any(|k| k.split_once(' ') == Some((p, g))),
        }
    }

    /// The objects of the triples `(s, p, ?)`, sorted by node ID.
    pub(crate) fn objects(&self, s: &str, p: &str, work: &mut u64) -> Vec<Arc<str>> {
        let Some(h) = self.snapshot.find(s) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.out(h) {
            *work += 1;
            if let Some(records) = state.edge_attr_map((h, a.node))
                && self.has_key(records, p)
            {
                out.push(self.names.arc(a.node));
            }
        }
        out
    }

    /// The subjects of the triples `(?, p, o)`, sorted by node ID.
    pub(crate) fn subjects(&self, o: &str, p: &str, work: &mut u64) -> Vec<Arc<str>> {
        let Some(h) = self.snapshot.find(o) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.inc(h) {
            *work += 1;
            if let Some(records) = state.edge_attr_map((a.node, h))
                && self.has_key(records, p)
            {
                out.push(self.names.arc(a.node));
            }
        }
        out
    }

    /// Whether some triple `(s, p, ?)` exists.
    pub(crate) fn has_object(&self, s: &str, p: &str, work: &mut u64) -> bool {
        !self.objects(s, p, work).is_empty()
    }

    /// Whether some triple `(?, p, o)` exists.
    pub(crate) fn has_subject(&self, o: &str, p: &str, work: &mut u64) -> bool {
        !self.subjects(o, p, work).is_empty()
    }

    /// Every triple `(s, ?p, ?o)` as `(p, o)`, sorted.
    pub(crate) fn out_triples(&self, s: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let Some(h) = self.snapshot.find(s) else {
            return Vec::new();
        };
        let state = self.snapshot.state();
        let mut out = Vec::new();
        for a in state.out(h) {
            *work += 1;
            if let Some(records) = state.edge_attr_map((h, a.node)) {
                for key in records.keys() {
                    if let Some(p) = self.predicate_of(key) {
                        out.push((Arc::from(p), self.names.arc(a.node)));
                    }
                }
            }
        }
        out.sort();
        out
    }

    /// Every triple with predicate `p` as `(s, o)`: one pass over the whole graph.
    pub(crate) fn with_predicate(&self, p: &str, work: &mut u64) -> Vec<(Arc<str>, Arc<str>)> {
        let state = self.snapshot.state();
        let mut out = Vec::new();
        state.nodes.for_each(|h, _| {
            let h = h as Handle;
            for a in state.out(h) {
                *work += 1;
                if let Some(records) = state.edge_attr_map((h, a.node))
                    && self.has_key(records, p)
                {
                    out.push((self.names.arc(h), self.names.arc(a.node)));
                }
            }
        });
        out.sort();
        out
    }

    /// The predicates of the data graph's triples stored on the edge `(u, v)`.
    pub(crate) fn predicates_between(&self, u: Handle, v: Handle) -> Vec<Arc<str>> {
        let state = self.snapshot.state();
        if !state.contains(u) || !state.contains(v) {
            return Vec::new();
        }
        let Some(records) = state.edge_attr_map((u, v)) else {
            return Vec::new();
        };
        records
            .keys()
            .filter_map(|k| self.predicate_of(k).map(Arc::from))
            .collect()
    }
}
