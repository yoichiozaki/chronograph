//! The graph view of standing queries: a snapshot's persistent state read by node handles.
//!
//! A handle means the same node in every version of a lineage, so values (nodes, edges) and
//! match keys computed on one version stay valid on every other, and no dense adjacency has to
//! be built for a version: reads go straight to the persistent node trie and adjacency
//! buckets. Unlike in the view of queries, `nodes()` enumerates in handle order, and `Both` lists
//! outgoing arcs before incoming ones: the standing matcher orders its matches by their keys,
//! never by the order it finds them in.

use std::cmp::Ordering;
use std::sync::Arc;

use super::super::syntax::Dir;
use super::super::view::{GraphView, Walk};
use crate::attrs::Attrs;
use crate::graph::{GraphState, NODE_LEAF, NodeEntry, Snapshot};
use crate::lookup::{Index, Kind};
use crate::pvec::Iter;
use crate::symbols::NamesView;
use crate::version::Lineage;

/// One version read by handles (see the module documentation).
pub(crate) struct HandleView<'a> {
    pub(crate) state: &'a GraphState,
    pub(crate) names: &'a NamesView,
    lineage: &'a Lineage,
    pub(crate) directed: bool,
}

fn handle_of(entry: (usize, &NodeEntry)) -> u32 {
    entry.0 as u32
}

impl<'a> HandleView<'a> {
    /// The version `s`, whose content is `state` (with the indexes that a query can use).
    pub(crate) fn new(s: &'a Snapshot, state: &'a GraphState, names: &'a NamesView) -> Self {
        HandleView {
            state,
            names,
            lineage: &s.inner.lineage,
            directed: s.is_directed(),
        }
    }
}

impl HandleView<'_> {
    /// The storage key of an edge (undirected: the smaller handle first).
    #[inline]
    pub(crate) fn key(&self, a: u32, b: u32) -> (u32, u32) {
        if self.directed || a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// The value of the edge between `a` and `b`: `(tail, head)`, or for an undirected edge
    /// the endpoint with the smaller ID first, as a query returns it.
    #[inline]
    pub(crate) fn edge(&self, a: u32, b: u32) -> (u32, u32) {
        if self.directed || self.names.get(a) <= self.names.get(b) {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// Whether node `h` exists.
    #[inline]
    pub(crate) fn has_node(&self, h: u32) -> bool {
        self.state.contains(h)
    }

    /// The weight of the edge `(tail, head)` (either orientation if undirected), if it exists.
    #[inline]
    pub(crate) fn edge_weight(&self, tail: u32, head: u32) -> Option<u64> {
        self.state.edge_weight(tail, head, self.names)
    }

    /// The ID order of two handles.
    #[inline]
    pub(crate) fn order(&self, a: u32, b: u32) -> Ordering {
        if a == b {
            Ordering::Equal
        } else {
            self.names.get(a).cmp(self.names.get(b))
        }
    }

    /// The opposite direction of a pattern relationship.
    pub(crate) fn reverse(dir: Dir) -> Dir {
        match dir {
            Dir::Out => Dir::In,
            Dir::In => Dir::Out,
            Dir::Both => Dir::Both,
        }
    }
}

impl GraphView for HandleView<'_> {
    type Nodes<'b>
        = std::iter::Map<Iter<'b, NodeEntry, NODE_LEAF>, fn((usize, &'b NodeEntry)) -> u32>
    where
        Self: 'b;

    /// The nodes in handle order.
    fn nodes(&self) -> Self::Nodes<'_> {
        self.state.nodes.iter().map(handle_of)
    }

    #[inline]
    fn node_count(&self) -> usize {
        self.state.node_count()
    }

    fn find(&self, id: &str) -> Option<u32> {
        let found = self.lineage.symbols.lookup(id);
        found.filter(|&h| self.has_node(h))
    }

    fn index(&self, kind: &Kind) -> Option<&Index> {
        self.state.lookups.get(kind)
    }

    fn note_untyped(&self, tried: usize) {
        self.lineage.note_untyped(tried as u64);
    }

    fn is_directed(&self) -> bool {
        self.directed
    }

    #[inline]
    fn edge_count(&self) -> usize {
        self.state.edge_count
    }

    fn neighbors(&self, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))> {
        let out = self.state.out(v);
        if !self.directed {
            return out.iter().map(|a| (a.node, self.edge(v, a.node))).collect();
        }
        match dir {
            Dir::Out => out.iter().map(|a| (a.node, (v, a.node))).collect(),
            Dir::In => self
                .state
                .inc(v)
                .iter()
                .map(|a| (a.node, (a.node, v)))
                .collect(),
            Dir::Both => {
                let inc = self.state.inc(v);
                let mut all = Vec::with_capacity(out.len() + inc.len());
                all.extend(out.iter().map(|a| (a.node, (v, a.node))));
                // A self-loop is listed once, as an outgoing arc.
                all.extend(
                    inc.iter()
                        .filter(|a| a.node != v)
                        .map(|a| (a.node, (a.node, v))),
                );
                all
            }
        }
    }

    fn walk(&self, v: u32, dir: Dir) -> Walk<'_> {
        Box::new(self.neighbors(v, dir).into_iter())
    }

    fn edge_between(&self, tail: u32, head: u32) -> Option<(u32, u32)> {
        self.edge_weight(tail, head).map(|_| self.edge(tail, head))
    }

    #[inline]
    fn node_attrs(&self, v: u32) -> Option<&Attrs> {
        self.state.node_attr_map(v).map(|a| &**a)
    }

    #[inline]
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs> {
        self.state.edge_attr_map(self.key(tail, head)).map(|a| &**a)
    }

    #[inline]
    fn weight(&self, tail: u32, head: u32) -> u64 {
        self.edge_weight(tail, head).expect("a bound edge exists")
    }

    #[inline]
    fn id(&self, v: u32) -> &Arc<str> {
        self.names.arc_ref(v)
    }

    #[inline]
    fn out_degree(&self, v: u32) -> usize {
        self.state.out(v).len()
    }

    #[inline]
    fn in_degree(&self, v: u32) -> usize {
        if self.directed {
            self.state.inc(v).len()
        } else {
            self.state.out(v).len()
        }
    }

    #[inline]
    fn degree(&self, v: u32) -> usize {
        if self.directed {
            self.state.out(v).len() + self.state.inc(v).len()
        } else {
            self.state.out(v).len()
        }
    }

    #[inline]
    fn node_order(&self, a: u32, b: u32) -> Ordering {
        self.order(a, b)
    }
}
