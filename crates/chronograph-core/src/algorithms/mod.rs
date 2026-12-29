//! The algorithm library: static algorithms on one snapshot, in the spirit of NetworkX.
//!
//! Every function takes a [`Snapshot`] and node IDs, runs on a dense copy of the snapshot's
//! adjacency in ID order (built on first use and cached in the snapshot) and returns results
//! keyed by node ID. Conventions shared by the whole library:
//!
//! * **Determinism.** Results never depend on insertion order or hashing: nodes are processed
//!   in UTF-8 byte order of their IDs, neighbors likewise, and ties are broken by ID. Seeded
//!   algorithms take an explicit `seed` and return the same result on every platform.
//! * **Weights.** Edge weights are nonnegative integers. Algorithms built on path lengths use
//!   them by default (`weighted = true`); with `weighted = false` every edge counts 1 (hops).
//!   Distances are exact `u128` values. The Dijkstra, Bellman–Ford and Johnson functions and
//!   [`minimum_spanning_edges`] / [`maximum_spanning_edges`] read fractional or negative costs
//!   from an edge attribute instead (see [`bellman_ford_path`]).
//! * **Degrees.** Degree-based measures count incident edge ends, as most network-science
//!   libraries do: a self-loop counts twice in an undirected graph, and the degree of a node in
//!   a directed graph is its in-degree plus its out-degree.
//! * **Results.** [`NodeMap`] values iterate in ID order. Lists of nodes are sorted by ID unless
//!   the order carries meaning (paths, visit orders), and lists of groups are sorted by their
//!   sorted member lists.
//! * **Errors.** [`Error::NodeNotFound`] for unknown IDs, [`Error::RequiresDirected`] and
//!   [`Error::RequiresUndirected`] for the wrong graph kind, [`Error::NotConnected`] when a
//!   measure needs a connected (strongly connected, if directed) graph,
//!   [`Error::NoConvergence`] when an iterative method misses its tolerance and
//!   [`Error::InvalidArgument`] for invalid parameters, or for a graph without nodes where the
//!   result would be undefined.
//! * **Threads.** Closeness, harmonic and betweenness centralities (and the edge betweenness
//!   behind Girvan–Newman) split their sources into 16 fixed chunks run on scoped threads when
//!   the input is large, and combine the chunk results in order; so does [`multicommodity_flow`]
//!   with the sources of its commodities. The results are bit-identical whatever the thread
//!   count. The environment variable `CHRONOGRAPH_NUM_THREADS` (a positive integer, read once
//!   per process) caps the threads; by default the cap is
//!   [`std::thread::available_parallelism`]. Everything else runs on the calling thread.
//!
//! The repository's `docs/library.md` lists every function with its method and complexity.
//!
//! ```
//! use chronograph_core::Graph;
//! use chronograph_core::algorithms::{betweenness_centrality, diameter, shortest_path_length};
//!
//! let mut g = Graph::undirected();
//! g.add_nodes(["a", "b", "c", "d"])?;
//! g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "d", 1), ("a", "d", 5)])?;
//! let s = g.commit("ring");
//! assert_eq!(shortest_path_length(&s, "a", "d", true)?, Some(3));
//! assert_eq!(shortest_path_length(&s, "a", "d", false)?, Some(1));
//! assert_eq!(diameter(&s, true)?, 3);
//! let bc = betweenness_centrality(&s, true, true, false);
//! assert!(bc["b"] > bc["a"]);
//! # Ok::<(), chronograph_core::Error>(())
//! ```

// Graph algorithms index several parallel per-node arrays with the same node index, so
// indexed loops read more clearly here than the iterator chains this lint suggests.
#![allow(clippy::needless_range_loop)]

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::cancel::{self, Large};
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};
use crate::symbols::Handle;

mod fixed;
pub(crate) mod frozen;
pub(crate) mod parallel;
pub(crate) mod portable;
pub(crate) mod rng;
pub(crate) mod search;

mod bipartite;
mod centrality;
mod chordal;
mod classification;
mod cliques;
mod clustering;
mod cohesive;
mod coloring;
mod community;
mod components;
mod covers;
mod cuts;
mod cycles;
mod dag;
mod determinant;
mod disjoint;
mod distance;
mod feedback;
mod flow_check;
mod flows;
pub mod generators;
mod hashing;
mod isomorphism;
mod laplacian;
mod layout;
mod leiden;
mod links;
mod lowlink;
mod matching;
mod misc;
mod multicommodity;
mod operators;
pub mod ordered;
mod paths;
mod planarity;
mod polynomials;
mod potentials;
mod real;
mod social;
mod spectral;
mod stats;
mod swaps;
mod temporal;
mod traversal;
mod trees;
mod tsp;
mod walks;

pub use bipartite::*;
pub use centrality::*;
pub use chordal::*;
pub use classification::*;
pub use cliques::{
    clique_number, find_cliques, find_cliques_with_limit, max_clique, node_clique_number,
};
pub use clustering::{
    average_clustering, average_degree_connectivity, average_neighbor_degree, clustering,
    generalized_degree, rich_club_coefficient, square_clustering, transitivity, triangles,
};
pub use cohesive::*;
pub use coloring::*;
pub use community::*;
pub use components::*;
pub use covers::*;
pub use cuts::*;
pub use cycles::*;
pub use dag::*;
pub use distance::*;
pub use feedback::*;
pub use flows::{
    edge_connectivity, gomory_hu_tree, maximum_flow, maximum_flow_minimum_cut, maximum_flow_value,
    min_cost_flow, minimum_cut, minimum_edge_cut, minimum_node_cut, node_connectivity,
    stoer_wagner,
};
pub use hashing::{weisfeiler_lehman_graph_hash, weisfeiler_lehman_subgraph_hashes};
pub use isomorphism::*;
pub use layout::*;
pub use leiden::*;
pub use links::*;
pub use matching::*;
pub use misc::*;
pub use multicommodity::{
    Commodity, FlowObjective, FlowOptions, FlowParts, MulticommodityFlow, MulticommodityStats,
    RationalEdge, multicommodity_flow, multicommodity_flow_from, multicommodity_flow_with,
};
pub use operators::*;
pub use paths::*;
pub use planarity::*;
pub use polynomials::*;
pub use real::*;
pub use social::*;
pub use spectral::*;
pub use stats::*;
pub use swaps::*;
pub use temporal::*;
pub use traversal::*;
pub use trees::*;
pub use tsp::*;
pub use walks::*;

use frozen::{Frozen, Rows};

/// Values keyed by node ID, iterated in UTF-8 byte order of the IDs.
pub type NodeMap<T> = BTreeMap<Arc<str>, T>;

/// Values keyed by edge `(u, v)`; undirected edges use `u <= v`.
pub type EdgeMap<T> = BTreeMap<(Arc<str>, Arc<str>), T>;

/// A path as node IDs, from its first to its last node.
pub type Path = Vec<Arc<str>>;

/// An edge `(u, v)` in node IDs.
pub type Edge = (Arc<str>, Arc<str>);

/// A list of node IDs.
pub type Nodes = Vec<Arc<str>>;

/// The two sides of a partition of the nodes (cuts, bisections, bipartite sets).
pub type Halves = (Nodes, Nodes);

/// An edge `(u, v)` with an exact flow or capacity value.
pub type FlowEdge = (Arc<str>, Arc<str>, u128);

/// An edge `(u, v)` with a real-valued cost read from an attribute.
pub type RealEdge = (Arc<str>, Arc<str>, f64);

/// The compressed sparse rows (CSR) of one snapshot: the representation every algorithm of the
/// library runs on, for handing a graph to array libraries and accelerators without copying it
/// edge by edge. Node `i` is the `i`-th ID in UTF-8 byte order; every row lists neighbor
/// indexes in ascending order with the exact weights alongside. Built once per snapshot in
/// `O(n log n + m)` (`O((n + m) log n)` on a version that uses few of its lineage's IDs) and
/// shared by every later call (cloning is `O(1)`).
///
/// Rows of an undirected graph list both directions of every edge (a self-loop once), so the
/// incoming rows are the outgoing ones.
///
/// ```
/// use chronograph_core::Graph;
/// use chronograph_core::algorithms::compressed_adjacency;
///
/// let mut g = Graph::directed();
/// g.add_nodes(["b", "a", "c"])?;
/// g.add_edges([("a", "c", 5), ("b", "a", 2)])?;
/// let csr = compressed_adjacency(&g.commit("v1"));
/// assert_eq!(csr.ids().iter().map(|s| &**s).collect::<Vec<_>>(), ["a", "b", "c"]);
/// assert_eq!((csr.out_offsets(), csr.out_targets(), csr.out_weights()), (&[0, 1, 2, 2][..], &[2, 0][..], &[5, 2][..]));
/// assert_eq!((csr.in_offsets(), csr.in_sources()), (&[0, 1, 1, 2][..], &[1, 0][..]));
/// assert_eq!(csr.node_index("c"), Some(2));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct CompressedAdjacency {
    inner: Arc<Rows>,
}

/// The compressed adjacency of `snapshot` (see [`CompressedAdjacency`]).
pub fn compressed_adjacency(snapshot: &Snapshot) -> CompressedAdjacency {
    CompressedAdjacency {
        inner: snapshot.frozen().rows().clone(),
    }
}

impl CompressedAdjacency {
    /// Whether the snapshot is directed.
    pub fn is_directed(&self) -> bool {
        self.inner.directed
    }

    /// Node IDs by index, in UTF-8 byte order.
    pub fn ids(&self) -> &[Arc<str>] {
        &self.inner.ids
    }

    /// The index of a node ID. `O(log n)`.
    pub fn node_index(&self, id: &str) -> Option<usize> {
        self.inner.find(id)
    }

    /// Row offsets of the outgoing arcs (`n + 1` entries; node `i` owns
    /// `out_offsets()[i]..out_offsets()[i + 1]`).
    pub fn out_offsets(&self) -> &[usize] {
        self.inner.out_arrays().0
    }

    /// Targets of the outgoing arcs, ascending within each row.
    pub fn out_targets(&self) -> &[u32] {
        self.inner.out_arrays().1
    }

    /// Weights of the outgoing arcs, parallel to [`CompressedAdjacency::out_targets`].
    pub fn out_weights(&self) -> &[u64] {
        self.inner.out_arrays().2
    }

    /// Row offsets of the incoming arcs (the outgoing rows if undirected).
    pub fn in_offsets(&self) -> &[usize] {
        self.inner.in_arrays().0
    }

    /// Sources of the incoming arcs, ascending within each row.
    pub fn in_sources(&self) -> &[u32] {
        self.inner.in_arrays().1
    }

    /// Weights of the incoming arcs, parallel to [`CompressedAdjacency::in_sources`].
    pub fn in_weights(&self) -> &[u64] {
        self.inner.in_arrays().2
    }
}

/// An `f64` ordered by [`f64::total_cmp`], for heap keys.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TotalF64(pub(crate) f64);

impl Eq for TotalF64 {}

impl PartialOrd for TotalF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TotalF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Why blocks of nodes are not a partition.
enum NotPartition<'a> {
    Twice(&'a str),
    Empty(usize),
    Missing,
}

/// The number of the block of every node. The first fault is reported in the words of `text`: a
/// node that is unknown or there twice in the order of the blocks, then an empty block unless
/// `empty` allows it, then a node that is in no block.
fn block_labels<'a>(
    g: &Frozen,
    blocks: &[Vec<&'a str>],
    empty: bool,
    text: impl Fn(NotPartition<'a>) -> String,
) -> Result<Vec<usize>> {
    let fault = |f| Err(Error::InvalidArgument(text(f)));
    let mut label = vec![usize::MAX; g.n()];
    for (i, members) in blocks.iter().enumerate() {
        for &id in members {
            let v = g.index(id)?;
            if label[v] != usize::MAX {
                return fault(NotPartition::Twice(id));
            }
            label[v] = i;
        }
    }
    if let Some(i) = blocks.iter().position(Vec::is_empty).filter(|_| !empty) {
        return fault(NotPartition::Empty(i));
    }
    if label.contains(&usize::MAX) {
        return fault(NotPartition::Missing);
    }
    Ok(label)
}

pub(crate) fn same_kind(a: &Frozen, b: &Frozen) -> Result<()> {
    if a.directed == b.directed {
        Ok(())
    } else {
        Err(Error::DirectednessMismatch)
    }
}

pub(crate) fn require_directed(g: &Frozen) -> Result<()> {
    if g.directed {
        Ok(())
    } else {
        Err(Error::RequiresDirected)
    }
}

pub(crate) fn require_undirected(g: &Frozen) -> Result<()> {
    if g.directed {
        Err(Error::RequiresUndirected)
    } else {
        Ok(())
    }
}

/// `InvalidArgument` for a graph without nodes when `what` is undefined for it.
pub(crate) fn require_nodes(g: &Frozen, what: &str) -> Result<()> {
    if g.n() == 0 {
        Err(Error::InvalidArgument(format!(
            "{what} is undefined for a graph without nodes"
        )))
    } else {
        Ok(())
    }
}

pub(crate) fn not_connected(g: &Frozen) -> Error {
    Error::NotConnected(if g.directed {
        "the graph is not strongly connected".into()
    } else {
        "the graph is not connected".into()
    })
}

pub(crate) fn to_ids(g: &Frozen, nodes: impl IntoIterator<Item = usize>) -> Vec<Arc<str>> {
    nodes.into_iter().map(|v| g.id(v)).collect()
}

/// Values by node ID; of several for a node, the last one.
pub(crate) fn to_map<T: Send + 'static>(
    g: &Frozen,
    values: impl IntoIterator<Item = (usize, T)>,
) -> NodeMap<T> {
    let mut values = cancel::collect(values.into_iter().inspect(|_| g.tick()));
    // The indexes are in the order of the IDs, and it takes less time to compare them.
    if !values.is_sorted_by_key(|&(v, _)| v) {
        cancel::stable_sort_by(&mut values, |a, b| a.0.cmp(&b.0));
    }
    values.into_iter().map(|(v, x)| (g.id(v), x)).collect()
}

/// `(u, v)` in IDs, with `u <= v` for undirected graphs.
pub(crate) fn to_edge(g: &Frozen, u: usize, v: usize) -> Edge {
    if g.directed || u <= v {
        (g.id(u), g.id(v))
    } else {
        (g.id(v), g.id(u))
    }
}

/// Groups of node indexes as sorted ID lists, sorted by their member lists.
pub(crate) fn to_groups(g: &Frozen, groups: Vec<Vec<usize>>) -> Vec<Vec<Arc<str>>> {
    let mut groups: Vec<Vec<usize>> = groups
        .into_iter()
        .map(|mut c| {
            g.tick();
            cancel::sort(&mut c);
            c
        })
        .collect();
    cancel::sort(&mut groups);
    groups.into_iter().map(|c| to_ids(g, c)).collect()
}

/// `NodeNotFound` for the smallest key of `values` that is no node.
fn known<T>(g: &Frozen, values: &HashMap<String, T>) -> Result<()> {
    let unknown = values.keys().filter(|id| {
        g.tick();
        g.find(id).is_none()
    });
    match unknown.min() {
        Some(id) => Err(Error::NodeNotFound(id.clone())),
        None => Ok(()),
    }
}

/// A new root snapshot (a new lineage) with the given nodes and edges, for algorithms whose
/// result is a graph. Edges must be distinct (in either orientation if undirected).
pub(crate) fn new_snapshot(
    directed: bool,
    nodes: &[Arc<str>],
    edges: &[(Arc<str>, Arc<str>, u64)],
    message: &str,
) -> Result<Snapshot> {
    let mut graph = Graph::new(directed).draft();
    graph.add_nodes(nodes)?;
    graph.add_edges(edges.iter().map(|(u, v, w)| (u, v, *w)))?;
    Ok(graph.commit(message))
}

/// Calls `f(u, v, attrs)` for every edge with attributes, as node indexes of `g` (the tail first
/// for a directed edge; any orientation for an undirected one), in no particular order. In a
/// multigraph, once per parallel edge with that parallel edge's attributes.
/// `O(n + attributed edges)`.
pub(crate) fn for_each_attributed_edge(
    snapshot: &Snapshot,
    g: &Frozen,
    mut f: impl FnMut(usize, usize, &crate::attrs::Attrs) -> Result<()>,
) -> Result<()> {
    if snapshot.is_multigraph() {
        return for_each_parallel_edge(snapshot, g, |u, v, _, attrs| f(u, v, attrs));
    }
    let state = snapshot.state();
    if state.edge_attrs.len() == 0 {
        return Ok(());
    }
    for (owner, bucket) in state.edge_attrs.iter() {
        g.tick();
        let Some(bucket) = bucket else { continue };
        // The bucket owner is the tail of a directed edge.
        let u = g.number(owner as Handle) as usize;
        for (other, attrs) in bucket.iter() {
            f(u, g.number(*other) as usize, attrs)?;
        }
    }
    Ok(())
}

/// Calls `f(u, v, weight, attrs)` for every parallel edge of a multigraph, as node indexes of
/// `g` (orientation as in [`for_each_attributed_edge`]), in no particular order.
pub(crate) fn for_each_parallel_edge(
    snapshot: &Snapshot,
    g: &Frozen,
    mut f: impl FnMut(usize, usize, u64, &crate::attrs::Attrs) -> Result<()>,
) -> Result<()> {
    let state = snapshot.state();
    for (owner, bucket) in state.edge_attrs.iter() {
        let Some(bucket) = bucket else { continue };
        let u = g.number(owner as Handle) as usize;
        for (other, records) in bucket.iter() {
            g.tick();
            let v = g.number(*other) as usize;
            for record in records.values() {
                if let Some((weight, attrs)) = crate::multi::decode_record(record) {
                    f(u, v, weight, &attrs)?;
                }
            }
        }
    }
    Ok(())
}

fn check_probability(name: &str, x: f64) -> Result<()> {
    if (0.0..=1.0).contains(&x) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "{name} must be in [0, 1], got {x}"
        )))
    }
}

/// `LimitExceeded` unless there is memory for `bytes`, all that `what` takes at a time. An allocation that
/// fails ends the process, so an algorithm whose tables grow with the square of its input asks before it
/// starts.
fn check_memory(bytes: u128, what: std::fmt::Arguments<'_>) -> Result<()> {
    check_more_memory(0, bytes, what)
}

#[cfg(test)]
thread_local! {
    /// The bytes that [`check_more_memory`] takes for all the memory there is.
    static MEMORY: std::cell::Cell<u128> = const { std::cell::Cell::new(u128::MAX) };
}

/// [`check_memory`] for `more` bytes of something that already holds `held`.
fn check_more_memory(held: u128, more: u128, what: std::fmt::Arguments<'_>) -> Result<()> {
    let bytes = held.saturating_add(more);
    let fits = usize::try_from(more).is_ok_and(|more| {
        #[cfg(test)]
        if bytes > MEMORY.get() {
            return false;
        }
        let mut room: Vec<u8> = Vec::new();
        let fits = room.try_reserve_exact(more).is_ok();
        std::hint::black_box(room);
        fits
    });
    if fits {
        Ok(())
    } else {
        Err(no_memory(bytes, what))
    }
}

fn no_memory(bytes: u128, what: std::fmt::Arguments<'_>) -> Error {
    Error::LimitExceeded(format!(
        "{what} takes {:.1} GB, more than there is memory for",
        bytes as f64 / 1e9
    ))
}

/// A result of lists whose number can grow exponentially with the graph and is known only when all of
/// them are found.
struct Lists<T: Send + 'static> {
    lists: Large<Vec<Vec<T>>>,
    /// What the lists are, in errors.
    what: &'static str,
    /// The bytes that are held.
    held: u128,
    /// The bytes that there was memory for when it was last asked for, less those taken since.
    room: u128,
}

impl<T: Send + 'static> Lists<T> {
    /// The memory asked for at a time: asking takes longer than to add a short list.
    const STEP: u128 = 1 << 20;

    fn new(what: &'static str) -> Self {
        Lists {
            lists: Large::new(Vec::new()),
            what,
            held: 0,
            room: 0,
        }
    }

    /// `LimitExceeded` if there is no memory for `list` in addition to those before it.
    fn push(&mut self, list: Vec<T>) -> Result<()> {
        let bytes = (size_of_val(&*list) + size_of::<Vec<T>>()) as u128;
        let (count, name) = (self.lists.len() + 1, self.what);
        if bytes > self.room {
            let more = bytes.max(Self::STEP);
            check_more_memory(
                self.held,
                more,
                format_args!("a list of at least {count} {name}"),
            )?;
            self.room = more;
        }
        self.lists.try_reserve(1).map_err(|_| {
            no_memory(
                self.held + bytes,
                format_args!("a list of at least {count} {name}"),
            )
        })?;
        self.room -= bytes;
        self.held += bytes;
        self.lists.push(list);
        Ok(())
    }
}

impl Lists<usize> {
    /// The same lists in IDs.
    fn ids(self, g: &Frozen) -> Result<Vec<Vec<Arc<str>>>> {
        let mut out = Lists::new(self.what);
        out.held = self.held;
        for list in self.lists.iter() {
            out.push(to_ids(g, list.iter().copied()))?;
        }
        Ok(out.lists.into_inner())
    }
}

/// [`check_memory`] for a dense matrix with `bytes` in each cell.
fn check_dense(rows: usize, columns: usize, bytes: usize) -> Result<()> {
    check_memory(
        rows as u128 * columns as u128 * bytes as u128,
        format_args!("a dense matrix of {rows} x {columns}"),
    )
}

/// A row-major `n x n` matrix full of `value`, if there is memory for `count` of them, as many as the
/// algorithm has at a time.
fn square<T: Clone>(n: usize, value: T, count: usize) -> Result<Vec<T>> {
    check_dense(n, n, count * size_of::<T>())?;
    Ok(vec![value; n * n])
}

fn duplicate_node(node: &str) -> Error {
    Error::InvalidArgument(format!("node {node:?} appears more than once"))
}

fn node_values<T: Copy>(g: &Frozen, pairs: &[(&str, T)]) -> Result<Vec<Option<T>>> {
    let mut values = vec![None; g.n()];
    for &(node, value) in pairs {
        if values[g.index(node)?].replace(value).is_some() {
            return Err(duplicate_node(node));
        }
    }
    Ok(values)
}

fn check_positive(name: &str, x: f64) -> Result<()> {
    if x > 0.0 && x.is_finite() {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "{name} must be a positive finite number, got {x}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_node_keys_are_rejected() {
        let mut g = crate::Graph::undirected();
        g.add_node("a").unwrap();
        let s = g.commit("singleton");
        for (x, y) in [(0, 1), (1, 0)] {
            let pairs = [("a", x), ("a", y)];
            assert!(matches!(
                is_proper_coloring(&s, &pairs),
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                max_weight_clique(&s, Some(&[("a", x as u64), ("a", y as u64)])),
                Err(Error::InvalidArgument(_))
            ));
        }
        for (x, y) in [("x", "y"), ("y", "x")] {
            let labels = [("a", x), ("a", y)];
            assert!(matches!(
                harmonic_function(&s, &labels, 1, false),
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                local_and_global_consistency(&s, &labels, 0.5, 1, false),
                Err(Error::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn duplicate_layer_keys_are_rejected() {
        let mut g = crate::Graph::undirected();
        g.add_nodes(["a", "b"]).unwrap();
        let s = g.commit("two nodes");
        for (x, y) in [("a", "b"), ("b", "a")] {
            let layers = [(0, vec![x]), (1, vec![]), (0, vec![y])];
            assert!(matches!(
                multipartite_layout(&s, &layers, false, 1.0, (0.0, 0.0)),
                Err(Error::InvalidArgument(_))
            ));
        }
    }
}
