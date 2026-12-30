//! The graph view of standing queries: a snapshot's persistent state read by node handles.
//!
//! A handle means the same node in every version of a lineage, so values (nodes, edges) and
//! match keys computed on one version stay valid on every other, and no dense adjacency has to
//! be built for a version: reads go straight to the persistent node trie and adjacency
//! buckets. The matcher of queries, which runs the subqueries, meets everything in ID order as on
//! the view of queries: where it stops at a first match or an error, the order decides. The
//! standing matcher orders its matches by their keys, never by the order it finds them in, so it
//! takes what costs least: [`HandleView::handles`] and [`HandleView::arcs`].

use std::cell::OnceCell;
use std::cmp::Ordering;
use std::sync::Arc;

use super::super::seek::typed_neighbors;
use super::super::syntax::{Dir, RelPat};
use super::super::view::{ByHandle, GraphView, Walk, merged};
use crate::attrs::Attrs;
use crate::graph::{GraphState, Snapshot};
use crate::lookup::{Kind, Types, Values};
use crate::symbols::NamesView;
use crate::version::Lineage;

/// One version read by handles (see the module documentation).
pub(crate) struct HandleView<'a> {
    pub(crate) state: &'a GraphState,
    pub(crate) names: &'a NamesView,
    lineage: &'a Lineage,
    pub(crate) directed: bool,
    /// The nodes in ID order, once something has asked for them.
    ordered: OnceCell<Vec<u32>>,
}

impl<'a> HandleView<'a> {
    /// The version `s`, whose content is `state` (with the indexes that a query can use).
    pub(crate) fn new(s: &'a Snapshot, state: &'a GraphState, names: &'a NamesView) -> Self {
        HandleView {
            state,
            names,
            lineage: &s.inner.lineage,
            directed: s.is_directed(),
            ordered: OnceCell::new(),
        }
    }
}

impl HandleView<'_> {
    #[inline]
    fn by_handle(&self) -> ByHandle<'_> {
        ByHandle {
            state: self.state,
            names: self.names,
            directed: self.directed,
        }
    }

    /// The storage key of an edge (undirected: the smaller handle first).
    #[inline]
    pub(crate) fn key(&self, a: u32, b: u32) -> (u32, u32) {
        self.by_handle().key(a, b)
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
        self.by_handle().weight(tail, head)
    }

    /// The nodes in the order of their handles.
    pub(crate) fn handles(&self) -> impl Iterator<Item = u32> {
        self.state.nodes.iter().map(|(h, _)| h as u32)
    }

    /// What [`GraphView::neighbors`] gives, but `Both` lists the outgoing arcs before the incoming
    /// ones.
    pub(crate) fn arcs(&self, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))> {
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

    /// [`HandleView::arcs`], without the relationships that have none of the types of `rel` if the index of
    /// types gives the others.
    pub(crate) fn typed_arcs(&self, v: u32, rel: &RelPat, dir: Dir) -> Vec<(u32, (u32, u32))> {
        typed_neighbors(self, v, rel, dir).unwrap_or_else(|| self.arcs(v, dir))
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
}

impl GraphView for HandleView<'_> {
    type Nodes<'b>
        = std::iter::Copied<std::slice::Iter<'b, u32>>
    where
        Self: 'b;

    fn nodes(&self) -> Self::Nodes<'_> {
        let sorted = || {
            let ranks = self.state.ranks(&self.lineage.symbols, false);
            self.state.sorted_by(ranks, self.names)
        };
        self.ordered.get_or_init(sorted).iter().copied()
    }

    #[inline]
    fn node_count(&self) -> usize {
        self.state.node_count()
    }

    fn find(&self, id: &str) -> Option<u32> {
        let found = self.lineage.symbols.lookup(id);
        found.filter(|&h| self.has_node(h))
    }

    fn index(&self, kind: &Kind) -> Option<&Values> {
        self.state.lookups.values(kind)
    }

    fn types(&self) -> Option<&Types> {
        self.state.lookups.types()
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

    fn walk(&self, v: u32, dir: Dir) -> Walk<'_> {
        if self.directed && dir == Dir::Both {
            let outs = self.state.out(v).iter().map(|a| a.node);
            let ins = self.state.inc(v).iter().map(|a| a.node);
            return Box::new(merged(v, outs, ins, |a, b| self.order(a, b)));
        }
        Box::new(self.arcs(v, dir).into_iter())
    }

    fn edge_between(&self, tail: u32, head: u32) -> Option<(u32, u32)> {
        self.edge_weight(tail, head).map(|_| self.edge(tail, head))
    }

    #[inline]
    fn node_attrs(&self, v: u32) -> Option<&Attrs> {
        self.by_handle().node_attrs(v)
    }

    #[inline]
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs> {
        self.by_handle().edge_attrs(tail, head)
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
        self.by_handle().arcs(v, false).len()
    }

    #[inline]
    fn in_degree(&self, v: u32) -> usize {
        self.by_handle().arcs(v, true).len()
    }

    #[inline]
    fn node_order(&self, a: u32, b: u32) -> Ordering {
        self.order(a, b)
    }
}
