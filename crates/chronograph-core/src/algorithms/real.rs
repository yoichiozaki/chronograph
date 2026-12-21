//! Real-valued edge costs: floating-point and negative weights read from an edge attribute.
//!
//! The rest of the library uses the graph's exact integer weights. The functions here read
//! each edge's cost from the attribute named `weight` instead (an integer or a float; an edge
//! without it costs its integer weight), so costs may be fractional or negative:
//!
//! * Dijkstra's algorithm (binary heap, ties by node ID) needs nonnegative costs and rejects a
//!   negative one with [`Error::InvalidArgument`].
//! * Bellman–Ford and Johnson's reweighting accept negative costs and report a cycle of
//!   negative total cost as [`Error::NegativeCycle`]. An undirected edge is two opposite arcs,
//!   so a negative undirected edge is itself a negative cycle, as in NetworkX.
//!
//! Distances are `f64` sums accumulated along each path from its source. Integer attributes
//! become the nearest `f64` (exact up to `2**53`); a cost of `+inf` makes an edge impassable
//! for paths; `NaN`, `-inf` and non-numeric values are rejected. With fractional costs, a cycle
//! whose total is zero only up to rounding may be reported as negative.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::{
    NodeMap, Path, RealEdge, TotalF64, for_each_attributed_edge, for_each_parallel_edge,
    require_undirected, to_map,
};
use crate::attrs::Value;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Edge costs parallel to a frozen view's out-adjacency (incidence, if undirected).
pub(crate) struct Costs {
    out: Vec<f64>,
}

impl Costs {
    /// Reads the costs of `snapshot` from the edge attribute `weight` (see the module docs).
    /// `O(n + m)` plus `O(log d)` per attributed edge.
    pub(crate) fn of(snapshot: &Snapshot, g: &Frozen, weight: &str) -> Result<Costs> {
        let mut out = Vec::with_capacity(g.entries());
        for v in 0..g.n() {
            out.extend(g.out_w(v).iter().map(|&w| w as f64));
        }
        let invalid = |u: usize, v: usize, value: &Value| {
            Error::InvalidArgument(format!(
                "edge ({:?}, {:?}): attribute {weight:?} must be an int, a float or +inf, got \
                 {value}",
                &*g.ids[u], &*g.ids[v]
            ))
        };
        if snapshot.is_multigraph() {
            // The cheapest parallel edge: its cost attribute, or its own weight without one.
            let mut set = vec![false; out.len()];
            for_each_parallel_edge(snapshot, g, |u, v, w, attrs| {
                let cost = match attrs.get(weight) {
                    Some(value) => number(value).ok_or_else(|| invalid(u, v, value))?,
                    None => w as f64,
                };
                let mut slots = vec![slot(g.out(u), g.out_start(u), v)];
                if !g.directed && u != v {
                    slots.push(slot(g.out(v), g.out_start(v), u));
                }
                for s in slots {
                    if !set[s] || cost < out[s] {
                        (out[s], set[s]) = (cost, true);
                    }
                }
                Ok(())
            })?;
            return Ok(Costs { out });
        }
        for_each_attributed_edge(snapshot, g, |u, v, attrs| {
            let Some(value) = attrs.get(weight) else {
                return Ok(());
            };
            let cost = number(value).ok_or_else(|| invalid(u, v, value))?;
            out[slot(g.out(u), g.out_start(u), v)] = cost;
            if !g.directed && u != v {
                out[slot(g.out(v), g.out_start(v), u)] = cost;
            }
            Ok(())
        })?;
        Ok(Costs { out })
    }

    /// Costs parallel to [`Frozen::out`].
    #[inline]
    fn out<'a>(&'a self, g: &Frozen, v: usize) -> &'a [f64] {
        let start = g.out_start(v);
        &self.out[start..start + g.out(v).len()]
    }

    /// The first negative cost in ID order as `(u, v, cost)`.
    fn first_negative(&self, g: &Frozen) -> Option<(usize, usize, f64)> {
        (0..g.n()).find_map(|u| {
            g.out(u)
                .iter()
                .zip(self.out(g, u))
                .find(|&(_, &c)| c < 0.0)
                .map(|(&v, &c)| (u, v as usize, c))
        })
    }
}

/// Position of neighbor `v` in an adjacency slice starting at `start`.
fn slot(adjacency: &[u32], start: usize, v: usize) -> usize {
    start
        + adjacency
            .binary_search(&(v as u32))
            .expect("an attributed edge is in the adjacency")
}

fn number(value: &Value) -> Option<f64> {
    let x = match value {
        Value::Int(i) => *i as f64,
        Value::Float(x) => *x,
        _ => return None,
    };
    (!x.is_nan() && x != f64::NEG_INFINITY).then_some(x)
}

/// Shortest-path tree: distances (`+inf` if unreached) and predecessors.
struct Tree {
    dist: Vec<f64>,
    pred: Vec<u32>,
}

impl Tree {
    fn reached(&self, v: usize) -> bool {
        self.dist[v] < f64::INFINITY
    }

    fn path(&self, g: &Frozen, v: usize) -> Path {
        let mut path = vec![g.id(v)];
        let mut x = v;
        while self.pred[x] != NONE {
            x = self.pred[x] as usize;
            path.push(g.id(x));
        }
        path.reverse();
        path
    }

    fn lengths(&self, g: &Frozen) -> NodeMap<f64> {
        to_map(
            g,
            (0..g.n())
                .filter(|&v| self.reached(v))
                .map(|v| (v, self.dist[v])),
        )
    }

    fn paths(&self, g: &Frozen) -> NodeMap<Path> {
        to_map(
            g,
            (0..g.n())
                .filter(|&v| self.reached(v))
                .map(|v| (v, self.path(g, v))),
        )
    }
}

/// Dijkstra from `sources` (costs must be nonnegative), stopping at `target` once settled.
/// Ties between equal distances settle the smaller index first; a node keeps the first
/// predecessor that reached its final distance.
fn dijkstra(
    g: &Frozen,
    costs: &Costs,
    sources: &[usize],
    cutoff: Option<f64>,
    target: Option<usize>,
) -> Tree {
    let n = g.n();
    let mut dist = vec![f64::INFINITY; n];
    let mut pred = vec![NONE; n];
    let mut settled = vec![false; n];
    let mut heap = BinaryHeap::new();
    for &s in sources {
        dist[s] = 0.0;
        heap.push(Reverse((TotalF64(0.0), s)));
    }
    while let Some(Reverse((TotalF64(d), u))) = heap.pop() {
        if settled[u] || d > dist[u] {
            continue;
        }
        settled[u] = true;
        if target == Some(u) {
            break;
        }
        for (&v, &c) in g.out(u).iter().zip(costs.out(g, u)) {
            let v = v as usize;
            let next = d + c;
            if cutoff.is_some_and(|k| next > k) {
                continue;
            }
            if next < dist[v] {
                dist[v] = next;
                pred[v] = u as u32;
                heap.push(Reverse((TotalF64(next), v)));
            }
        }
    }
    Tree { dist, pred }
}

/// Bellman–Ford from `sources` in rounds: round k relaxes the arcs out of the nodes improved
/// in round k − 1, in ID order. Without a negative cycle every distance is final after n − 1
/// rounds. If nodes still improve in round n or later, a cycle of negative cost is reachable;
/// every cycle of the predecessor graph has negative cost, so the predecessor graph is
/// searched for one after each further round (`Err` with its nodes in index form).
fn bellman_ford(
    g: &Frozen,
    costs: &Costs,
    sources: &[usize],
) -> std::result::Result<Tree, Vec<usize>> {
    let n = g.n();
    let mut dist = vec![f64::INFINITY; n];
    let mut pred = vec![NONE; n];
    let mut marked = vec![false; n];
    let mut current: Vec<usize> = sources.to_vec();
    current.sort_unstable();
    current.dedup();
    for &s in &current {
        dist[s] = 0.0;
    }
    let mut round = 0usize;
    while !current.is_empty() {
        round += 1;
        let mut next = Vec::new();
        for &u in &current {
            let d = dist[u];
            for (&v, &c) in g.out(u).iter().zip(costs.out(g, u)) {
                let v = v as usize;
                let candidate = d + c;
                if candidate < dist[v] {
                    dist[v] = candidate;
                    pred[v] = u as u32;
                    if !marked[v] {
                        marked[v] = true;
                        next.push(v);
                    }
                }
            }
        }
        for &v in &next {
            marked[v] = false;
        }
        next.sort_unstable();
        if round >= n && !next.is_empty() {
            if let Some(cycle) = predecessor_cycle(&pred, &next) {
                return Err(cycle);
            }
            if round > 3 * n {
                return Err(classic_cycle(g, costs, sources));
            }
        }
        current = next;
    }
    Ok(Tree { dist, pred })
}

/// A cycle of the predecessor graph through the predecessor chain of one of `starts`, as
/// `[x, ..., x]` in arc order.
fn predecessor_cycle(pred: &[u32], starts: &[usize]) -> Option<Vec<usize>> {
    let mut stamp = vec![usize::MAX; pred.len()];
    for (k, &start) in starts.iter().enumerate() {
        let mut x = start;
        loop {
            if stamp[x] == k {
                return Some(cycle_through(pred, x));
            }
            if stamp[x] != usize::MAX {
                break;
            }
            stamp[x] = k;
            if pred[x] == NONE {
                break;
            }
            x = pred[x] as usize;
        }
    }
    None
}

/// The predecessor cycle through `x`, in arc order, starting and ending at its smallest index.
fn cycle_through(pred: &[u32], x: usize) -> Vec<usize> {
    let mut back = vec![x];
    let mut y = pred[x] as usize;
    while y != x {
        back.push(y);
        y = pred[y] as usize;
    }
    back.reverse();
    let first = (0..back.len())
        .min_by_key(|&i| back[i])
        .expect("a cycle has nodes");
    back.rotate_left(first);
    back.push(back[0]);
    back
}

/// Textbook Bellman–Ford (n full passes over the reachable arcs) followed by n steps back from
/// a node relaxed in the last pass, which then lies on a negative cycle. Fallback for
/// [`bellman_ford`]; only called when a negative cycle is known to be reachable.
fn classic_cycle(g: &Frozen, costs: &Costs, sources: &[usize]) -> Vec<usize> {
    let n = g.n();
    let mut dist = vec![f64::INFINITY; n];
    let mut pred = vec![NONE; n];
    for &s in sources {
        dist[s] = 0.0;
    }
    let mut last = NONE as usize;
    for _ in 0..n {
        last = NONE as usize;
        for u in 0..n {
            if dist[u] == f64::INFINITY {
                continue;
            }
            for (&v, &c) in g.out(u).iter().zip(costs.out(g, u)) {
                let v = v as usize;
                if dist[u] + c < dist[v] {
                    dist[v] = dist[u] + c;
                    pred[v] = u as u32;
                    last = v;
                }
            }
        }
    }
    let mut x = last;
    for _ in 0..n {
        x = pred[x] as usize;
    }
    cycle_through(&pred, x)
}

fn negative_cycle(g: &Frozen, cycle: Vec<usize>) -> Error {
    Error::NegativeCycle(cycle.into_iter().map(|v| g.ids[v].to_string()).collect())
}

fn require_nonnegative(g: &Frozen, costs: &Costs, weight: &str) -> Result<()> {
    match costs.first_negative(g) {
        None => Ok(()),
        Some((u, v, c)) => Err(Error::InvalidArgument(format!(
            "Dijkstra's algorithm needs nonnegative costs, but edge ({:?}, {:?}) has {weight:?} \
             = {c}; use the Bellman–Ford functions",
            &*g.ids[u], &*g.ids[v]
        ))),
    }
}

fn check_cutoff(cutoff: Option<f64>) -> Result<()> {
    match cutoff {
        Some(k) if k.is_nan() => Err(Error::InvalidArgument("cutoff must not be NaN".into())),
        _ => Ok(()),
    }
}

/// Dijkstra tree from `sources` after validating the costs.
fn checked_dijkstra(
    snapshot: &Snapshot,
    sources: &[&str],
    weight: &str,
    cutoff: Option<f64>,
    target: Option<&str>,
) -> Result<(Arc<Frozen>, Tree)> {
    check_cutoff(cutoff)?;
    let g = snapshot.frozen();
    let starts = g.indexes(sources)?;
    let target = target.map(|t| g.index(t)).transpose()?;
    let costs = Costs::of(snapshot, &g, weight)?;
    require_nonnegative(&g, &costs, weight)?;
    let tree = dijkstra(&g, &costs, &starts, cutoff, target);
    Ok((g, tree))
}

/// Bellman–Ford tree from `source` (`NegativeCycle` if a negative cycle is reachable from it).
fn checked_bellman_ford(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
) -> Result<(Arc<Frozen>, Tree)> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    let costs = Costs::of(snapshot, &g, weight)?;
    let tree = bellman_ford(&g, &costs, &[s]).map_err(|cycle| negative_cycle(&g, cycle))?;
    Ok((g, tree))
}

/// A cheapest path `source → target` under the costs in attribute `weight` (Dijkstra; costs
/// must be nonnegative), `None` if `target` is unreachable. `O(m log n)`.
pub fn dijkstra_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weight: &str,
) -> Result<Option<Path>> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, None, Some(target))?;
    let t = g.index(target)?;
    Ok(tree.reached(t).then(|| tree.path(&g, t)))
}

/// Cost of a cheapest path `source → target` (Dijkstra), `None` if unreachable.
pub fn dijkstra_path_length(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weight: &str,
) -> Result<Option<f64>> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, None, Some(target))?;
    let t = g.index(target)?;
    Ok(tree.reached(t).then_some(tree.dist[t]))
}

/// Costs and cheapest paths from `source` to every node it reaches with cost at most `cutoff`
/// (Dijkstra).
pub fn single_source_dijkstra(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
    cutoff: Option<f64>,
) -> Result<(NodeMap<f64>, NodeMap<Path>)> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, cutoff, None)?;
    Ok((tree.lengths(&g), tree.paths(&g)))
}

/// Costs of cheapest paths from `source` to every node it reaches with cost at most `cutoff`
/// (Dijkstra).
pub fn single_source_dijkstra_path_length(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
    cutoff: Option<f64>,
) -> Result<NodeMap<f64>> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, cutoff, None)?;
    Ok(tree.lengths(&g))
}

/// Cost from the nearest of `sources` to every node they reach with cost at most `cutoff`
/// (Dijkstra). `InvalidArgument` if `sources` is empty.
pub fn multi_source_dijkstra_path_length(
    snapshot: &Snapshot,
    sources: &[&str],
    weight: &str,
    cutoff: Option<f64>,
) -> Result<NodeMap<f64>> {
    if sources.is_empty() {
        return Err(Error::InvalidArgument("sources must not be empty".into()));
    }
    let (g, tree) = checked_dijkstra(snapshot, sources, weight, cutoff, None)?;
    Ok(tree.lengths(&g))
}

/// Costs of cheapest paths between all pairs, up to `cutoff` (Dijkstra from every node).
/// `O(n m log n)`.
pub fn all_pairs_dijkstra_path_length(
    snapshot: &Snapshot,
    weight: &str,
    cutoff: Option<f64>,
) -> Result<NodeMap<NodeMap<f64>>> {
    check_cutoff(cutoff)?;
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    require_nonnegative(&g, &costs, weight)?;
    Ok(to_map(
        &g,
        (0..g.n()).map(|s| (s, dijkstra(&g, &costs, &[s], cutoff, None).lengths(&g))),
    ))
}

/// A cheapest path `source → target` under costs that may be negative (Bellman–Ford), `None`
/// if unreachable; `NegativeCycle` if a negative cycle is reachable from `source`. `O(nm)`.
pub fn bellman_ford_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weight: &str,
) -> Result<Option<Path>> {
    let t = target_index(snapshot, source, target)?;
    let (g, tree) = checked_bellman_ford(snapshot, source, weight)?;
    Ok(tree.reached(t).then(|| tree.path(&g, t)))
}

/// Cost of a cheapest path `source → target` (Bellman–Ford), `None` if unreachable.
pub fn bellman_ford_path_length(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weight: &str,
) -> Result<Option<f64>> {
    let t = target_index(snapshot, source, target)?;
    let (_, tree) = checked_bellman_ford(snapshot, source, weight)?;
    Ok(tree.reached(t).then_some(tree.dist[t]))
}

/// Index of `target`, after checking that `source` exists (errors in argument order).
fn target_index(snapshot: &Snapshot, source: &str, target: &str) -> Result<usize> {
    let g = snapshot.frozen();
    g.index(source)?;
    g.index(target)
}

/// Costs and cheapest paths from `source` to every node it reaches (Bellman–Ford).
pub fn single_source_bellman_ford(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
) -> Result<(NodeMap<f64>, NodeMap<Path>)> {
    let (g, tree) = checked_bellman_ford(snapshot, source, weight)?;
    Ok((tree.lengths(&g), tree.paths(&g)))
}

/// Costs of cheapest paths from `source` to every node it reaches (Bellman–Ford).
pub fn single_source_bellman_ford_path_length(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
) -> Result<NodeMap<f64>> {
    let (g, tree) = checked_bellman_ford(snapshot, source, weight)?;
    Ok(tree.lengths(&g))
}

/// Costs of cheapest paths between all pairs (Bellman–Ford from every node); `NegativeCycle`
/// if the graph has a negative cycle. `O(n² m)` in the worst case; prefer [`johnson`] for
/// paths on large graphs.
pub fn all_pairs_bellman_ford_path_length(
    snapshot: &Snapshot,
    weight: &str,
) -> Result<NodeMap<NodeMap<f64>>> {
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    let mut out = NodeMap::new();
    for s in 0..g.n() {
        let tree = bellman_ford(&g, &costs, &[s]).map_err(|cycle| negative_cycle(&g, cycle))?;
        out.insert(g.id(s), tree.lengths(&g));
    }
    Ok(out)
}

/// Whether the graph has a cycle of negative total cost anywhere (Bellman–Ford from every
/// node at once).
pub fn negative_edge_cycle(snapshot: &Snapshot, weight: &str) -> Result<bool> {
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    let all: Vec<usize> = (0..g.n()).collect();
    Ok(bellman_ford(&g, &costs, &all).is_err())
}

/// A cycle of negative total cost reachable from `source`, as `[x, ..., x]` in arc order
/// starting at its smallest node ID, or `None` if there is none.
pub fn find_negative_cycle(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
) -> Result<Option<Path>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    let costs = Costs::of(snapshot, &g, weight)?;
    Ok(bellman_ford(&g, &costs, &[s])
        .err()
        .map(|cycle| cycle.into_iter().map(|v| g.id(v)).collect()))
}

/// Cheapest paths between all pairs under costs that may be negative (Johnson: one
/// Bellman–Ford pass for node potentials, then Dijkstra from every node on the reweighted,
/// nonnegative costs). `NegativeCycle` if the graph has one. `O(nm log n)`.
pub fn johnson(snapshot: &Snapshot, weight: &str) -> Result<NodeMap<NodeMap<Path>>> {
    let g = snapshot.frozen();
    let mut costs = Costs::of(snapshot, &g, weight)?;
    let all: Vec<usize> = (0..g.n()).collect();
    let potential = bellman_ford(&g, &costs, &all)
        .map_err(|cycle| negative_cycle(&g, cycle))?
        .dist;
    for u in 0..g.n() {
        let start = g.out_start(u);
        for (i, &v) in g.out(u).iter().enumerate() {
            // Nonnegative in exact arithmetic; rounding may leave a tiny negative remainder.
            let c = &mut costs.out[start + i];
            *c = (*c + potential[u] - potential[v as usize]).max(0.0);
        }
    }
    Ok(to_map(
        &g,
        (0..g.n()).map(|s| (s, dijkstra(&g, &costs, &[s], None, None).paths(&g))),
    ))
}

/// A minimum spanning forest of an undirected graph under the costs in attribute `weight`
/// (Kruskal on ascending costs, ties by `(u, v)` ID order; self-loops ignored), as
/// `(u, v, cost)` with `u <= v`, sorted by `(u, v)`.
pub fn minimum_spanning_edges(snapshot: &Snapshot, weight: &str) -> Result<Vec<RealEdge>> {
    spanning(snapshot, weight, false)
}

/// A maximum spanning forest under the costs in attribute `weight` (Kruskal on descending
/// costs, ties by `(u, v)` ID order), as for [`minimum_spanning_edges`].
pub fn maximum_spanning_edges(snapshot: &Snapshot, weight: &str) -> Result<Vec<RealEdge>> {
    spanning(snapshot, weight, true)
}

fn spanning(snapshot: &Snapshot, weight: &str, maximum: bool) -> Result<Vec<RealEdge>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let costs = Costs::of(snapshot, &g, weight)?;
    let mut edges: Vec<(usize, usize, f64)> = Vec::with_capacity(g.edges);
    for u in 0..g.n() {
        for (&v, &c) in g.out(u).iter().zip(costs.out(&g, u)) {
            if u < v as usize {
                edges.push((u, v as usize, c));
            }
        }
    }
    edges.sort_by(|a, b| {
        let by_cost = if maximum {
            b.2.total_cmp(&a.2)
        } else {
            a.2.total_cmp(&b.2)
        };
        by_cost.then((a.0, a.1).cmp(&(b.0, b.1)))
    });
    let mut parent: Vec<usize> = (0..g.n()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut chosen = Vec::new();
    for (u, v, c) in edges {
        let (a, b) = (find(&mut parent, u), find(&mut parent, v));
        if a != b {
            parent[a.max(b)] = a.min(b);
            chosen.push((u, v, c));
        }
    }
    chosen.sort_by_key(|&(u, v, _)| (u, v));
    Ok(chosen
        .into_iter()
        .map(|(u, v, c)| (g.id(u), g.id(v), c))
        .collect())
}
