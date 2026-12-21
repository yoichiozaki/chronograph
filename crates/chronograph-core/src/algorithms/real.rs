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
//! for paths; `NaN`, `-inf` and non-numeric values are rejected. Bellman–Ford compares path
//! costs exactly (as integers counting units of the lowest set bit of any cost), so a cycle is
//! negative exactly when its costs add up to less than zero, however much rounding the float
//! sums would lose; a distance whose float sum leaves the `f64` range is an
//! [`Error::Overflow`].

use std::cmp::{Ordering, Reverse};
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

    /// The cost of arc `u -> v`, which must exist.
    fn arc(&self, g: &Frozen, u: usize, v: usize) -> f64 {
        self.out[slot(g.out(u), g.out_start(u), v)]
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

/// Exact sums of finite costs: integers counting units of `2^lsb` (see [`Scale`]).
trait Exact: Copy + Ord {
    fn zero() -> Self;
    /// `m · 2^shift`.
    fn from_parts(m: i64, shift: u32) -> Self;
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
}

impl Exact for i128 {
    fn zero() -> Self {
        0
    }
    fn from_parts(m: i64, shift: u32) -> Self {
        i128::from(m) << shift
    }
    fn add(self, other: Self) -> Self {
        self.wrapping_add(other)
    }
    fn sub(self, other: Self) -> Self {
        self.wrapping_sub(other)
    }
}

/// A two's-complement integer of `64 N` bits, least significant word first.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Wide<const N: usize>([u64; N]);

impl<const N: usize> Wide<N> {
    fn negate(self) -> Self {
        let mut out = [0u64; N];
        let mut carry = true;
        for (o, &w) in out.iter_mut().zip(&self.0) {
            let (x, c) = (!w).overflowing_add(u64::from(carry));
            *o = x;
            carry = c;
        }
        Wide(out)
    }
}

impl<const N: usize> Ord for Wide<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        // The top word carries the sign; the lower words compare as unsigned digits.
        (self.0[N - 1] as i64)
            .cmp(&(other.0[N - 1] as i64))
            .then_with(|| {
                self.0[..N - 1]
                    .iter()
                    .rev()
                    .cmp(other.0[..N - 1].iter().rev())
            })
    }
}

impl<const N: usize> PartialOrd for Wide<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Exact for Wide<N> {
    fn zero() -> Self {
        Wide([0; N])
    }
    fn from_parts(m: i64, shift: u32) -> Self {
        let mut out = [0u64; N];
        let (word, bit) = ((shift / 64) as usize, shift % 64);
        let magnitude = m.unsigned_abs();
        out[word] = magnitude << bit;
        if bit > 0 && word + 1 < N {
            out[word + 1] = magnitude >> (64 - bit);
        }
        if m < 0 { Wide(out).negate() } else { Wide(out) }
    }
    fn add(self, other: Self) -> Self {
        let mut out = [0u64; N];
        let mut carry = false;
        for (i, o) in out.iter_mut().enumerate() {
            let (x, c1) = self.0[i].overflowing_add(other.0[i]);
            let (y, c2) = x.overflowing_add(u64::from(carry));
            *o = y;
            carry = c1 || c2;
        }
        Wide(out)
    }
    fn sub(self, other: Self) -> Self {
        self.add(other.negate())
    }
}

/// Calls `f::<T>(args)` with the narrowest [`Exact`] type that holds `bits` signed bits.
macro_rules! with_exact {
    ($bits:expr, $f:ident($($arg:expr),* $(,)?)) => {
        match $bits {
            0..=128 => $f::<i128>($($arg),*),
            129..=256 => $f::<Wide<4>>($($arg),*),
            257..=1024 => $f::<Wide<16>>($($arg),*),
            _ => $f::<Wide<36>>($($arg),*),
        }
    };
}

/// A finite nonzero `x` as `m · 2^e` with an odd `m`.
fn parts(x: f64) -> (i64, i32) {
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (m, e) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), exponent - 1075)
    };
    let zeros = m.trailing_zeros();
    let m = (m >> zeros) as i64;
    (if x < 0.0 { -m } else { m }, e + zeros as i32)
}

/// Fixed point that represents sums of finite costs exactly: every finite `f64` is an integer
/// multiple of `2^lsb`, the lowest set bit of any cost, and `bits` signed bits hold the sum of
/// `terms` of them.
struct Scale {
    lsb: i32,
    bits: u32,
}

impl Scale {
    fn of(costs: &[f64], terms: u128) -> Scale {
        let (mut lsb, mut top) = (i32::MAX, i32::MIN);
        for &c in costs {
            if c != 0.0 && c.is_finite() {
                let (m, e) = parts(c);
                lsb = lsb.min(e);
                top = top.max(e + (64 - m.unsigned_abs().leading_zeros()) as i32);
            }
        }
        if lsb == i32::MAX {
            return Scale { lsb: 0, bits: 2 };
        }
        // |cost| < 2^top, so a sum of `terms` costs counts fewer than 2^(top - lsb) · terms units.
        let bits = (top - lsb) as u32 + (128 - terms.leading_zeros()) + 1;
        Scale { lsb, bits }
    }

    fn to<T: Exact>(&self, x: f64) -> T {
        if x == 0.0 {
            return T::zero();
        }
        let (m, e) = parts(x);
        T::from_parts(m, (e - self.lsb) as u32)
    }
}

/// Bound on the number of arcs in any walk the exact searches sum: a Bellman–Ford round
/// extends walks by at most `n` arcs and a negative cycle is found by round `n`.
fn walk_terms(n: usize) -> u128 {
    let n = n as u128 + 1;
    2 * n * n
}

/// Shortest-path tree: float costs along the tree from its source (`+inf` if unreached; an
/// unrepresentable sum overflows to an infinity), predecessors and reached nodes.
struct Tree {
    dist: Vec<f64>,
    pred: Vec<u32>,
    reached: Vec<bool>,
}

impl Tree {
    /// A tree whose `dist` already holds the float costs of the reached nodes.
    fn of_floats(dist: Vec<f64>, pred: Vec<u32>) -> Tree {
        let reached = dist.iter().map(|&d| d < f64::INFINITY).collect();
        Tree {
            dist,
            pred,
            reached,
        }
    }

    /// A tree from an acyclic predecessor forest: every reached node's float cost is its
    /// parent's plus the arc's cost, summed from the root as a float search would.
    fn along(g: &Frozen, costs: &Costs, pred: Vec<u32>, reached: Vec<bool>) -> Tree {
        let mut dist = vec![f64::INFINITY; g.n()];
        let mut done = vec![false; g.n()];
        let mut stack = Vec::new();
        for v in 0..g.n() {
            if !reached[v] || done[v] {
                continue;
            }
            let mut x = v;
            while !done[x] && pred[x] != NONE && stack.len() < g.n() {
                stack.push(x);
                x = pred[x] as usize;
            }
            if !done[x] {
                dist[x] = 0.0;
                done[x] = true;
            }
            while let Some(y) = stack.pop() {
                let p = pred[y] as usize;
                dist[y] = dist[p] + costs.arc(g, p, y);
                done[y] = true;
            }
        }
        Tree {
            dist,
            pred,
            reached,
        }
    }

    fn reached(&self, v: usize) -> bool {
        self.reached[v]
    }

    /// The float cost of a reached node; `Overflow` if it is not representable.
    fn length(&self, v: usize) -> Result<f64> {
        let d = self.dist[v];
        if d.is_finite() {
            Ok(d)
        } else {
            Err(Error::Overflow("distance"))
        }
    }

    fn path(&self, g: &Frozen, v: usize) -> Path {
        forest_path(g, &self.pred, v)
    }

    fn lengths(&self, g: &Frozen) -> Result<NodeMap<f64>> {
        (0..g.n())
            .filter(|&v| self.reached(v))
            .map(|v| Ok((g.id(v), self.length(v)?)))
            .collect()
    }

    fn paths(&self, g: &Frozen) -> NodeMap<Path> {
        tree_paths(g, &self.pred, &self.reached)
    }
}

/// The path from its root to every reached node of a predecessor forest.
fn tree_paths(g: &Frozen, pred: &[u32], reached: &[bool]) -> NodeMap<Path> {
    to_map(
        g,
        (0..g.n())
            .filter(|&v| reached[v])
            .map(|v| (v, forest_path(g, pred, v))),
    )
}

/// The path from its root to `v` in a predecessor forest.
fn forest_path(g: &Frozen, pred: &[u32], v: usize) -> Path {
    let mut path = vec![g.id(v)];
    let mut x = v;
    // A predecessor forest is acyclic; the bound only guards against a broken one.
    while pred[x] != NONE && path.len() <= g.n() {
        x = pred[x] as usize;
        path.push(g.id(x));
    }
    path.reverse();
    path
}

/// Dijkstra from `sources` (costs must be nonnegative), stopping at `target` once settled.
/// Ties between equal distances settle the smaller index first; a node keeps the first
/// predecessor that reached its final distance. If the float sum of finite costs overflows
/// before some node of interest (`target`, or every node) is reached, the search is repeated on
/// exact costs, so such a node is reached with an infinite float cost rather than lost.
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
    let mut lost = Vec::new();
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
            if next == f64::INFINITY && c < f64::INFINITY && dist[v] == f64::INFINITY {
                lost.push(v);
            }
            if next < dist[v] {
                dist[v] = next;
                pred[v] = u as u32;
                heap.push(Reverse((TotalF64(next), v)));
            }
        }
    }
    let missed = |v: usize| dist[v] == f64::INFINITY;
    if lost.iter().any(|&v| missed(v)) && target.is_none_or(missed) {
        let scale = Scale::of(&costs.out, walk_terms(n));
        return with_exact!(
            scale.bits,
            exact_dijkstra_tree(g, costs, &scale, sources, target)
        );
    }
    Tree::of_floats(dist, pred)
}

/// Dijkstra on exact costs (`cost(slot)` of each adjacency slot, `None` if impassable) with the
/// tie rules of [`dijkstra`]: distances (`None` if unreached) and predecessors.
fn exact_dijkstra<T: Exact>(
    g: &Frozen,
    sources: &[usize],
    target: Option<usize>,
    cost: impl Fn(usize) -> Option<T>,
) -> Labels<T> {
    let n = g.n();
    let mut dist: Vec<Option<T>> = vec![None; n];
    let mut pred = vec![NONE; n];
    let mut settled = vec![false; n];
    let mut heap = BinaryHeap::new();
    for &s in sources {
        dist[s] = Some(T::zero());
        heap.push(Reverse((T::zero(), s)));
    }
    while let Some(Reverse((d, u))) = heap.pop() {
        if settled[u] || dist[u] != Some(d) {
            continue;
        }
        settled[u] = true;
        if target == Some(u) {
            break;
        }
        let start = g.out_start(u);
        for (i, &v) in g.out(u).iter().enumerate() {
            let Some(c) = cost(start + i) else {
                continue;
            };
            let v = v as usize;
            let next = d.add(c);
            if dist[v].is_none_or(|x| next < x) {
                dist[v] = Some(next);
                pred[v] = u as u32;
                heap.push(Reverse((next, v)));
            }
        }
    }
    (dist, pred)
}

fn exact_dijkstra_tree<T: Exact>(
    g: &Frozen,
    costs: &Costs,
    scale: &Scale,
    sources: &[usize],
    target: Option<usize>,
) -> Tree {
    let (dist, pred) = exact_dijkstra::<T>(g, sources, target, |slot| {
        let c = costs.out[slot];
        (c < f64::INFINITY).then(|| scale.to(c))
    });
    let reached = dist.iter().map(Option::is_some).collect();
    Tree::along(g, costs, pred, reached)
}

/// Bellman–Ford from `sources` in rounds on exact costs (see [`Scale`]): round k relaxes the
/// arcs out of the nodes improved in round k − 1, in ID order. Without a negative cycle every
/// distance is final after n − 1 rounds. A node improved in round n or later has a predecessor
/// chain longer than the graph, so the predecessor graph then has a cycle, and in exact
/// arithmetic every cycle of the predecessor graph has negative cost (`Err` with its nodes in
/// index form). On success the tree's float costs are summed along it from its roots.
fn bellman_ford(
    g: &Frozen,
    costs: &Costs,
    sources: &[usize],
) -> std::result::Result<Tree, Vec<usize>> {
    let scale = Scale::of(&costs.out, walk_terms(g.n()));
    with_exact!(scale.bits, exact_bellman_ford(g, costs, &scale, sources))
}

fn exact_bellman_ford<T: Exact>(
    g: &Frozen,
    costs: &Costs,
    scale: &Scale,
    sources: &[usize],
) -> std::result::Result<Tree, Vec<usize>> {
    let (dist, pred) = exact_distances::<T>(g, costs, scale, sources)?;
    let reached = dist.iter().map(Option::is_some).collect();
    Ok(Tree::along(g, costs, pred, reached))
}

/// Exact distances (`None` if unreached) and predecessors.
type Labels<T> = (Vec<Option<T>>, Vec<u32>);

/// The exact labels of [`bellman_ford`].
fn exact_distances<T: Exact>(
    g: &Frozen,
    costs: &Costs,
    scale: &Scale,
    sources: &[usize],
) -> std::result::Result<Labels<T>, Vec<usize>> {
    let n = g.n();
    let mut dist: Vec<Option<T>> = vec![None; n];
    let mut pred = vec![NONE; n];
    let mut marked = vec![false; n];
    let mut current: Vec<usize> = sources.to_vec();
    current.sort_unstable();
    current.dedup();
    for &s in &current {
        dist[s] = Some(T::zero());
    }
    let mut round = 0usize;
    while !current.is_empty() {
        round += 1;
        let mut next = Vec::new();
        for &u in &current {
            let Some(d) = dist[u] else {
                continue;
            };
            for (&v, &c) in g.out(u).iter().zip(costs.out(g, u)) {
                if c == f64::INFINITY {
                    continue;
                }
                let v = v as usize;
                let candidate = d.add(scale.to(c));
                if dist[v].is_none_or(|x| candidate < x) {
                    dist[v] = Some(candidate);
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
            return Err(predecessor_cycle(&pred, &next).unwrap_or_default());
        }
        current = next;
    }
    Ok((dist, pred))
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
    tree.reached(t).then(|| tree.length(t)).transpose()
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
    Ok((tree.lengths(&g)?, tree.paths(&g)))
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
    tree.lengths(&g)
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
    tree.lengths(&g)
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
    (0..g.n())
        .map(|s| {
            Ok((
                g.id(s),
                dijkstra(&g, &costs, &[s], cutoff, None).lengths(&g)?,
            ))
        })
        .collect()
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
    tree.reached(t).then(|| tree.length(t)).transpose()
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
    Ok((tree.lengths(&g)?, tree.paths(&g)))
}

/// Costs of cheapest paths from `source` to every node it reaches (Bellman–Ford).
pub fn single_source_bellman_ford_path_length(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
) -> Result<NodeMap<f64>> {
    let (g, tree) = checked_bellman_ford(snapshot, source, weight)?;
    tree.lengths(&g)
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
        out.insert(g.id(s), tree.lengths(&g)?);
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
/// nonnegative costs). Potentials, reweighted costs and distances are exact, so reweighting
/// never merges the costs of different paths. `NegativeCycle` if the graph has one.
/// `O(nm log n)`.
pub fn johnson(snapshot: &Snapshot, weight: &str) -> Result<NodeMap<NodeMap<Path>>> {
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    let scale = Scale::of(&costs.out, walk_terms(g.n()));
    with_exact!(scale.bits, exact_johnson(&g, &costs, &scale))
}

fn exact_johnson<T: Exact>(
    g: &Frozen,
    costs: &Costs,
    scale: &Scale,
) -> Result<NodeMap<NodeMap<Path>>> {
    let all: Vec<usize> = (0..g.n()).collect();
    let (potential, _) =
        exact_distances::<T>(g, costs, scale, &all).map_err(|cycle| negative_cycle(g, cycle))?;
    let potential: Vec<T> = potential
        .into_iter()
        .map(|p| p.unwrap_or(T::zero()))
        .collect();
    // The reweighted cost of every slot: c(u, v) + p(u) - p(v) >= 0, exactly.
    let mut reduced: Vec<Option<T>> = Vec::with_capacity(costs.out.len());
    for u in 0..g.n() {
        for (&v, &c) in g.out(u).iter().zip(costs.out(g, u)) {
            reduced.push((c < f64::INFINITY).then(|| {
                scale
                    .to::<T>(c)
                    .add(potential[u])
                    .sub(potential[v as usize])
            }));
        }
    }
    Ok(to_map(
        g,
        (0..g.n()).map(|s| {
            let (dist, pred) = exact_dijkstra(g, &[s], None, |slot| reduced[slot]);
            let reached: Vec<bool> = dist.iter().map(Option::is_some).collect();
            (s, tree_paths(g, &pred, &reached))
        }),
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
        // Adding 0.0 turns -0.0 into 0.0, so equal costs tie whatever the sign of zero.
        let (x, y) = (a.2 + 0.0, b.2 + 0.0);
        let by_cost = if maximum {
            y.total_cmp(&x)
        } else {
            x.total_cmp(&y)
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
