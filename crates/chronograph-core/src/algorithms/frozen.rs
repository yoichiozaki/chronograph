//! Dense adjacency of one snapshot in ID order: the representation every algorithm of the
//! library runs on.
//!
//! Node `i` is the `i`-th identifier in UTF-8 byte order and every adjacency list is sorted by
//! neighbor index, which is the neighbor's ID order. Iterating indices in ascending order
//! therefore reproduces the crate's determinism policy (ties are broken by ID) without
//! comparing strings. The rows are built once per snapshot, in `O(n log n + m)` (see
//! [`HandleIndex`] for versions that use few of their handles), and cached in the snapshot (see
//! [`crate::Snapshot`]). A computation reads them through a [`Frozen`] of its own, which polls for a
//! cancellation ([`crate::cancel`]) at every adjacency list that is read. Only a loop that does
//! very little with each list reads the [`Rows`] themselves, and polls with a [`Ticker`].

use std::ops::Deref;
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::symbols::Handle;
use crate::version::Lineage;

/// Index meaning "no node" in parent and predecessor arrays.
pub(crate) const NONE: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    static ROW_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn row_index(row: &[u32], v: usize) -> Option<usize> {
    row.binary_search_by(|x| {
        #[cfg(test)]
        ROW_COMPARISONS.set(ROW_COMPARISONS.get() + 1);
        x.cmp(&(v as u32))
    })
    .ok()
}

#[test]
fn dense_scans_do_not_search_each_pair() {
    use super::{clustering, generators, links, operators, stats, tsp};
    for n in [16, 32] {
        let clique = generators::complete_graph(n, false).unwrap();
        let directed = generators::complete_graph(n, true).unwrap();
        let tournament = generators::random_tournament(n, 42).unwrap();
        ROW_COMPARISONS.set(0);
        let scores = links::jaccard_coefficient(&clique, Some(&[("0", "1")])).unwrap();
        assert_eq!(scores[0].2, (n - 2) as f64 / n as f64);
        assert_eq!(ROW_COMPARISONS.replace(0), 0);
        assert!(
            clustering::clustering(&directed, true)
                .values()
                .all(|&x| x == 1.0)
        );
        assert_eq!(ROW_COMPARISONS.replace(0), 0);
        assert_eq!(operators::complement(&clique).unwrap().frozen().edges, 0);
        assert!(stats::non_edges(&clique).unwrap().is_empty());
        assert_eq!(tsp::greedy_tsp(&clique, None, true).unwrap().len(), n + 1);
        assert_eq!(
            tsp::tournament_hamiltonian_path(&tournament).unwrap().len(),
            n
        );
        // One self-loop check per row is fine.
        assert!(ROW_COMPARISONS.get() <= 4 * n * (1 + n.ilog2() as usize));
    }
}

/// Node indexes by handle: an array over all handles below the bound or, where that would be much
/// larger than the view itself (a small branch after a sibling interned many IDs), the nodes'
/// handles in ascending order for binary search. Either way its size is `O(n + m)`: 4 bytes per slot
/// of the array, 8 per node in the list. The [`Rows`] keep it, for queries that look nodes up.
#[derive(Debug)]
pub(crate) enum HandleIndex {
    Array(Vec<u32>),
    Sorted(Vec<(Handle, u32)>),
}

/// The array has at most this many slots per node and edge.
const SLOTS_PER_ELEMENT: usize = 16;

impl HandleIndex {
    /// The index of a view whose node `i` is `handles[i]`, for a version with the given number of
    /// edges and handle bound.
    pub(crate) fn new(handles: &[Handle], edges: usize, bound: usize) -> HandleIndex {
        let array = bound <= SLOTS_PER_ELEMENT.saturating_mul(handles.len() + edges);
        #[cfg(test)]
        crate::graph::work::add(
            &crate::graph::work::INDEX_SLOTS,
            if array { bound } else { handles.len() },
        );
        let entries = handles.iter().zip(0..);
        if array {
            let mut index = vec![NONE; bound];
            for (&h, i) in entries {
                index[h as usize] = i;
            }
            HandleIndex::Array(index)
        } else {
            let mut index: Vec<(Handle, u32)> = entries.map(|(&h, i)| (h, i)).collect();
            index.sort_unstable();
            HandleIndex::Sorted(index)
        }
    }

    /// The index of `h`, which must be a node of the view.
    #[inline]
    pub(crate) fn get(&self, h: Handle) -> u32 {
        match self {
            HandleIndex::Array(index) => index[h as usize],
            HandleIndex::Sorted(index) => index
                .binary_search_by_key(&h, |e| e.0)
                .map_or(NONE, |i| index[i].1),
        }
    }
}

/// Compressed sparse rows of one snapshot (see the module documentation). Reading them is no poll.
#[derive(Debug)]
pub(crate) struct Rows {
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
    /// The node index of each handle.
    numbers: HandleIndex,
}

/// The rows of one snapshot as a computation reads them on one thread: every list that it reads is
/// a poll.
#[derive(Debug)]
pub(crate) struct Frozen {
    rows: Arc<Rows>,
    ticker: Ticker,
}

impl From<Arc<Rows>> for Frozen {
    fn from(rows: Arc<Rows>) -> Frozen {
        Frozen {
            rows,
            ticker: Ticker::new(),
        }
    }
}

impl Clone for Frozen {
    fn clone(&self) -> Frozen {
        Frozen::from(self.rows.clone())
    }
}

impl Deref for Frozen {
    type Target = Rows;

    #[inline]
    fn deref(&self) -> &Rows {
        &self.rows
    }
}

/// Offsets, neighbors and weights of one direction.
type Direction = (Vec<usize>, Vec<u32>, Vec<u64>);

impl Rows {
    pub(crate) fn build(snapshot: &Snapshot) -> Rows {
        Rows::build_state(snapshot.state(), &snapshot.inner.lineage)
    }

    /// The dense rows of `state`, which may be the working state of a workspace of `lineage`.
    pub(crate) fn build_state(state: &GraphState, lineage: &Lineage) -> Rows {
        let order = state.sorted_nodes(&lineage.symbols, &lineage.symbols.view());
        Rows::build_ordered(state, lineage, order)
    }

    /// [`Rows::build_state`] for the nodes of `state` in ID order.
    pub(crate) fn build_ordered(state: &GraphState, lineage: &Lineage, order: Vec<Handle>) -> Rows {
        let directed = lineage.directed;
        let names = lineage.symbols.view();
        let index = HandleIndex::new(&order, state.edge_count, state.bound);
        let ticker = Ticker::new();
        let rows = |incoming: bool| -> Direction {
            let mut off = Vec::with_capacity(order.len() + 1);
            let mut to = Vec::new();
            let mut w = Vec::new();
            off.push(0);
            for &h in &order {
                ticker.tick();
                let bucket = if incoming { state.inc(h) } else { state.out(h) };
                for a in bucket {
                    // Buckets are sorted by neighbor ID, so the indices come out ascending.
                    to.push(index.get(a.node));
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
        Rows {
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
            numbers: index,
        }
    }

    /// The index of the node with handle `h`, which must be a node of the view.
    #[inline]
    pub(crate) fn number(&self, h: Handle) -> u32 {
        self.numbers.get(h)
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

    /// Offset of `v`'s first entry in [`Rows::out_csr`].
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

    /// Index of a node ID (`NodeNotFound` if absent). `O(log n)`.
    pub(crate) fn index(&self, id: &str) -> Result<usize> {
        self.find(id).ok_or_else(|| Error::NodeNotFound(id.into()))
    }

    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.ids.binary_search_by(|x| (**x).cmp(id)).ok()
    }

    #[inline]
    pub(crate) fn id(&self, v: usize) -> Arc<str> {
        self.ids[v].clone()
    }

    /// Out-neighbors (incident nodes if undirected), ascending; a self-loop lists the node once.
    #[inline]
    pub(crate) fn out(&self, v: usize) -> &[u32] {
        &self.out_to[self.out_off[v]..self.out_off[v + 1]]
    }

    /// Weights parallel to [`Rows::out`].
    #[inline]
    pub(crate) fn out_w(&self, v: usize) -> &[u64] {
        &self.out_w[self.out_off[v]..self.out_off[v + 1]]
    }

    /// In-neighbors of a directed graph; the same as [`Rows::out`] if undirected.
    #[inline]
    pub(crate) fn inc(&self, v: usize) -> &[u32] {
        if self.directed {
            &self.in_to[self.in_off[v]..self.in_off[v + 1]]
        } else {
            self.out(v)
        }
    }

    /// Weights parallel to [`Rows::inc`].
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
        row_index(to, v).map(|i| self.out_w(u)[i])
    }

    #[inline]
    pub(crate) fn has_edge(&self, u: usize, v: usize) -> bool {
        row_index(self.out(u), v).is_some()
    }

    #[inline]
    pub(crate) fn has_self_loop(&self, v: usize) -> bool {
        self.has_edge(v, v)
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
}

/// The methods of [`Rows`] that computations and their results are made of, with a poll (more than
/// one for a long list).
impl Frozen {
    pub(crate) fn rows(&self) -> &Arc<Rows> {
        &self.rows
    }

    /// A poll for a step that reads no list.
    #[inline(always)]
    pub(crate) fn tick(&self) {
        self.ticker.tick();
    }

    /// As many polls as `steps`, for a step that takes as long as so many small ones.
    #[inline(always)]
    pub(crate) fn tick_by(&self, steps: usize) {
        self.ticker.tick_by(steps);
    }

    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.ticker.tick();
        self.rows.find(id)
    }

    pub(crate) fn index(&self, id: &str) -> Result<usize> {
        self.ticker.tick();
        self.rows.index(id)
    }

    /// Indexes of several IDs, in input order (`NodeNotFound` for the first missing one).
    pub(crate) fn indexes<S: AsRef<str>>(&self, ids: &[S]) -> Result<Vec<usize>> {
        ids.iter().map(|id| self.index(id.as_ref())).collect()
    }

    #[inline]
    pub(crate) fn id(&self, v: usize) -> Arc<str> {
        self.ticker.tick();
        self.rows.id(v)
    }

    #[inline]
    pub(crate) fn degree(&self, v: usize) -> usize {
        self.ticker.tick();
        self.rows.degree(v)
    }

    #[inline(always)]
    fn read(&self, entries: usize) {
        self.ticker.tick_by(1 + entries / 256);
    }

    #[inline]
    pub(crate) fn out(&self, v: usize) -> &[u32] {
        let list = self.rows.out(v);
        self.read(list.len());
        list
    }

    #[inline]
    pub(crate) fn inc(&self, v: usize) -> &[u32] {
        let list = self.rows.inc(v);
        self.read(list.len());
        list
    }

    #[inline]
    pub(crate) fn adj(&self, v: usize, reverse: bool) -> (&[u32], &[u64]) {
        let lists = self.rows.adj(v, reverse);
        self.read(lists.0.len());
        lists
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

    pub(crate) fn weight(&self, u: usize, v: usize) -> Option<u64> {
        self.ticker.tick();
        self.rows.weight(u, v)
    }

    #[inline]
    pub(crate) fn has_edge(&self, u: usize, v: usize) -> bool {
        self.ticker.tick();
        self.rows.has_edge(u, v)
    }

    pub(crate) fn both(&self, v: usize) -> Vec<u32> {
        let list = self.rows.both(v);
        self.read(list.len());
        list
    }
}
