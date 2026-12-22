//! The read interface the evaluator uses, implemented by a snapshot ([`SnapshotView`]) and by
//! the store of a statement that changes a workspace ([`super::store::Store`]).

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

use super::syntax::Dir;
use crate::algorithms::frozen::Frozen;
use crate::attrs::Attrs;
use crate::graph::GraphState;

/// A graph as the evaluator reads it. Nodes are numbered (`u32`); an edge is `(tail, head)`,
/// an undirected edge with the endpoint first in ID order. Every enumeration follows the ID
/// order, which makes results deterministic.
pub(crate) trait GraphView {
    type Nodes<'a>: Iterator<Item = u32>
    where
        Self: 'a;

    /// The nodes in ID order.
    fn nodes(&self) -> Self::Nodes<'_>;
    /// Number of logical edges (a bound for variable-length patterns).
    fn edge_count(&self) -> usize;
    /// Neighbors of `v` along `dir` as `(next node, edge)`, in neighbor ID order (on a directed
    /// graph, `Both` merges the outgoing and incoming arcs, the outgoing one first for
    /// antiparallel arcs, and lists a self-loop once).
    fn neighbors(&self, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))>;
    fn node_attrs(&self, v: u32) -> Option<&Attrs>;
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs>;
    /// The weight of an existing edge.
    fn weight(&self, tail: u32, head: u32) -> u64;
    fn id(&self, v: u32) -> &Arc<str>;
    fn out_degree(&self, v: u32) -> usize;
    fn in_degree(&self, v: u32) -> usize;
    /// Neighbors (in plus out if directed).
    fn degree(&self, v: u32) -> usize;
    /// The ID order of two nodes.
    fn node_order(&self, a: u32, b: u32) -> Ordering;
}

/// One snapshot: its dense adjacency (node `i` is the `i`-th ID) and its attributes.
pub(crate) struct SnapshotView<'a> {
    pub(crate) state: &'a GraphState,
    pub(crate) g: &'a Frozen,
}

impl SnapshotView<'_> {
    pub(crate) fn handle_key(&self, tail: u32, head: u32) -> (u32, u32) {
        let (a, b) = (self.g.handles[tail as usize], self.g.handles[head as usize]);
        if self.g.directed || a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }
}

/// Neighbors of `v` in a dense view (see [`GraphView::neighbors`]).
pub(crate) fn frozen_neighbors(g: &Frozen, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))> {
    let vi = v as usize;
    if !g.directed {
        return g
            .out(vi)
            .iter()
            .map(|&n| (n, (v.min(n), v.max(n))))
            .collect();
    }
    match dir {
        Dir::Out => g.out(vi).iter().map(|&n| (n, (v, n))).collect(),
        Dir::In => g.inc(vi).iter().map(|&n| (n, (n, v))).collect(),
        Dir::Both => {
            let (outs, ins) = (g.out(vi), g.inc(vi));
            let mut out = Vec::with_capacity(outs.len() + ins.len());
            let (mut i, mut j) = (0, 0);
            while i < outs.len() || j < ins.len() {
                if j == ins.len() || (i < outs.len() && outs[i] <= ins[j]) {
                    out.push((outs[i], (v, outs[i])));
                    i += 1;
                } else {
                    if ins[j] != v {
                        out.push((ins[j], (ins[j], v)));
                    }
                    j += 1;
                }
            }
            out
        }
    }
}

impl GraphView for SnapshotView<'_> {
    type Nodes<'b>
        = Range<u32>
    where
        Self: 'b;

    #[inline]
    fn nodes(&self) -> Range<u32> {
        0..self.g.n() as u32
    }

    #[inline]
    fn edge_count(&self) -> usize {
        self.g.edges
    }

    fn neighbors(&self, v: u32, dir: Dir) -> Vec<(u32, (u32, u32))> {
        frozen_neighbors(self.g, v, dir)
    }

    #[inline]
    fn node_attrs(&self, v: u32) -> Option<&Attrs> {
        self.state
            .node_attr_map(self.g.handles[v as usize])
            .map(|a| &**a)
    }

    #[inline]
    fn edge_attrs(&self, tail: u32, head: u32) -> Option<&Attrs> {
        self.state
            .edge_attr_map(self.handle_key(tail, head))
            .map(|a| &**a)
    }

    #[inline]
    fn weight(&self, tail: u32, head: u32) -> u64 {
        self.g
            .weight(tail as usize, head as usize)
            .expect("a bound edge exists")
    }

    #[inline]
    fn id(&self, v: u32) -> &Arc<str> {
        &self.g.ids[v as usize]
    }

    #[inline]
    fn out_degree(&self, v: u32) -> usize {
        self.g.out(v as usize).len()
    }

    #[inline]
    fn in_degree(&self, v: u32) -> usize {
        self.g.inc(v as usize).len()
    }

    #[inline]
    fn degree(&self, v: u32) -> usize {
        let v = v as usize;
        if self.g.directed {
            self.g.out(v).len() + self.g.inc(v).len()
        } else {
            self.g.out(v).len()
        }
    }

    #[inline]
    fn node_order(&self, a: u32, b: u32) -> Ordering {
        a.cmp(&b)
    }
}
