//! Dense adjacency of one snapshot in ID order: the representation every algorithm of the
//! library runs on.
//!
//! Node `i` is the `i`-th identifier in UTF-8 byte order and every adjacency list is sorted by
//! neighbor index, which is the neighbor's ID order. Iterating indices in ascending order
//! therefore reproduces the crate's determinism policy (ties are broken by ID) without
//! comparing strings. The view is built once per snapshot, in `O(n log n + m)`, and cached in
//! the snapshot (see [`crate::Snapshot`]).

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::symbols::{Handle, NamesView};

/// Index meaning "no node" in parent and predecessor arrays.
pub(crate) const NONE: u32 = u32::MAX;

/// Compressed sparse rows of one snapshot (see the module documentation).
#[derive(Debug)]
pub(crate) struct Frozen {
    pub(crate) directed: bool,
    pub(crate) ids: Vec<Arc<str>>,
    /// Lineage handle of each node index.
    pub(crate) handles: Vec<Handle>,
    out_off: Vec<usize>,
    out_to: Vec<u32>,
    out_w: Vec<u64>,
    in_off: Vec<usize>,
    in_to: Vec<u32>,
    in_w: Vec<u64>,
    /// Number of logical edges (an undirected edge counts once, a self-loop once).
    pub(crate) edges: usize,
}

type Rows = (Vec<usize>, Vec<u32>, Vec<u64>);

impl Frozen {
    pub(crate) fn build(snapshot: &Snapshot) -> Frozen {
        Frozen::build_state(
            snapshot.state(),
            &snapshot.names(),
            snapshot.tie_ranks(true),
            snapshot.is_directed(),
        )
    }

    /// The dense view of `state`, which may be the working state of a workspace (`names` and
    /// `ranks` from its lineage).
    pub(crate) fn build_state(
        state: &GraphState,
        names: &NamesView,
        ranks: Option<Arc<[u32]>>,
        directed: bool,
    ) -> Frozen {
        let mut order: Vec<Handle> = state.nodes.iter().map(|(h, _)| h as Handle).collect();
        match ranks {
            Some(ranks) => order.sort_unstable_by_key(|&h| ranks[h as usize]),
            None => order.sort_unstable_by(|&a, &b| names.get(a).cmp(names.get(b))),
        }
        let mut index = vec![NONE; state.bound];
        for (i, &h) in order.iter().enumerate() {
            index[h as usize] = i as u32;
        }
        let rows = |incoming: bool| -> Rows {
            let mut off = Vec::with_capacity(order.len() + 1);
            let mut to = Vec::new();
            let mut w = Vec::new();
            off.push(0);
            for &h in &order {
                let bucket = if incoming { state.inc(h) } else { state.out(h) };
                for a in bucket {
                    // Buckets are sorted by neighbor ID, so the indices come out ascending.
                    to.push(index[a.node as usize]);
                    w.push(a.weight());
                }
                off.push(to.len());
            }
            (off, to, w)
        };
        let (out_off, out_to, out_w) = rows(false);
        let (in_off, in_to, in_w) = if directed {
            rows(true)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        Frozen {
            directed,
            ids: order.iter().map(|&h| names.arc(h)).collect(),
            handles: order,
            out_off,
            out_to,
            out_w,
            in_off,
            in_to,
            in_w,
            edges: state.edge_count,
        }
    }

    /// Number of nodes.
    #[inline]
    pub(crate) fn n(&self) -> usize {
        self.ids.len()
    }

    /// The out-adjacency (incidence if undirected) as raw CSR arrays.
    pub(crate) fn out_csr(&self) -> (&[usize], &[u32]) {
        (&self.out_off, &self.out_to)
    }

    /// Offset of `v`'s first entry in [`Frozen::out_csr`].
    #[inline]
    pub(crate) fn out_start(&self, v: usize) -> usize {
        self.out_off[v]
    }

    /// Offset of `v`'s first entry in the in-adjacency arrays (the out arrays if undirected).
    #[inline]
    pub(crate) fn inc_start(&self, v: usize) -> usize {
        if self.directed {
            self.in_off[v]
        } else {
            self.out_off[v]
        }
    }

    /// Number of adjacency entries (arcs if directed; edge ends, a self-loop once, if not).
    #[inline]
    pub(crate) fn entries(&self) -> usize {
        self.out_to.len()
    }

    /// The out-adjacency (incidence if undirected) with weights, as raw CSR arrays.
    pub(crate) fn out_arrays(&self) -> (&[usize], &[u32], &[u64]) {
        (&self.out_off, &self.out_to, &self.out_w)
    }

    /// The in-adjacency with weights (the out-adjacency if undirected), as raw CSR arrays.
    pub(crate) fn in_arrays(&self) -> (&[usize], &[u32], &[u64]) {
        if self.directed {
            (&self.in_off, &self.in_to, &self.in_w)
        } else {
            self.out_arrays()
        }
    }

    /// Out-neighbors (incident nodes if undirected), ascending; a self-loop lists the node once.
    #[inline]
    pub(crate) fn out(&self, v: usize) -> &[u32] {
        &self.out_to[self.out_off[v]..self.out_off[v + 1]]
    }

    /// Weights parallel to [`Frozen::out`].
    #[inline]
    pub(crate) fn out_w(&self, v: usize) -> &[u64] {
        &self.out_w[self.out_off[v]..self.out_off[v + 1]]
    }

    /// In-neighbors of a directed graph; the same as [`Frozen::out`] if undirected.
    #[inline]
    pub(crate) fn inc(&self, v: usize) -> &[u32] {
        if self.directed {
            &self.in_to[self.in_off[v]..self.in_off[v + 1]]
        } else {
            self.out(v)
        }
    }

    /// Weights parallel to [`Frozen::inc`].
    #[inline]
    pub(crate) fn inc_w(&self, v: usize) -> &[u64] {
        if self.directed {
            &self.in_w[self.in_off[v]..self.in_off[v + 1]]
        } else {
            self.out_w(v)
        }
    }

    /// Neighbors in the search direction: in-neighbors when `reverse` (directed graphs only).
    #[inline]
    pub(crate) fn adj(&self, v: usize, reverse: bool) -> (&[u32], &[u64]) {
        if reverse {
            (self.inc(v), self.inc_w(v))
        } else {
            (self.out(v), self.out_w(v))
        }
    }

    /// Weight of edge `u -> v` (either orientation if undirected).
    pub(crate) fn weight(&self, u: usize, v: usize) -> Option<u64> {
        let to = self.out(u);
        to.binary_search(&(v as u32)).ok().map(|i| self.out_w(u)[i])
    }

    #[inline]
    pub(crate) fn has_edge(&self, u: usize, v: usize) -> bool {
        self.out(u).binary_search(&(v as u32)).is_ok()
    }

    #[inline]
    pub(crate) fn has_self_loop(&self, v: usize) -> bool {
        self.has_edge(v, v)
    }

    /// Index of a node ID (`NodeNotFound` if absent). `O(log n)`.
    pub(crate) fn index(&self, id: &str) -> Result<usize> {
        self.find(id).ok_or_else(|| Error::NodeNotFound(id.into()))
    }

    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.ids.binary_search_by(|x| (**x).cmp(id)).ok()
    }

    /// Indexes of several IDs, in input order (`NodeNotFound` for the first missing one).
    pub(crate) fn indexes<S: AsRef<str>>(&self, ids: &[S]) -> Result<Vec<usize>> {
        ids.iter().map(|id| self.index(id.as_ref())).collect()
    }

    #[inline]
    pub(crate) fn id(&self, v: usize) -> Arc<str> {
        self.ids[v].clone()
    }

    /// Undirected neighbors: out- and in-neighbors merged, ascending, without duplicates.
    pub(crate) fn both(&self, v: usize) -> Vec<u32> {
        if !self.directed {
            return self.out(v).to_vec();
        }
        let (a, b) = (self.out(v), self.inc(v));
        let mut out = Vec::with_capacity(a.len() + b.len());
        let (mut i, mut j) = (0, 0);
        while i < a.len() || j < b.len() {
            let next = match (a.get(i), b.get(j)) {
                (Some(&x), Some(&y)) if x == y => {
                    i += 1;
                    j += 1;
                    x
                }
                (Some(&x), Some(&y)) if x < y => {
                    i += 1;
                    x
                }
                (Some(&x), None) => {
                    i += 1;
                    x
                }
                (_, Some(&y)) => {
                    j += 1;
                    y
                }
                (None, None) => unreachable!(),
            };
            out.push(next);
        }
        out
    }

    /// Degree as counted by most network-science libraries: out-degree plus in-degree for
    /// directed graphs; for undirected graphs the number of incident edge ends, so a self-loop
    /// counts twice.
    pub(crate) fn degree(&self, v: usize) -> usize {
        if self.directed {
            self.out(v).len() + self.inc(v).len()
        } else {
            self.out(v).len() + usize::from(self.has_self_loop(v))
        }
    }

    /// Logical edges `(u, v, w)` in index order; undirected edges once with `u <= v`.
    pub(crate) fn edge_list(&self) -> Vec<(usize, usize, u64)> {
        let mut out = Vec::with_capacity(self.edges);
        for u in 0..self.n() {
            for (&v, &w) in self.out(u).iter().zip(self.out_w(u)) {
                if self.directed || u <= v as usize {
                    out.push((u, v as usize, w));
                }
            }
        }
        out
    }
}
