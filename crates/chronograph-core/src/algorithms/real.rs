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
//! Distances are reported as `f64`, added up along each path from its source as Python would:
//! whole-number costs exactly and rounded once, others as floats. A cost of `+inf` makes an edge
//! impassable for paths; `NaN`, `-inf` and non-numeric values are rejected. A distance that leaves
//! the `f64` range (once a path has a cost with a fraction, at any point from there on) is an
//! [`Error::Overflow`].
//!
//! Integer attributes and weights are 64 bits wide and stay exact, also beyond `2^53`, where
//! floats skip integers: a cost is kept as the nearest `f64` and what rounding took from it.
//! Bellman–Ford and Johnson compare path costs exactly (as integers counting units of the lowest
//! set bit of any cost, see [`fixed`](super::fixed)), so a cycle is negative exactly when its
//! costs add up to less than zero, however much rounding the float sums would lose. Dijkstra's
//! algorithm compares exact costs, too, if the whole numbers along a path can add up to more than
//! `2^53`, and float sums otherwise: those hold every sum of whole numbers. The spanning forests
//! and the choice of the cheapest parallel edge compare single costs, exactly.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::components::{check_pairs, path_ids};
use super::disjoint::Dsu;
use super::fixed::{Exact, Scale, with_exact};
use super::frozen::{Frozen, NONE};
use super::{
    NodeMap, Path, PathRows, RealEdge, TotalF64, for_each_attributed_edge, for_each_parallel_edge,
    require_undirected, to_map,
};
use crate::attrs::Value;
use crate::bigint::BigInt;
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::rational::Rational;

/// Floats represent every integer up to `2^53`.
const WHOLE_FLOATS: u64 = 1 << 53;

/// One cost: its exact value is `float + rest`. Costs order by value.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
struct Cost {
    /// The nearest float.
    float: f64,
    /// What rounding took from an integer beyond `2^53` (at most `2^10`), 0 for every other cost.
    rest: i16,
}

impl Cost {
    /// A 64-bit integer, signed or not.
    fn integer(x: i128) -> Cost {
        let float = x as f64;
        Cost {
            float,
            rest: (x - float as i128) as i16,
        }
    }

    fn passable(self) -> bool {
        self.float < f64::INFINITY
    }

    fn is_whole(self) -> bool {
        self.float.trunc() == self.float
    }
}

/// The highest cost of the paths that a Dijkstra search follows: a float, an integer of any size,
/// which is compared as it is and not as the nearest float, or no limit (the default). The sources
/// are always reached, also with a negative limit.
#[derive(Clone, Debug, Default)]
pub struct Cutoff(Limit);

#[derive(Clone, Debug, Default)]
enum Limit {
    #[default]
    Unlimited,
    Float(f64),
    Integer(BigInt),
}

impl From<Option<f64>> for Cutoff {
    fn from(cutoff: Option<f64>) -> Cutoff {
        Cutoff(cutoff.map_or(Limit::Unlimited, Limit::Float))
    }
}

impl From<BigInt> for Cutoff {
    fn from(cutoff: BigInt) -> Cutoff {
        Cutoff(Limit::Integer(cutoff))
    }
}

impl Cutoff {
    fn check(&self) -> Result<()> {
        match self.0 {
            Limit::Float(k) if k.is_nan() => {
                Err(Error::InvalidArgument("cutoff must not be NaN".into()))
            }
            _ => Ok(()),
        }
    }

    fn is_unlimited(&self) -> bool {
        matches!(self.0, Limit::Unlimited)
    }

    /// The largest float that is not above the limit.
    fn float(&self) -> f64 {
        match &self.0 {
            Limit::Unlimited => f64::INFINITY,
            Limit::Float(k) => *k,
            Limit::Integer(k) => {
                let nearest = k.to_f64();
                let above = match Rational::from_f64(nearest) {
                    Some(nearest) => nearest.numer() > k,
                    None => nearest > 0.0,
                };
                if above { nearest.next_down() } else { nearest }
            }
        }
    }

    /// The limit in units of `scale`, `None` if no sum is above it.
    fn exact<T: Exact>(&self, scale: &Scale) -> Option<T> {
        match &self.0 {
            Limit::Unlimited => None,
            Limit::Float(k) => scale.floor(*k),
            Limit::Integer(k) => scale.floor_integer(k),
        }
    }
}

/// Edge costs parallel to a frozen view's out-adjacency (incidence, if undirected).
pub(crate) struct Costs {
    /// [`Cost::float`] of every slot.
    float: Vec<f64>,
    /// [`Cost::rest`] of every slot, empty while all of them are 0.
    rest: Vec<i16>,
    /// Whole numbers can add up to more along a path than floats hold exactly.
    large_integers: bool,
}

impl Costs {
    /// Reads the costs of `snapshot` from the edge attribute `weight` (see the module docs).
    /// `O(n + m)` plus `O(log d)` per attributed edge.
    pub(crate) fn of(snapshot: &Snapshot, g: &Frozen, weight: &str) -> Result<Costs> {
        let mut out = Costs {
            float: Vec::with_capacity(g.entries()),
            rest: Vec::new(),
            large_integers: false,
        };
        for v in 0..g.n() {
            out.float.extend(g.out_w(v).iter().map(|&w| w as f64));
        }
        // The weights that a float does not hold; `set` completes them.
        for v in 0..g.n() {
            for (i, &w) in g.out_w(v).iter().enumerate() {
                if w > WHOLE_FLOATS {
                    out.set(g.out_start(v) + i, Cost::integer(i128::from(w)));
                }
            }
        }
        // The walks follow the order of insertion: the least invalid edge in ID order is known
        // at their end, with the least of the values of parallel edges.
        let mut invalid: Option<((usize, usize), String)> = None;
        let mut report = |u: usize, v: usize, value: &Value| {
            let edge = if g.directed {
                (u, v)
            } else {
                (u.min(v), u.max(v))
            };
            if invalid.as_ref().is_none_or(|(least, _)| edge <= *least) {
                let found = (edge, value.to_string());
                if invalid.as_ref().is_none_or(|least| found < *least) {
                    invalid = Some(found);
                }
            }
        };
        if snapshot.is_multigraph() {
            // The cheapest parallel edge: its cost attribute, or its own weight without one.
            let mut set = vec![false; out.float.len()];
            for_each_parallel_edge(snapshot, g, |u, v, w, attrs| {
                let cost = match attrs.get(weight) {
                    Some(value) => match number(value) {
                        Some(cost) => cost,
                        None => {
                            report(u, v, value);
                            return Ok(());
                        }
                    },
                    None => Cost::integer(i128::from(w)),
                };
                let mut slots = vec![slot(g.out(u), g.out_start(u), v)];
                if !g.directed && u != v {
                    slots.push(slot(g.out(v), g.out_start(v), u));
                }
                for s in slots {
                    if !set[s] || cost < out.get(s) {
                        out.set(s, cost);
                        set[s] = true;
                    }
                }
                Ok(())
            })?;
        } else {
            for_each_attributed_edge(snapshot, g, |u, v, attrs| {
                let Some(value) = attrs.get(weight) else {
                    return Ok(());
                };
                let Some(cost) = number(value) else {
                    report(u, v, value);
                    return Ok(());
                };
                out.set(slot(g.out(u), g.out_start(u), v), cost);
                if !g.directed && u != v {
                    out.set(slot(g.out(v), g.out_start(v), u), cost);
                }
                Ok(())
            })?;
        }
        if let Some(((u, v), value)) = invalid {
            return Err(Error::InvalidArgument(format!(
                "edge ({:?}, {:?}): attribute {weight:?} must be an int, a float or +inf, got \
                 {value}",
                &*g.ids[u], &*g.ids[v]
            )));
        }
        // Every float from 2^52 on is a whole number, so this bounds the other sums, too.
        let whole = out
            .float
            .iter()
            .filter(|c| c.is_finite() && c.trunc() == **c);
        let largest = whole.fold(0.0f64, |m, c| m.max(c.abs()));
        out.large_integers = largest * g.n() as f64 > WHOLE_FLOATS as f64;
        Ok(out)
    }

    fn set(&mut self, slot: usize, cost: Cost) {
        self.float[slot] = cost.float;
        if cost.rest != 0 && self.rest.is_empty() {
            self.rest = vec![0; self.float.len()];
        }
        if let Some(rest) = self.rest.get_mut(slot) {
            *rest = cost.rest;
        }
    }

    #[inline]
    fn get(&self, slot: usize) -> Cost {
        Cost {
            float: self.float[slot],
            rest: self.rest.get(slot).copied().unwrap_or(0),
        }
    }

    /// The float costs parallel to [`Frozen::out`].
    #[inline]
    fn out<'a>(&'a self, g: &Frozen, v: usize) -> &'a [f64] {
        let start = g.out_start(v);
        &self.float[start..start + g.out(v).len()]
    }

    /// The cost of arc `u -> v`, which must exist.
    fn arc(&self, g: &Frozen, u: usize, v: usize) -> Cost {
        self.get(slot(g.out(u), g.out_start(u), v))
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

    /// The scale that holds the exact cost of every walk the searches sum.
    fn scale(&self, g: &Frozen) -> Scale {
        let rests = self.rest.iter().map(|&r| f64::from(r));
        Scale::of(self.float.iter().copied().chain(rests), walk_terms(g.n()))
    }

    /// The exact cost of a slot in units of `scale`, `None` if it is impassable.
    #[inline]
    fn exact<T: Exact>(&self, scale: &Scale, slot: usize) -> Option<T> {
        let cost = self.get(slot);
        cost.passable().then(|| {
            let float = scale.to::<T>(cost.float);
            if cost.rest == 0 {
                float
            } else {
                float.add(scale.to(f64::from(cost.rest)))
            }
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

fn number(value: &Value) -> Option<Cost> {
    match value {
        Value::Int(i) => Some(Cost::integer(i128::from(*i))),
        Value::Float(x) => {
            (!x.is_nan() && *x != f64::NEG_INFINITY).then_some(Cost { float: *x, rest: 0 })
        }
        _ => None,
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

    /// A tree from an acyclic predecessor forest and its exact costs in units of `scale`: every
    /// reached node's float cost is its parent's plus the arc's cost, summed from the root as
    /// Python would. Whole numbers add up exactly, so their sum is the exact cost, rounded once;
    /// from the first other cost on, the sum is a float.
    fn along<T: Exact>(g: &Frozen, costs: &Costs, scale: &Scale, labels: Labels<T>) -> Tree {
        let (exact, pred) = labels;
        let reached: Vec<bool> = exact.iter().map(Option::is_some).collect();
        let mut dist = vec![f64::INFINITY; g.n()];
        let mut whole = vec![false; g.n()];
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
                (dist[x], whole[x]) = (0.0, true);
                done[x] = true;
            }
            while let Some(y) = stack.pop() {
                let p = pred[y] as usize;
                let cost = costs.arc(g, p, y);
                whole[y] = whole[p] && cost.is_whole();
                dist[y] = match exact[y] {
                    Some(sum) if whole[y] => scale.whole_to_f64(sum),
                    _ => dist[p] + cost.float,
                };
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

    /// How many nodes are reached.
    fn count(&self) -> usize {
        self.reached.iter().filter(|&&r| r).count()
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
    g.tick_by(path.len() / 16);
    path.reverse();
    path
}

/// Dijkstra from `sources` (costs must be nonnegative), stopping at `target` once settled.
/// Ties between equal distances settle the smaller index first; a node keeps the first
/// predecessor that reached its final distance. Costs too large for float sums (see
/// [`Costs::large_integers`]) are compared exactly, so that a node whose float cost overflows is
/// reached with an infinite one rather than lost.
fn dijkstra(
    g: &Frozen,
    costs: &Costs,
    sources: &[usize],
    cutoff: &Cutoff,
    target: Option<usize>,
) -> Tree {
    if costs.large_integers {
        return exact_search(g, costs, sources, cutoff, target);
    }
    let n = g.n();
    let limit = cutoff.float();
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
            if next > limit {
                continue;
            }
            if next < dist[v] {
                dist[v] = next;
                pred[v] = u as u32;
                heap.push(Reverse((TotalF64(next), v)));
            }
        }
    }
    Tree::of_floats(dist, pred)
}

/// [`dijkstra`] on exact costs.
fn exact_search(
    g: &Frozen,
    costs: &Costs,
    sources: &[usize],
    cutoff: &Cutoff,
    target: Option<usize>,
) -> Tree {
    let scale = costs.scale(g);
    with_exact!(
        scale.bits,
        exact_dijkstra_tree(g, costs, &scale, sources, cutoff, target)
    )
}

/// Dijkstra on exact costs (`cost(slot)` of each adjacency slot, `None` if impassable) with the
/// tie rules of [`dijkstra`], up to `limit`: distances (`None` if unreached) and predecessors.
fn exact_dijkstra<T: Exact>(
    g: &Frozen,
    sources: &[usize],
    limit: Option<T>,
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
            if limit.is_some_and(|l| next > l) {
                continue;
            }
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
    cutoff: &Cutoff,
    target: Option<usize>,
) -> Tree {
    let limit = cutoff.exact::<T>(scale);
    let cost = |slot: usize| costs.exact(scale, slot);
    let labels = exact_dijkstra::<T>(g, sources, limit, target, cost);
    Tree::along(g, costs, scale, labels)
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
    let scale = costs.scale(g);
    with_exact!(scale.bits, exact_bellman_ford(g, costs, &scale, sources))
}

fn exact_bellman_ford<T: Exact>(
    g: &Frozen,
    costs: &Costs,
    scale: &Scale,
    sources: &[usize],
) -> std::result::Result<Tree, Vec<usize>> {
    let labels = exact_distances::<T>(g, costs, scale, sources)?;
    Ok(Tree::along(g, costs, scale, labels))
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
            let start = g.out_start(u);
            for (i, &v) in g.out(u).iter().enumerate() {
                let Some(c) = costs.exact::<T>(scale, start + i) else {
                    continue;
                };
                let v = v as usize;
                let candidate = d.add(c);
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

/// Dijkstra tree from `sources` after validating the costs.
fn checked_dijkstra(
    snapshot: &Snapshot,
    sources: &[&str],
    weight: &str,
    cutoff: &Cutoff,
    target: Option<&str>,
) -> Result<(Frozen, Tree)> {
    cutoff.check()?;
    let g = snapshot.frozen();
    let starts = g.indexes(sources)?;
    let target = target.map(|t| g.index(t)).transpose()?;
    let costs = Costs::of(snapshot, &g, weight)?;
    require_nonnegative(&g, &costs, weight)?;
    let tree = dijkstra(&g, &costs, &starts, cutoff, target);
    Ok((g, tree))
}

/// Bellman–Ford tree from `source` (`NegativeCycle` if a negative cycle is reachable from it).
fn checked_bellman_ford(snapshot: &Snapshot, source: &str, weight: &str) -> Result<(Frozen, Tree)> {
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
    let (g, tree) = checked_dijkstra(
        snapshot,
        &[source],
        weight,
        &Cutoff::default(),
        Some(target),
    )?;
    let t = g.index(target)?;
    Ok(tree.reached(t).then(|| tree.path(&g, t)))
}

/// The costs of all edges, as the functions of this module read them from the attribute `weight`,
/// parallel to the entries of the [`super::CompressedAdjacency`]: to its outgoing arcs or, if `incoming`,
/// to its incoming ones. An integer that a float does not hold is rounded.
///
/// ```
/// use chronograph_core::algorithms::{arc_values, compressed_adjacency};
/// use chronograph_core::Graph;
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edge_with_attrs("a", "c", 1, [("km", 2.5.into())])?;
/// g.add_edge_with_attrs("b", "a", 1, [("km", 0.5.into())])?;
/// g.add_edge("b", "c", 4)?;
/// let v1 = g.commit("v1");
/// assert_eq!(compressed_adjacency(&v1).out_targets(), [2, 0, 2]);
/// assert_eq!(arc_values(&v1, "km", false)?, [2.5, 0.5, 4.0]);
/// assert_eq!(arc_values(&v1, "km", true)?, [0.5, 2.5, 4.0]); // b -> a, a -> c, b -> c
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn arc_values(snapshot: &Snapshot, weight: &str, incoming: bool) -> Result<Vec<f64>> {
    let g = snapshot.frozen();
    let values = Costs::of(snapshot, &g, weight)?.float;
    if !incoming || !g.directed {
        return Ok(values);
    }
    // The arcs into a node come in the order of their sources, as its row has them.
    let (rows, ticker) = (g.rows(), Ticker::new());
    let mut next = rows.in_arrays().0.to_vec();
    let mut out = vec![0.0; values.len()];
    for (&v, value) in rows.out_arrays().1.iter().zip(values) {
        ticker.tick();
        let at = &mut next[v as usize];
        out[*at] = value;
        *at += 1;
    }
    Ok(out)
}

/// Cost of a cheapest path `source → target` (Dijkstra), `None` if unreachable.
pub fn dijkstra_path_length(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weight: &str,
) -> Result<Option<f64>> {
    let (g, tree) = checked_dijkstra(
        snapshot,
        &[source],
        weight,
        &Cutoff::default(),
        Some(target),
    )?;
    let t = g.index(target)?;
    tree.reached(t).then(|| tree.length(t)).transpose()
}

/// Costs and cheapest paths from `source` to every node it reaches with cost at most `cutoff`
/// (Dijkstra), and to itself with any `cutoff`. `O(m log n)` plus the total length of the paths.
pub fn single_source_dijkstra(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
    cutoff: impl Into<Cutoff>,
) -> Result<(NodeMap<f64>, NodeMap<Path>)> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, &cutoff.into(), None)?;
    Ok((tree.lengths(&g)?, tree.paths(&g)))
}

/// Costs of cheapest paths from `source` to every node it reaches with cost at most `cutoff`
/// (Dijkstra), and to itself with any `cutoff`.
pub fn single_source_dijkstra_path_length(
    snapshot: &Snapshot,
    source: &str,
    weight: &str,
    cutoff: impl Into<Cutoff>,
) -> Result<NodeMap<f64>> {
    let (g, tree) = checked_dijkstra(snapshot, &[source], weight, &cutoff.into(), None)?;
    tree.lengths(&g)
}

/// Cost from the nearest of `sources` to every node they reach with cost at most `cutoff`
/// (Dijkstra), and to themselves with any `cutoff`. `InvalidArgument` if `sources` is empty.
pub fn multi_source_dijkstra_path_length(
    snapshot: &Snapshot,
    sources: &[&str],
    weight: &str,
    cutoff: impl Into<Cutoff>,
) -> Result<NodeMap<f64>> {
    if sources.is_empty() {
        return Err(Error::InvalidArgument("sources must not be empty".into()));
    }
    let (g, tree) = checked_dijkstra(snapshot, sources, weight, &cutoff.into(), None)?;
    tree.lengths(&g)
}

/// Costs of cheapest paths between all pairs, up to `cutoff` (Dijkstra from every node), which
/// does not limit the pairs of a node with itself. `O(n m log n)`.
pub fn all_pairs_dijkstra_path_length(
    snapshot: &Snapshot,
    weight: &str,
    cutoff: impl Into<Cutoff>,
) -> Result<NodeMap<NodeMap<f64>>> {
    let cutoff = cutoff.into();
    let unlimited = cutoff.is_unlimited();
    all_pairs_dijkstra_path_length_rows(snapshot, weight, cutoff)?.collect_all(unlimited)
}

/// [`all_pairs_dijkstra_path_length`] one source at a time. Checks costs once for the graph.
pub fn all_pairs_dijkstra_path_length_rows(
    snapshot: &Snapshot,
    weight: &str,
    cutoff: impl Into<Cutoff>,
) -> Result<PathRows<f64>> {
    let cutoff = cutoff.into();
    cutoff.check()?;
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    require_nonnegative(&g, &costs, weight)?;
    Ok(PathRows::new(g, move |g, s, pairs| {
        let tree = dijkstra(g, &costs, &[s], &cutoff, None);
        pairs.add_row::<f64>(tree.count(), 0)?;
        tree.lengths(g)
    }))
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

/// Costs and cheapest paths from `source` to every node it reaches (Bellman–Ford). `O(nm)` plus
/// the total length of the paths.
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
    all_pairs_bellman_ford_path_length_rows(snapshot, weight)?.collect_all(true)
}

/// [`all_pairs_bellman_ford_path_length`] one source at a time. A row fails with
/// `NegativeCycle` if a negative cycle is reachable from that source.
pub fn all_pairs_bellman_ford_path_length_rows(
    snapshot: &Snapshot,
    weight: &str,
) -> Result<PathRows<f64>> {
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    Ok(PathRows::new(g, move |g, s, pairs| {
        let tree = bellman_ford(g, &costs, &[s]).map_err(|cycle| negative_cycle(g, cycle))?;
        pairs.add_row::<f64>(tree.count(), 0)?;
        tree.lengths(g)
    }))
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
/// `O(nm + n (n + m) log n)` plus the total length of the paths, which is up to `O(n³)`.
pub fn johnson(snapshot: &Snapshot, weight: &str) -> Result<NodeMap<NodeMap<Path>>> {
    prepare_johnson(snapshot, weight, true)?.collect_all(false)
}

/// [`johnson`] one source at a time. Computes potentials once, failing with `NegativeCycle`
/// before the first row if there is a negative cycle anywhere in the graph.
pub fn johnson_rows(snapshot: &Snapshot, weight: &str) -> Result<PathRows<Path>> {
    prepare_johnson(snapshot, weight, false)
}

fn prepare_johnson(snapshot: &Snapshot, weight: &str, all: bool) -> Result<PathRows<Path>> {
    let g = snapshot.frozen();
    let costs = Costs::of(snapshot, &g, weight)?;
    if all {
        check_pairs::<Path>(&g)?;
    }
    let scale = costs.scale(&g);
    with_exact!(scale.bits, exact_johnson(g, &costs, &scale))
}

fn exact_johnson<T: Exact + Send + 'static>(
    g: Frozen,
    costs: &Costs,
    scale: &Scale,
) -> Result<PathRows<Path>> {
    let all: Vec<usize> = (0..g.n()).collect();
    let (potential, _) =
        exact_distances::<T>(&g, costs, scale, &all).map_err(|cycle| negative_cycle(&g, cycle))?;
    let potential: Vec<T> = potential
        .into_iter()
        .map(|p| p.unwrap_or(T::zero()))
        .collect();
    // The reweighted cost of every slot: c(u, v) + p(u) - p(v) >= 0, exactly.
    let mut reduced: Vec<Option<T>> = Vec::with_capacity(g.entries());
    for u in 0..g.n() {
        for &v in g.out(u) {
            let cost = costs.exact::<T>(scale, reduced.len());
            reduced.push(cost.map(|c| c.add(potential[u]).sub(potential[v as usize])));
        }
    }
    Ok(PathRows::new(g, move |g, s, pairs| {
        let (dist, pred) = exact_dijkstra(g, &[s], None, None, |slot| reduced[slot]);
        let reached: Vec<bool> = dist.iter().map(Option::is_some).collect();
        let count = reached.iter().filter(|&&r| r).count();
        pairs.add_row::<Path>(count, path_ids(&pred, |v| reached[v]))?;
        Ok(tree_paths(g, &pred, &reached))
    }))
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
    // The costs as integers, which sort in half the time: the least cost first, or the highest one.
    let turned = if maximum { u64::MAX } else { 0 };
    let mut edges: Vec<(u64, i16, u32, u32)> = Vec::with_capacity(g.edges);
    for u in 0..g.n() {
        for (i, &v) in g.out(u).iter().enumerate() {
            if u < v as usize {
                let Cost { float, rest } = costs.get(g.out_start(u) + i);
                let rest = if maximum { -rest } else { rest };
                edges.push((ordinal(float) ^ turned, rest, u as u32, v));
            }
        }
    }
    cancel::sort(&mut edges);
    let mut sets = Dsu::new(g.n());
    let mut chosen = Vec::new();
    for (cost, _, u, v) in edges {
        g.tick();
        if sets.union(u as usize, v as usize) {
            chosen.push((u, v, of_ordinal(cost ^ turned)));
        }
    }
    cancel::sort_by(&mut chosen, |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    Ok(chosen
        .into_iter()
        .map(|(u, v, c)| (g.id(u as usize), g.id(v as usize), c))
        .collect())
}

/// An integer for a float that is not NaN: they are in the same order, and -0.0 has that of 0.0.
fn ordinal(x: f64) -> u64 {
    let bits = (x + 0.0).to_bits();
    // (Of two negative floats, the lower one has the higher bits.)
    if x < 0.0 { !bits } else { bits | SIGN }
}

/// The float of an [`ordinal`].
fn of_ordinal(n: u64) -> f64 {
    f64::from_bits(if n < SIGN { !n } else { n ^ SIGN })
}

const SIGN: u64 = 1 << 63;
