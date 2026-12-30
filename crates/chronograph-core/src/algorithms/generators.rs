//! Graph generators: classic deterministic families, small named graphs and seeded random
//! models. Nodes are named by decimal integers (`"0"`, `"1"`, ...) unless stated otherwise;
//! every edge has weight 1 except where a dataset carries weights. Random generators use the
//! library's seeded generator: the same seed gives the same graph on every platform (not the
//! same graph as NetworkX for the same seed).
//!
//! Sizes are checked before anything is enumerated: more nodes than one version can hold
//! (`2^32 - 2`), including node counts whose computation overflows, give
//! [`Error::CapacityExceeded`]. A graph for which there is no memory gives [`Error::LimitExceeded`], or
//! [`Error::Overflow`] if it has more than `2^32 - 1` edges.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use super::portable::{ln, ln_1p};
use super::rng::Rng;
use super::{memory, new_snapshot};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};
use crate::graph::{MAX_LIVE_NODES, Snapshot};

type Edges = Vec<(Arc<str>, Arc<str>, u64)>;

/// An edge by node numbers.
type Pair = (usize, usize);

fn name(i: usize) -> Arc<str> {
    i.to_string().into()
}

/// `n` as a node count: `CapacityExceeded` beyond the nodes of one version.
pub(super) fn nodes(n: usize) -> Result<usize> {
    if n <= MAX_LIVE_NODES {
        Ok(n)
    } else {
        Err(Error::CapacityExceeded)
    }
}

/// The node count `a + b`, `CapacityExceeded` if it overflows or exceeds one version.
pub(super) fn nodes_sum(a: usize, b: usize) -> Result<usize> {
    nodes(a.checked_add(b).ok_or(Error::CapacityExceeded)?)
}

/// The node count `a * b`, `CapacityExceeded` if it overflows or exceeds one version.
pub(super) fn nodes_product(a: usize, b: usize) -> Result<usize> {
    nodes(a.checked_mul(b).ok_or(Error::CapacityExceeded)?)
}

/// The node count `2^exponent`, `CapacityExceeded` if it overflows or exceeds one version.
fn nodes_power_of_two(exponent: usize) -> Result<usize> {
    let shift = u32::try_from(exponent).ok();
    nodes(
        shift
            .and_then(|s| 1usize.checked_shl(s))
            .ok_or(Error::CapacityExceeded)?,
    )
}

/// `Overflow(what)` for a `count` beyond `2^32 - 1`, else the error about memory.
fn too_many<T>(result: Result<T>, count: u128, what: &'static str) -> Result<T> {
    match result {
        Err(_) if count > u32::MAX.into() => Err(Error::Overflow(what)),
        other => other,
    }
}

/// An empty vector with room for as many items as `what` says.
pub(super) fn room<T>(len: u128, what: &'static str) -> Result<Vec<T>> {
    let out = memory::room(len, format_args!("a list for the {what} {len}"));
    too_many(out, len, what)
}

/// A copy of `value` for each of `n` nodes.
fn per_node<T: Clone>(n: usize, value: T) -> Result<Vec<T>> {
    memory::filled(n, value, format_args!("a list for the node count {n}"))
}

/// An error unless there is memory for a graph of `n` nodes and `count` edges and for the list of these,
/// before work proportional to `count` starts.
pub(super) fn edges_fit(n: usize, count: u128) -> Result<()> {
    let listed = size_of::<(Arc<str>, Arc<str>, u64)>();
    too_many(memory::check_graph(n, count, listed), count, "edge count")
}

/// The number of pairs of `n` nodes (ordered pairs if `directed`).
fn pair_count(n: usize, directed: bool) -> u128 {
    let n = n as u128;
    let ordered = n * n.saturating_sub(1);
    if directed { ordered } else { ordered / 2 }
}

fn numbered(n: usize) -> Result<Vec<Arc<str>>> {
    let ticker = Ticker::new();
    let mut out = room(nodes(n)? as u128, "node count")?;
    for i in 0..n {
        ticker.tick();
        out.push(name(i));
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// The pairs that [`build`] has looked up in its ordered set.
    static LOOKED_UP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The graph of `pairs`, each of them once however often it comes.
fn build(
    directed: bool,
    n: usize,
    pairs: impl IntoIterator<Item = (usize, usize)>,
    what: &str,
) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let mut seen = BTreeSet::new();
    let distinct = pairs.into_iter().filter(|&(u, v)| {
        ticker.tick();
        #[cfg(test)]
        LOOKED_UP.set(LOOKED_UP.get() + 1);
        seen.insert(if directed || u <= v { (u, v) } else { (v, u) })
    });
    build_distinct(directed, n, distinct, what)
}

/// [`build`] for pairs that are distinct (in either orientation if undirected), without the
/// ordered set.
fn build_distinct(
    directed: bool,
    n: usize,
    pairs: impl IntoIterator<Item = (usize, usize)>,
    what: &str,
) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let ids = numbered(n)?;
    let mut edges: Edges = Vec::new();
    for (u, v) in pairs {
        ticker.tick();
        let (u, v) = if directed || u <= v { (u, v) } else { (v, u) };
        edges.push((name(u), name(v), 1));
    }
    new_snapshot(directed, &ids, &edges, what)
}

fn check_p(p: f64) -> Result<()> {
    if (0.0..=1.0).contains(&p) {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "probability must be in [0, 1], got {p}"
        )))
    }
}

/// `n` nodes without edges.
pub fn empty_graph(n: usize, directed: bool) -> Result<Snapshot> {
    build(directed, n, [], "empty graph")
}

/// Complete graph on `n` nodes (both arcs between every pair if directed).
pub fn complete_graph(n: usize, directed: bool) -> Result<Snapshot> {
    edges_fit(n, pair_count(nodes(n)?, directed))?;
    let pairs = (0..n).flat_map(|u| {
        (0..n)
            .filter(move |&v| v != u && (directed || u < v))
            .map(move |v| (u, v))
    });
    build_distinct(directed, n, pairs, "complete graph")
}

/// Cycle `0 - 1 - ... - (n-1) - 0` (arcs in increasing order if directed).
pub fn cycle_graph(n: usize, directed: bool) -> Result<Snapshot> {
    let pairs = (0..nodes(n)?)
        .map(|i| (i, (i + 1) % n))
        .filter(|&(u, v)| n > 1 && (u != v))
        .chain((n == 1).then_some((0, 0)));
    build(directed, n, pairs, "cycle graph")
}

/// Path `0 - 1 - ... - (n-1)`.
pub fn path_graph(n: usize, directed: bool) -> Result<Snapshot> {
    build(directed, n, (1..n).map(|i| (i - 1, i)), "path graph")
}

/// Star: center `"0"` joined to `n` leaves `"1"` ... `"n"`.
pub fn star_graph(n: usize) -> Result<Snapshot> {
    build(
        false,
        nodes_sum(n, 1)?,
        (1..=n).map(|i| (0, i)),
        "star graph",
    )
}

/// Wheel: hub `"0"` joined to a cycle of `n - 1` nodes.
pub fn wheel_graph(n: usize) -> Result<Snapshot> {
    let spokes = (1..nodes(n)?).map(|i| (0, i));
    let rim = (1..n)
        .filter(|_| n > 2)
        .map(|i| (i, if i + 1 < n { i + 1 } else { 1 }));
    build(false, n, spokes.chain(rim), "wheel graph")
}

/// Complete bipartite graph: `"0"`..`n1-1` joined to `n1`..`n1+n2-1`.
pub fn complete_bipartite_graph(n1: usize, n2: usize) -> Result<Snapshot> {
    let n = nodes_sum(n1, n2)?;
    edges_fit(n, n1 as u128 * n2 as u128)?;
    let pairs = (0..n1).flat_map(|u| (n1..n).map(move |v| (u, v)));
    build(false, n, pairs, "complete bipartite graph")
}

/// Complete multipartite graph with parts of the given sizes (numbered consecutively).
pub fn complete_multipartite_graph(sizes: &[usize]) -> Result<Snapshot> {
    let n = sizes.iter().try_fold(0, |n, &s| nodes_sum(n, s))?;
    let squares: u128 = sizes.iter().map(|&s| s as u128 * s as u128).sum();
    edges_fit(n, (n as u128 * n as u128 - squares) / 2)?;
    build(
        false,
        n,
        multipartite_pairs(sizes, n),
        "complete multipartite graph",
    )
}

/// The edges of a complete multipartite graph on `n` nodes: every node of a part with the nodes of
/// the later parts, which are consecutive, so that no pair within a part is looked at.
fn multipartite_pairs(sizes: &[usize], n: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut start = 0;
    sizes.iter().flat_map(move |&size| {
        let part = start..start + size;
        let after = part.end;
        start = after;
        part.flat_map(move |u| (after..n).map(move |v| (u, v)))
    })
}

/// Turán graph `T(n, r)`: the complete `r`-partite graph with parts as equal as possible, the
/// smaller parts first (as in NetworkX).
pub fn turan_graph(n: usize, r: usize) -> Result<Snapshot> {
    if r == 0 || r > n {
        return Err(Error::InvalidArgument("r must satisfy 1 <= r <= n".into()));
    }
    nodes(n)?;
    let mut sizes = room(r as u128, "node count")?;
    sizes.extend((0..r).map(|i| n / r + usize::from(i >= r - n % r)));
    complete_multipartite_graph(&sizes)
}

/// Circulant graph: node `i` joined to `i ± o (mod n)` for every offset `o` (an offset that is a
/// multiple of `n` gives self-loops, as in NetworkX).
pub fn circulant_graph(n: usize, offsets: &[usize]) -> Result<Snapshot> {
    nodes(n)?;
    let steps: BTreeSet<usize> = offsets.iter().map(|o| o % n.max(1)).collect();
    edges_fit(n, n as u128 * steps.len() as u128)?;
    let pairs = (0..n).flat_map(|i| steps.iter().map(move |&step| (i, stepped(i, step, n))));
    build(false, n, pairs, "circulant graph")
}

/// `(i + step) % n` for `i` and `step` below `n`. The sum need not fit the 32-bit `usize` of WebAssembly.
fn stepped(i: usize, step: usize, n: usize) -> usize {
    ((i as u64 + step as u64) % n as u64) as usize
}

/// `m x n` grid; node `"i,j"` for row `i` and column `j`.
pub fn grid_2d_graph(m: usize, n: usize) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let count = nodes_product(m, n)?;
    if count == 0 {
        return new_snapshot(false, &[], &[], "grid graph");
    }
    let id = |i: usize, j: usize| -> Arc<str> { format!("{i},{j}").into() };
    edges_fit(count, 2 * count as u128)?;
    let mut nodes = room(count as u128, "node count")?;
    let mut edges: Edges = room(2 * count as u128, "edge count")?;
    for i in 0..m {
        for j in 0..n {
            ticker.tick();
            nodes.push(id(i, j));
            if i + 1 < m {
                edges.push((id(i, j), id(i + 1, j), 1));
            }
            if j + 1 < n {
                edges.push((id(i, j), id(i, j + 1), 1));
            }
        }
    }
    new_snapshot(false, &nodes, &edges, "grid graph")
}

/// `n`-dimensional hypercube; nodes are bit strings of length `n`. `Q_0` is the single node
/// `"0"` (NetworkX returns the null graph, although `Q_n` has `2**n` nodes).
pub fn hypercube_graph(n: usize) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let count = nodes_power_of_two(n)?;
    let id = |x: usize| -> Arc<str> { format!("{x:0width$b}", width = n.max(1)).into() };
    edges_fit(count, n as u128 * count as u128 / 2)?;
    let mut nodes = room(count as u128, "node count")?;
    let mut edges: Edges = room(n as u128 * count as u128 / 2, "edge count")?;
    nodes.extend((0..count).inspect(|_| ticker.tick()).map(id));
    for x in 0..count {
        for b in 0..n {
            ticker.tick();
            let y = x ^ (1 << b);
            if x < y {
                edges.push((id(x), id(y), 1));
            }
        }
    }
    new_snapshot(false, &nodes, &edges, "hypercube graph")
}

/// Ladder: two paths `0..n-1` and `n..2n-1` with rungs `i - (i+n)`.
pub fn ladder_graph(n: usize) -> Result<Snapshot> {
    let total = nodes_product(2, n)?;
    let pairs = (1..n)
        .map(|i| (i - 1, i))
        .chain((1..n).map(|i| (n + i - 1, n + i)))
        .chain((0..n).map(|i| (i, i + n)));
    build(false, total, pairs, "ladder graph")
}

/// Circular ladder: a ladder whose rails are closed into cycles. `n >= 2`.
pub fn circular_ladder_graph(n: usize) -> Result<Snapshot> {
    if n < 2 {
        return Err(Error::InvalidArgument("n must be at least 2".into()));
    }
    let total = nodes_product(2, n)?;
    let pairs = (0..n)
        .map(|i| (i, (i + 1) % n))
        .chain((0..n).map(|i| (n + i, n + (i + 1) % n)))
        .chain((0..n).map(|i| (i, i + n)));
    build(false, total, pairs, "circular ladder graph")
}

/// Barbell: two complete graphs of `m1` nodes joined by a path of `m2` nodes.
pub fn barbell_graph(m1: usize, m2: usize) -> Result<Snapshot> {
    let ticker = Ticker::new();
    if m1 < 2 {
        return Err(Error::InvalidArgument("m1 must be at least 2".into()));
    }
    let n = nodes_sum(nodes_product(2, m1)?, m2)?;
    edges_fit(n, pair_count(m1, true) + m2 as u128 + 1)?;
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for u in 0..m1 {
        ticker.tick_by(1 + m1 / 64);
        for v in u + 1..m1 {
            pairs.push((u, v));
            pairs.push((m1 + m2 + u, m1 + m2 + v));
        }
    }
    for i in m1 - 1..m1 + m2 {
        pairs.push((i, i + 1));
    }
    build(false, n, pairs, "barbell graph")
}

/// Lollipop: a complete graph of `m` nodes joined to a path of `n` nodes.
pub fn lollipop_graph(m: usize, n: usize) -> Result<Snapshot> {
    if m < 2 {
        return Err(Error::InvalidArgument("m must be at least 2".into()));
    }
    let total = nodes_sum(m, n)?;
    edges_fit(total, pair_count(m, false) + n as u128)?;
    let pairs = (0..m)
        .flat_map(|u| (u + 1..m).map(move |v| (u, v)))
        .chain((m - 1..total - 1).map(|i| (i, i + 1)));
    build(false, total, pairs, "lollipop graph")
}

/// Full `r`-ary tree of height `h` (root `"0"`, nodes numbered breadth-first).
pub fn balanced_tree(r: usize, h: usize) -> Result<Snapshot> {
    let n = match r {
        0 => 1,
        1 => nodes_sum(h, 1)?,
        _ => {
            // Every level has at least twice the nodes of the one above, so that the sum passes
            // the limit within 32 of them, whatever `h` is.
            let (mut n, mut level) = (1, 1);
            for _ in 0..h {
                level = nodes_product(level, r)?;
                n = nodes_sum(n, level)?;
            }
            n
        }
    };
    full_rary_tree(r, n)
}

/// Full `r`-ary tree on `n` nodes, filled breadth-first. `InvalidArgument` for `r = 0` with more
/// than one node (NetworkX returns isolated nodes, which are no tree).
pub fn full_rary_tree(r: usize, n: usize) -> Result<Snapshot> {
    if r == 0 && n > 1 {
        return Err(Error::InvalidArgument("r must be positive".into()));
    }
    build(
        false,
        n,
        (1..n).map(|i| ((i - 1) / r.max(1), i)),
        "r-ary tree",
    )
}

/// Binomial tree of order `n` (`2**n` nodes): order `k + 1` joins two copies of order `k` by an
/// edge between their roots.
pub fn binomial_tree(n: usize) -> Result<Snapshot> {
    let count = nodes_power_of_two(n)?;
    edges_fit(count, count as u128 - 1)?;
    let ticker = Ticker::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut size = 1;
    for _ in 0..n {
        for i in 0..pairs.len() {
            ticker.tick();
            let (u, v) = pairs[i];
            pairs.push((u + size, v + size));
        }
        pairs.push((0, size));
        size *= 2;
    }
    build(false, size, pairs, "binomial tree")
}

fn dataset(rows: &[(&str, &str, u64)], weighted: bool, what: &str) -> Result<Snapshot> {
    let nodes: BTreeSet<Arc<str>> = rows
        .iter()
        .flat_map(|&(u, v, _)| [Arc::from(u), Arc::from(v)])
        .collect();
    let nodes: Vec<Arc<str>> = nodes.into_iter().collect();
    let edges: Edges = rows
        .iter()
        .map(|&(u, v, w)| (Arc::from(u), Arc::from(v), if weighted { w } else { 1 }))
        .collect();
    new_snapshot(false, &nodes, &edges, what)
}

/// Zachary's karate club (34 members, 78 friendships); with `weighted`, Zachary's counts of
/// interaction contexts as weights (as in NetworkX).
pub fn karate_club_graph(weighted: bool) -> Result<Snapshot> {
    dataset(KARATE, weighted, "karate club")
}

/// The members of Mr. Hi's faction in [`karate_club_graph`] (the rest followed the officer).
pub fn karate_club_mr_hi() -> Vec<Arc<str>> {
    let mut out: Vec<Arc<str>> = [0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 16, 17, 19, 21]
        .iter()
        .map(|&i| name(i))
        .collect();
    out.sort();
    out
}

/// Padgett's marriage network of Renaissance Florentine families (15 families).
pub fn florentine_families_graph() -> Result<Snapshot> {
    dataset(FLORENTINE, false, "florentine families")
}

/// The Petersen graph.
pub fn petersen_graph() -> Result<Snapshot> {
    dataset(PETERSEN, false, "petersen graph")
}

/// Krackhardt's kite (10 nodes).
pub fn krackhardt_kite_graph() -> Result<Snapshot> {
    dataset(KITE, false, "krackhardt kite")
}

/// `l` disjoint cliques of `k` nodes.
pub fn caveman_graph(l: usize, k: usize) -> Result<Snapshot> {
    let n = nodes_product(l, k)?;
    edges_fit(n, l as u128 * pair_count(k, false))?;
    // Cliques of fewer than two nodes have no edges (and `l` may then be anything).
    let cliques = if k < 2 { 0 } else { l };
    let pairs = (0..cliques).flat_map(|c| {
        let base = c * k;
        (0..k).flat_map(move |i| (i + 1..k).map(move |j| (base + i, base + j)))
    });
    build(false, n, pairs, "caveman graph")
}

/// Connected caveman graph (Watts): like [`caveman_graph`], but in every clique the edge from
/// its first to its second node is replaced by an edge to the previous clique, as in NetworkX.
pub fn connected_caveman_graph(l: usize, k: usize) -> Result<Snapshot> {
    let ticker = Ticker::new();
    if k < 2 {
        return Err(Error::InvalidArgument(
            "cliques must have at least 2 nodes".into(),
        ));
    }
    let n = nodes_product(l, k)?;
    edges_fit(n, l as u128 * pair_count(k, false))?;
    let mut pairs: BTreeSet<(usize, usize)> = (0..l)
        .flat_map(|c| {
            let base = c * k;
            (0..k).flat_map(move |i| (i + 1..k).map(move |j| (base + i, base + j)))
        })
        .inspect(|_| ticker.tick())
        .collect();
    for start in (0..n).step_by(k) {
        ticker.tick();
        pairs.remove(&(start, start + 1));
        let other = (start + n - 1) % n;
        pairs.insert((start.min(other), start.max(other)));
    }
    build(false, n, pairs, "connected caveman graph")
}

/// Erdős–Rényi `G(n, p)`: every pair (ordered pair if directed) independently with
/// probability `p` (geometric skipping: the pairs are drawn in `O(n + m)`; the new version then
/// sorts the neighbors of every node).
pub fn gnp_random_graph(n: usize, p: f64, seed: u64, directed: bool) -> Result<Snapshot> {
    check_p(p)?;
    if p >= 1.0 {
        return complete_graph(n, directed);
    }
    let mut rng = Rng::new(seed);
    let mut pairs = Vec::new();
    // Row-major pairs: row u, column c (c < u if undirected; c < n - 1 skipping u if directed).
    let n128 = nodes(n)? as u128;
    edges_fit(n, (p * pair_count(n, directed) as f64).ceil() as u128)?;
    if directed {
        let width = n128.saturating_sub(1);
        bernoulli_indexes(n128 * width, p, &mut rng, |x| {
            let (u, c) = ((x / width) as usize, (x % width) as usize);
            pairs.push((u, if c >= u { c + 1 } else { c }));
        });
    } else {
        bernoulli_indexes(n128 * n128.saturating_sub(1) / 2, p, &mut rng, |x| {
            pairs.push(triangular(x));
        });
    }
    build_distinct(directed, n, pairs, "gnp random graph")
}

/// Uniform random graph with `n` nodes and `m` edges.
pub fn gnm_random_graph(n: usize, m: usize, seed: u64, directed: bool) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let max = pair_count(nodes(n)?, directed);
    let m = m as u128;
    if m > max {
        return Err(Error::InvalidArgument(format!("m must be at most {max}")));
    }
    edges_fit(n, m)?;
    let mut rng = Rng::new(seed);
    // Rejection-sample the smaller of the edge set and its complement.
    let dense = 2 * m > max;
    let want = (if dense { max - m } else { m }) as usize;
    let mut chosen = BTreeSet::new();
    while chosen.len() < want {
        let u = rng.below(n as u64) as usize;
        let v = rng.below(n as u64) as usize;
        if u == v {
            continue;
        }
        chosen.insert(if directed || u < v { (u, v) } else { (v, u) });
    }
    if !dense {
        return build(directed, n, chosen, "gnm random graph");
    }
    let pairs = (0..n)
        .flat_map(|u| {
            (0..n)
                .filter(move |&v| v != u && (directed || u < v))
                .map(move |v| (u, v))
        })
        .inspect(|_| ticker.tick())
        .filter(|pair| !chosen.contains(pair))
        .collect::<Vec<_>>();
    build(directed, n, pairs, "gnm random graph")
}

/// Barabási–Albert preferential attachment: starting from a star on `m + 1` nodes, each new
/// node attaches to `m` distinct existing nodes chosen with probability proportional to degree.
pub fn barabasi_albert_graph(n: usize, m: usize, seed: u64) -> Result<Snapshot> {
    if m < 1 || m >= n {
        return Err(Error::InvalidArgument("need 1 <= m < n".into()));
    }
    edges_fit(n, m as u128 * (nodes(n)? - m) as u128)?;
    let mut rng = Rng::new(seed);
    let mut pairs: Vec<(usize, usize)> = (1..=m).map(|i| (0, i)).collect();
    let mut repeated: Vec<usize> = Vec::new();
    for &(u, v) in &pairs {
        repeated.push(u);
        repeated.push(v);
    }
    for source in m + 1..n {
        let mut targets = BTreeSet::new();
        while targets.len() < m {
            targets.insert(repeated[rng.below(repeated.len() as u64) as usize]);
        }
        for &t in &targets {
            pairs.push((t, source));
            repeated.push(t);
            repeated.push(source);
        }
    }
    build(false, n, pairs, "barabasi-albert graph")
}

/// Holme–Kim powerlaw cluster graph: growth from `m` isolated nodes, all of which the first new
/// node joins. Every later node gets `m` edges to distinct earlier nodes. The first one goes to a
/// node drawn with probability proportional to its degree. Each other one closes a triangle with
/// probability `p`: it goes to a random neighbor of the node drawn last. Otherwise, or if the new
/// node has joined all those neighbors, it goes to another drawn node. `p = 0` is
/// Barabási–Albert growth.
///
/// NetworkX counts a node as joined again when a triangle has already reached it, so its graphs
/// miss edges, and it counts the `m` initial nodes once more than their degrees.
pub fn powerlaw_cluster_graph(n: usize, m: usize, p: f64, seed: u64) -> Result<Snapshot> {
    check_p(p)?;
    if m < 1 || n < m {
        return Err(Error::InvalidArgument("need 1 <= m <= n".into()));
    }
    edges_fit(n, m as u128 * (nodes(n)? - m) as u128)?;
    let mut rng = Rng::new(seed);
    let mut nbrs: Vec<Vec<usize>> = per_node(n, Vec::new())?;
    // The latest node to join each node.
    let mut joined_by: Vec<usize> = per_node(n, usize::MAX)?;
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    // Both ends of every edge: each node as often as its degree.
    let mut ends: Vec<usize> = Vec::new();
    for source in m..n {
        let first = pairs.len();
        let mut drawn = None;
        while pairs.len() < first + m {
            let next = pairs.len() - first;
            let triangle = drawn.filter(|_| rng.unit() < p).and_then(|v: usize| {
                let open: Vec<usize> = nbrs[v]
                    .iter()
                    .copied()
                    .filter(|&x| joined_by[x] != source)
                    .collect();
                (!open.is_empty()).then(|| open[rng.below(open.len() as u64) as usize])
            });
            let target = match triangle {
                Some(x) => x,
                // The first new node has no degrees to go by and joins the isolated nodes.
                None if source == m => next,
                None => loop {
                    let v = ends[rng.below(ends.len() as u64) as usize];
                    if joined_by[v] != source {
                        drawn = Some(v);
                        break v;
                    }
                },
            };
            joined_by[target] = source;
            pairs.push((target, source));
        }
        for &(target, source) in &pairs[first..] {
            nbrs[target].push(source);
            nbrs[source].push(target);
            ends.extend([target, source]);
        }
    }
    build(false, n, pairs, "powerlaw cluster graph")
}

/// The neighbors of every node in a ring where each node joins the `k / 2` next ones on each side.
fn ring_lattice(n: usize, k: usize) -> Result<Vec<BTreeSet<usize>>> {
    let ticker = Ticker::new();
    let mut adj: Vec<BTreeSet<usize>> = per_node(n, BTreeSet::new())?;
    for j in 1..=k / 2 {
        for u in 0..n {
            ticker.tick();
            let v = (u + j) % n;
            adj[u].insert(v);
            adj[v].insert(u);
        }
    }
    Ok(adj)
}

/// The undirected graph with these neighbors.
fn build_adjacency(adj: &[BTreeSet<usize>], message: &str) -> Result<Snapshot> {
    let pairs: Vec<(usize, usize)> = adj
        .iter()
        .enumerate()
        .flat_map(|(u, nbrs)| nbrs.range(u + 1..).map(move |&v| (u, v)))
        .collect();
    build(false, adj.len(), pairs, message)
}

/// Watts–Strogatz small world: a ring where each node joins its `k` nearest neighbors (`k / 2`
/// on each side), then each edge `(u, v)` is rewired with probability `p` to `(u, w)` for a
/// random `w` avoiding self-loops and duplicates. `k == n` gives the complete graph.
pub fn watts_strogatz_graph(n: usize, k: usize, p: f64, seed: u64) -> Result<Snapshot> {
    check_p(p)?;
    if k > n {
        return Err(Error::InvalidArgument("k must be at most n".into()));
    }
    if k == n {
        return complete_graph(n, false);
    }
    edges_fit(n, nodes(n)? as u128 * (k / 2) as u128)?;
    let mut rng = Rng::new(seed);
    let mut adj = ring_lattice(n, k)?;
    for j in 1..=k / 2 {
        for u in 0..n {
            let v = (u + j) % n;
            if rng.unit() < p && adj[u].len() < n - 1 && adj[u].contains(&v) {
                let mut w = rng.below(n as u64) as usize;
                while w == u || adj[u].contains(&w) {
                    w = rng.below(n as u64) as usize;
                }
                adj[u].remove(&v);
                adj[v].remove(&u);
                adj[u].insert(w);
                adj[w].insert(u);
            }
        }
    }
    build_adjacency(&adj, "watts-strogatz graph")
}

/// Newman–Watts–Strogatz small world: the ring lattice of [`watts_strogatz_graph`] plus, for
/// every lattice edge `(u, v)`, with probability `p` a shortcut `(u, w)` to a random node `w`
/// that is neither `u` nor already adjacent to it (skipped if `u` is adjacent to every node).
/// `k == n` gives the complete graph.
pub fn newman_watts_strogatz_graph(n: usize, k: usize, p: f64, seed: u64) -> Result<Snapshot> {
    check_p(p)?;
    if k > n {
        return Err(Error::InvalidArgument("k must be at most n".into()));
    }
    if k == n {
        return complete_graph(n, false);
    }
    // The lattice edges and at most one shortcut each.
    edges_fit(n, 2 * nodes(n)? as u128 * (k / 2) as u128)?;
    let mut rng = Rng::new(seed);
    let mut adj = ring_lattice(n, k)?;
    for u in (0..k / 2).flat_map(|_| 0..n) {
        if rng.unit() < p && adj[u].len() < n - 1 {
            let mut w = rng.below(n as u64) as usize;
            while w == u || adj[u].contains(&w) {
                w = rng.below(n as u64) as usize;
            }
            adj[u].insert(w);
            adj[w].insert(u);
        }
    }
    build_adjacency(&adj, "newman-watts-strogatz graph")
}

/// Random `d`-regular graph on `n` nodes, every such graph with (almost exactly) the same
/// probability. Needs `n * d` even and `d < n`. A degree above `(n - 1) / 2` is drawn as the
/// complement of the regular graph of the other `n - 1 - d` edges per node, because pairing stubs
/// at random gets stuck in dense graphs. [`Error::NoConvergence`] if 1,000 pairings get stuck
/// (below that degree, more than one in ten succeeds).
pub fn random_regular_graph(d: usize, n: usize, seed: u64) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let stubs = nodes(n)? as u128 * d as u128;
    if !stubs.is_multiple_of(2) || d >= n {
        return Err(Error::InvalidArgument("need n * d even and d < n".into()));
    }
    edges_fit(n, stubs / 2)?;
    let sparse = d.min(n - 1 - d);
    let (pairs, present) = regular_pairs(sparse, n, &mut Rng::new(seed))?;
    if sparse == d {
        return build(false, n, pairs, "random regular graph");
    }
    let others = (0..n)
        .flat_map(|u| (u + 1..n).map(move |v| (u, v)))
        .inspect(|_| ticker.tick())
        .filter(|pair| !present.contains(pair));
    build(false, n, others, "random regular graph")
}

/// The edges `(u, v)`, `u < v`, of a random `d`-regular graph on `n` nodes, for `n * d` even and
/// `d <= (n - 1) / 2`: as a list, and as a set.
///
/// Steger and Wormald's pairing (as NetworkX does it) finds a graph: stubs are paired at random,
/// pairs that cannot be edges are paired again, and dead ends restart. For a fixed degree its
/// distribution tends to the uniform one as `n` grows, but it is not uniform: on 6 nodes it
/// returns two triangles 31% of the time instead of 14%. So random switches of two edges follow.
/// They are a symmetric random walk on the `d`-regular graphs and reach all of them, so only the
/// uniform distribution is left unchanged. On all cases of up to 8 nodes, four switches per edge
/// bring the total variation distance from it below 1e-6.
fn regular_pairs(d: usize, n: usize, rng: &mut Rng) -> Result<(Vec<Pair>, HashSet<Pair>)> {
    let ticker = Ticker::new();
    let ordered = |a: usize, b: usize| (a.min(b), a.max(b));
    let attempts = 1000;
    for _ in 0..attempts {
        let mut edges: Vec<Pair> = Vec::new();
        let mut present = HashSet::new();
        let mut stubs: Vec<usize> = (0..n).flat_map(|v| std::iter::repeat_n(v, d)).collect();
        let stuck = loop {
            rng.shuffle(&mut stubs);
            let mut rest = Vec::new();
            for pair in stubs.chunks(2) {
                ticker.tick();
                let e = ordered(pair[0], pair[1]);
                if e.0 != e.1 && present.insert(e) {
                    edges.push(e);
                } else {
                    rest.extend([e.0, e.1]);
                }
            }
            if rest.is_empty() {
                break false;
            }
            rest.sort_unstable();
            stubs = rest;
            let mut open = stubs.clone();
            open.dedup();
            let possible = (0..open.len())
                .any(|i| (0..i).any(|j| !present.contains(&ordered(open[i], open[j]))));
            if !possible {
                break true;
            }
        };
        if stuck {
            continue;
        }
        for _ in 0..4 * edges.len() {
            let i = rng.below(edges.len() as u64) as usize;
            let j = rng.below(edges.len() as u64) as usize;
            // {a, b}, {x, y} becomes {a, x}, {b, y}, with x and y either way round.
            let ((a, b), (x, y)) = (edges[i], edges[j]);
            let (x, y) = if rng.below(2) == 0 { (x, y) } else { (y, x) };
            let (e, f) = (ordered(a, x), ordered(b, y));
            let shared = a == x || a == y || b == x || b == y;
            if shared || present.contains(&e) || present.contains(&f) {
                continue;
            }
            present.remove(&edges[i]);
            present.remove(&edges[j]);
            present.extend([e, f]);
            (edges[i], edges[j]) = (e, f);
        }
        return Ok((edges, present));
    }
    Err(Error::NoConvergence(attempts))
}

/// Stochastic block model: blocks of the given sizes (nodes numbered consecutively), an edge
/// between blocks `i` and `j` independently with probability `p[i][j]` (symmetric unless
/// directed). Returns the graph; block `i` holds the nodes after the first `sum(sizes[..i])`.
pub fn stochastic_block_model(
    sizes: &[usize],
    p: &[Vec<f64>],
    seed: u64,
    directed: bool,
) -> Result<Snapshot> {
    let k = sizes.len();
    if p.len() != k || p.iter().any(|row| row.len() != k) {
        return Err(Error::InvalidArgument(
            "p must be a square matrix matching sizes".into(),
        ));
    }
    for i in 0..k {
        for j in 0..k {
            check_p(p[i][j])?;
            if !directed && p[i][j] != p[j][i] {
                return Err(Error::InvalidArgument(
                    "p must be symmetric for undirected graphs".into(),
                ));
            }
        }
    }
    let mut start = vec![0usize; k + 1];
    for i in 0..k {
        start[i + 1] = nodes_sum(start[i], sizes[i])?;
    }
    let n = start[k];
    let mut expected = 0.0;
    for i in 0..k {
        for j in 0..k {
            if directed || j >= i {
                let (si, sj) = (sizes[i] as u128, sizes[j] as u128);
                let count = match (i == j, directed) {
                    (false, _) => si * sj,
                    (true, true) => si * si.saturating_sub(1),
                    (true, false) => si * si.saturating_sub(1) / 2,
                };
                expected += (p[i][j] * count as f64).ceil();
            }
        }
    }
    edges_fit(n, expected as u128)?;
    let mut rng = Rng::new(seed);
    let mut pairs = Vec::new();
    for i in 0..k {
        for j in 0..k {
            if !directed && j < i {
                continue;
            }
            let (si, sj) = (sizes[i] as u128, sizes[j] as u128);
            let (a0, b0) = (start[i], start[j]);
            if i != j {
                bernoulli_indexes(si * sj, p[i][j], &mut rng, |x| {
                    pairs.push((a0 + (x / sj) as usize, b0 + (x % sj) as usize));
                });
            } else if directed {
                let width = si.saturating_sub(1);
                bernoulli_indexes(si * width, p[i][i], &mut rng, |x| {
                    let (u, c) = ((x / width) as usize, (x % width) as usize);
                    pairs.push((a0 + u, a0 + if c >= u { c + 1 } else { c }));
                });
            } else {
                bernoulli_indexes(si * si.saturating_sub(1) / 2, p[i][i], &mut rng, |x| {
                    let (u, v) = triangular(x);
                    pairs.push((a0 + u, a0 + v));
                });
            }
        }
    }
    build_distinct(directed, n, pairs, "stochastic block model")
}

/// Calls `f` for every index in `0..count`, each independently with probability `p`, in
/// increasing order (geometric skipping: `O(1 + hits)` random draws). The skip comes from
/// `ln(1 - p)` computed as `ln_1p(-p)`, which stays negative for every positive `p` (`1 - p`
/// rounds to 1 below `p = 2^-53`, whose logarithm 0 once made every skip zero), and is compared
/// with the remaining range before any conversion.
fn bernoulli_indexes(count: u128, p: f64, rng: &mut Rng, mut f: impl FnMut(u128)) {
    if p <= 0.0 || count == 0 {
        return;
    }
    if p >= 1.0 {
        let ticker = Ticker::new();
        for i in 0..count {
            ticker.tick();
            f(i);
        }
        return;
    }
    let lp = ln_1p(-p);
    let mut i: u128 = 0;
    loop {
        // 1 - unit() is in (0, 1], so the logarithm is finite and the skip nonnegative (or
        // +inf when p is subnormal, which ends the walk).
        let skip = (ln(1.0 - rng.unit()) / lp).floor();
        if skip >= (count - i) as f64 {
            return;
        }
        i += skip as u128;
        f(i);
        i += 1;
        if i >= count {
            return;
        }
    }
}

/// The `x`-th pair `(a, b)` with `a < b` in the order `(0,1), (0,2), (1,2), (0,3), ...`.
fn triangular(x: u128) -> (usize, usize) {
    let mut b = ((1.0 + (1.0 + 8.0 * x as f64).sqrt()) / 2.0) as u128;
    while b > 1 && b * (b - 1) / 2 > x {
        b -= 1;
    }
    while (b + 1) * b / 2 <= x {
        b += 1;
    }
    ((x - b * (b - 1) / 2) as usize, b as usize)
}

/// Planted partition: `l` groups of `k` nodes; edges inside groups with probability `p_in`,
/// between groups with `p_out`.
pub fn planted_partition_graph(
    l: usize,
    k: usize,
    p_in: f64,
    p_out: f64,
    seed: u64,
) -> Result<Snapshot> {
    // With fewer than two blocks the matrix does not hold both.
    check_p(p_in)?;
    check_p(p_out)?;
    room::<f64>(l as u128 * l as u128, "number of blocks")?;
    let p: Vec<Vec<f64>> = (0..l)
        .map(|i| (0..l).map(|j| if i == j { p_in } else { p_out }).collect())
        .collect();
    stochastic_block_model(&vec![k; l], &p, seed, false)
}

/// Random geometric graph: `n` uniform points in the unit square, an edge between points at
/// Euclidean distance at most `radius` (found through a grid of cells at least `radius` wide in
/// expected `O(n + m)`; the new version then sorts the neighbors of every node).
pub fn random_geometric_graph(n: usize, radius: f64, seed: u64) -> Result<Snapshot> {
    if radius.is_nan() || radius < 0.0 {
        return Err(Error::InvalidArgument(format!(
            "radius must be nonnegative, got {radius}"
        )));
    }
    // The expected number of edges: two random points of the square are this likely to be within
    // `r <= 1` of each other, and little likelier for a larger radius.
    let r = radius.min(1.0);
    let near = r * r * (std::f64::consts::PI - 8.0 * r / 3.0 + r * r / 2.0);
    edges_fit(n, (near * pair_count(nodes(n)?, false) as f64) as u128)?;
    let mut rng = Rng::new(seed);
    let mut pos = room(n as u128, "node count")?;
    pos.extend((0..n).map(|_| (rng.unit(), rng.unit())));
    build_distinct(
        false,
        n,
        geometric_pairs(&pos, radius),
        "random geometric graph",
    )
}

/// The pairs `u < v` of points in the unit square at Euclidean distance at most `radius`.
/// Points are bucketed in a grid of at most 4096 cells per axis, each at least `radius` wide
/// (with a margin against rounding), so two points within `radius` share or neighbor a cell.
fn geometric_pairs(pos: &[(f64, f64)], radius: f64) -> Vec<(usize, usize)> {
    let r2 = radius * radius;
    let side = (1.0 / (radius * (1.0 + 1e-9))).floor().clamp(1.0, 4096.0) as i64;
    let cell = |x: f64| ((x * side as f64) as i64).clamp(0, side - 1);
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> = Default::default();
    for (v, &(x, y)) in pos.iter().enumerate() {
        grid.entry((cell(x), cell(y))).or_default().push(v);
    }
    let mut pairs = Vec::new();
    let ticker = Ticker::new();
    for (u, &(x, y)) in pos.iter().enumerate() {
        let (cx, cy) = (cell(x), cell(y));
        for dx in -1..=1 {
            for dy in -1..=1 {
                let Some(list) = grid.get(&(cx + dx, cy + dy)) else {
                    continue;
                };
                ticker.tick_by(1 + list.len() / 64);
                for &v in list {
                    let (ex, ey) = (pos[v].0 - x, pos[v].1 - y);
                    if u < v && ex * ex + ey * ey <= r2 {
                        pairs.push((u, v));
                    }
                }
            }
        }
    }
    pairs
}

/// Random tournament on `n` nodes: for every pair `i < j`, the arc `i -> j` or `j -> i` with
/// equal probability.
pub fn random_tournament(n: usize, seed: u64) -> Result<Snapshot> {
    edges_fit(n, pair_count(nodes(n)?, false))?;
    let mut pairs = room(pair_count(n, false), "edge count")?;
    let mut rng = Rng::new(seed);
    for u in 0..n {
        for v in u + 1..n {
            pairs.push(if rng.unit() < 0.5 { (u, v) } else { (v, u) });
        }
    }
    build(true, n, pairs, "random tournament")
}

/// Uniformly random labeled tree on `n` nodes (a random Prüfer sequence). `InvalidArgument`
/// for `n = 0`: the null graph is not a tree.
pub fn random_labeled_tree(n: usize, seed: u64) -> Result<Snapshot> {
    let ticker = Ticker::new();
    if n == 0 {
        return Err(Error::InvalidArgument(
            "a tree needs at least one node".into(),
        ));
    }
    if n <= 2 {
        return path_graph(n, false);
    }
    let mut degree = per_node(nodes(n)?, 1usize)?;
    let mut rng = Rng::new(seed);
    let mut code: Vec<usize> = room(n as u128 - 2, "node count")?;
    code.extend((0..n - 2).map(|_| rng.below(n as u64) as usize));
    for &c in &code {
        degree[c] += 1;
    }
    let mut leaves: std::collections::BinaryHeap<std::cmp::Reverse<usize>> = (0..n)
        .filter(|&v| degree[v] == 1)
        .map(std::cmp::Reverse)
        .collect();
    let mut pairs = Vec::new();
    for &c in &code {
        ticker.tick();
        let Some(std::cmp::Reverse(leaf)) = leaves.pop() else {
            break;
        };
        pairs.push((leaf, c));
        degree[leaf] = 0;
        degree[c] -= 1;
        if degree[c] == 1 {
            leaves.push(std::cmp::Reverse(c));
        }
    }
    let rest: Vec<usize> = (0..n).filter(|&v| degree[v] == 1).collect();
    if rest.len() == 2 {
        pairs.push((rest[0], rest[1]));
    }
    build(false, n, pairs, "random labeled tree")
}

/// A graph with the given degree sequence by the Havel–Hakimi construction (repeatedly joining
/// a node of largest remaining degree to the next largest ones, the smaller number first among
/// equal degrees; NetworkX breaks these ties in another way). `InvalidArgument` if the sequence
/// is not graphical.
pub fn havel_hakimi_graph(degrees: &[usize]) -> Result<Snapshot> {
    let ticker = Ticker::new();
    let n = nodes(degrees.len())?;
    if is_graphical(degrees) {
        edges_fit(n, degrees.iter().map(|&d| d as u128).sum::<u128>() / 2)?;
    }
    let mut rem: Vec<usize> = degrees.to_vec();
    let mut pairs = Vec::new();
    loop {
        ticker.tick_by(1 + n / 8);
        let mut order: Vec<usize> = (0..n).filter(|&v| rem[v] > 0).collect();
        if order.is_empty() {
            break;
        }
        order.sort_by_key(|&v| (std::cmp::Reverse(rem[v]), v));
        let v = order[0];
        let d = rem[v];
        if d > order.len() - 1 {
            return Err(Error::InvalidArgument(
                "the degree sequence is not graphical".into(),
            ));
        }
        rem[v] = 0;
        for &u in &order[1..=d] {
            rem[u] -= 1;
            pairs.push((v, u));
        }
    }
    build(false, n, pairs, "havel-hakimi graph")
}

/// Whether a degree sequence is realizable by a simple graph (Erdős–Gallai, `O(n log n)`).
pub fn is_graphical(degrees: &[usize]) -> bool {
    let ticker = Ticker::new();
    let ticks = |_: &_| ticker.tick();
    let mut d: Vec<u128> = degrees.iter().inspect(ticks).map(|&x| x as u128).collect();
    cancel::sort_by(&mut d, |a, b| b.cmp(a));
    let n = d.len();
    let mut suffix = vec![0u128; n + 1];
    for i in (0..n).rev() {
        ticker.tick();
        suffix[i] = suffix[i + 1] + d[i];
    }
    if !suffix[0].is_multiple_of(2) || d.first().is_some_and(|&x| x >= n as u128) {
        return false;
    }
    let mut prefix = 0u128;
    // `big`: the number of degrees that are at least k (a prefix of the sorted sequence).
    let mut big = n;
    for k in 1..=n {
        ticker.tick();
        prefix += d[k - 1];
        let kk = k as u128;
        while big > 0 && d[big - 1] < kk {
            ticker.tick();
            big -= 1;
        }
        let split = big.max(k);
        let tail = (split - k) as u128 * kk + suffix[split];
        if prefix > kk * (kk - 1) + tail {
            return false;
        }
    }
    true
}

const KARATE: &[(&str, &str, u64)] = &[
    ("0", "1", 4),
    ("0", "10", 2),
    ("0", "11", 3),
    ("0", "12", 1),
    ("0", "13", 3),
    ("0", "17", 2),
    ("0", "19", 2),
    ("0", "2", 5),
    ("0", "21", 2),
    ("0", "3", 3),
    ("0", "31", 2),
    ("0", "4", 3),
    ("0", "5", 3),
    ("0", "6", 3),
    ("0", "7", 2),
    ("0", "8", 2),
    ("1", "13", 5),
    ("1", "17", 1),
    ("1", "19", 2),
    ("1", "2", 6),
    ("1", "21", 2),
    ("1", "3", 3),
    ("1", "30", 2),
    ("1", "7", 4),
    ("10", "4", 3),
    ("10", "5", 3),
    ("12", "3", 3),
    ("13", "2", 3),
    ("13", "3", 3),
    ("13", "33", 3),
    ("14", "32", 3),
    ("14", "33", 2),
    ("15", "32", 3),
    ("15", "33", 4),
    ("16", "5", 3),
    ("16", "6", 3),
    ("18", "32", 1),
    ("18", "33", 2),
    ("19", "33", 1),
    ("2", "27", 2),
    ("2", "28", 2),
    ("2", "3", 3),
    ("2", "32", 2),
    ("2", "7", 4),
    ("2", "8", 5),
    ("2", "9", 1),
    ("20", "32", 3),
    ("20", "33", 1),
    ("22", "32", 2),
    ("22", "33", 3),
    ("23", "25", 5),
    ("23", "27", 4),
    ("23", "29", 3),
    ("23", "32", 5),
    ("23", "33", 4),
    ("24", "25", 2),
    ("24", "27", 3),
    ("24", "31", 2),
    ("25", "31", 7),
    ("26", "29", 4),
    ("26", "33", 2),
    ("27", "33", 4),
    ("28", "31", 2),
    ("28", "33", 2),
    ("29", "32", 4),
    ("29", "33", 2),
    ("3", "7", 3),
    ("30", "32", 3),
    ("30", "33", 3),
    ("30", "8", 3),
    ("31", "32", 4),
    ("31", "33", 4),
    ("32", "33", 5),
    ("32", "8", 3),
    ("33", "8", 4),
    ("33", "9", 2),
    ("4", "6", 2),
    ("5", "6", 5),
];
const FLORENTINE: &[(&str, &str, u64)] = &[
    ("Acciaiuoli", "Medici", 1),
    ("Albizzi", "Ginori", 1),
    ("Albizzi", "Guadagni", 1),
    ("Albizzi", "Medici", 1),
    ("Barbadori", "Castellani", 1),
    ("Barbadori", "Medici", 1),
    ("Bischeri", "Guadagni", 1),
    ("Bischeri", "Peruzzi", 1),
    ("Bischeri", "Strozzi", 1),
    ("Castellani", "Peruzzi", 1),
    ("Castellani", "Strozzi", 1),
    ("Guadagni", "Lamberteschi", 1),
    ("Guadagni", "Tornabuoni", 1),
    ("Medici", "Ridolfi", 1),
    ("Medici", "Salviati", 1),
    ("Medici", "Tornabuoni", 1),
    ("Pazzi", "Salviati", 1),
    ("Peruzzi", "Strozzi", 1),
    ("Ridolfi", "Strozzi", 1),
    ("Ridolfi", "Tornabuoni", 1),
];
const PETERSEN: &[(&str, &str, u64)] = &[
    ("0", "1", 1),
    ("0", "4", 1),
    ("0", "5", 1),
    ("1", "2", 1),
    ("1", "6", 1),
    ("2", "3", 1),
    ("2", "7", 1),
    ("3", "4", 1),
    ("3", "8", 1),
    ("4", "9", 1),
    ("5", "7", 1),
    ("5", "8", 1),
    ("6", "8", 1),
    ("6", "9", 1),
    ("7", "9", 1),
];
const KITE: &[(&str, &str, u64)] = &[
    ("0", "1", 1),
    ("0", "2", 1),
    ("0", "3", 1),
    ("0", "5", 1),
    ("1", "3", 1),
    ("1", "4", 1),
    ("1", "6", 1),
    ("2", "3", 1),
    ("2", "5", 1),
    ("3", "4", 1),
    ("3", "5", 1),
    ("3", "6", 1),
    ("4", "6", 1),
    ("5", "6", 1),
    ("5", "7", 1),
    ("6", "7", 1),
    ("7", "8", 1),
    ("8", "9", 1),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The generators that emit every pair once say in linear time which edges there are, so an
    /// ordered set of all edges must not follow.
    #[test]
    fn distinct_pairs_are_not_looked_up() {
        let looked_up = |make: &dyn Fn() -> Result<Snapshot>| {
            LOOKED_UP.set(0);
            let edges = make().unwrap().edge_count();
            (edges, LOOKED_UP.get())
        };
        let blocks = vec![vec![1.0, 0.5], vec![0.5, 0.5]];
        for directed in [false, true] {
            let all = if directed { 1560 } else { 780 };
            assert_eq!(
                looked_up(&|| gnp_random_graph(40, 1.0, 0, directed)),
                (all, 0)
            );
            let (edges, lookups) = looked_up(&|| gnp_random_graph(40, 0.5, 0, directed));
            assert!(edges > all / 3 && lookups == 0, "{edges} {lookups}");
            let make = || stochastic_block_model(&[20, 20], &blocks, 0, directed);
            let (edges, lookups) = looked_up(&make);
            assert!(edges > all / 3 && lookups == 0, "{edges} {lookups}");
        }
        assert_eq!(looked_up(&|| random_geometric_graph(40, 2.0, 0)), (780, 0));
        // Where pairs repeat, they are looked up: 0-1 and 1-0 here.
        assert_eq!(looked_up(&|| cycle_graph(2, false)), (1, 2));
    }

    /// Every pair of nodes was once tested, also for a graph without edges. Now the pairs looked
    /// at are the edges.
    #[test]
    fn multipartite_pairs_are_the_edges() {
        let n = 1_000_000;
        for (sizes, edges) in [
            (vec![n], 0),
            (vec![n, 1], n),
            (vec![0, n, 0, 1], n),
            (vec![0, 0], 0),
            (vec![], 0),
        ] {
            assert_eq!(
                multipartite_pairs(&sizes, sizes.iter().sum()).count(),
                edges
            );
        }
        for sizes in [vec![2, 3, 1], vec![4, 4, 4], vec![1; 7], vec![3, 0, 2]] {
            let part: Vec<usize> = (0..sizes.len())
                .flat_map(|i| std::iter::repeat_n(i, sizes[i]))
                .collect();
            let n = part.len();
            let want: Vec<(usize, usize)> = (0..n)
                .flat_map(|u| (u + 1..n).map(move |v| (u, v)))
                .filter(|&(u, v)| part[u] != part[v])
                .collect();
            assert_eq!(multipartite_pairs(&sizes, n).collect::<Vec<_>>(), want);
        }
    }

    /// There are 70 2-regular graphs on 6 nodes, 10 of them two triangles, and as many 3-regular
    /// ones, their complements. Pairing alone gives two triangles for 31% of the seeds.
    #[test]
    fn regular_graphs_are_equally_likely() {
        for d in [2, 3] {
            let mut count = std::collections::BTreeMap::new();
            let each = 200;
            for seed in 0..70 * each {
                let edges = random_regular_graph(d, 6, seed).unwrap().edges();
                *count.entry(edges).or_insert(0) += 1;
            }
            assert_eq!(count.len(), 70);
            // Chi-square with 69 degrees of freedom: 110 is exceeded once in a thousand times.
            let square = |c: &u64| (*c as f64 - each as f64).powi(2);
            let chi_square = count.values().map(square).sum::<f64>() / each as f64;
            assert!(chi_square < 110.0, "{chi_square} for d = {d}");
        }
    }

    fn brute_force(pos: &[(f64, f64)], radius: f64) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for u in 0..pos.len() {
            for v in u + 1..pos.len() {
                let (dx, dy) = (pos[v].0 - pos[u].0, pos[v].1 - pos[u].1);
                if dx * dx + dy * dy <= radius * radius {
                    out.push((u, v));
                }
            }
        }
        out
    }

    /// Cells narrower than the radius once hid pairs two cells apart (`ceil(1 / 0.45) = 3` cells
    /// of width 1/3 for radius 0.45).
    #[test]
    fn geometric_pairs_match_brute_force() {
        let mut rng = Rng::new(3);
        let radii = [
            0.0,
            1e-4,
            0.01,
            0.1,
            0.2,
            0.25,
            0.3,
            1.0 / 3.0,
            0.4,
            0.45,
            0.5,
            0.7,
            1.0,
            2.0,
            f64::INFINITY,
        ];
        for radius in radii {
            for n in [2, 10, 300] {
                let pos: Vec<(f64, f64)> = (0..n).map(|_| (rng.unit(), rng.unit())).collect();
                let mut got = geometric_pairs(&pos, radius);
                got.sort_unstable();
                assert_eq!(got, brute_force(&pos, radius), "radius {radius}, n {n}");
            }
            // Points exactly `radius` apart across cell borders.
            if radius.is_finite() && radius < 1.0 {
                let pos: Vec<(f64, f64)> = (0..50)
                    .flat_map(|i| {
                        let x = (i as f64 / 50.0) * (1.0 - radius);
                        [(x, 0.5), (x + radius, 0.5), (0.5, x), (0.5, x + radius)]
                    })
                    .collect();
                let mut got = geometric_pairs(&pos, radius);
                got.sort_unstable();
                assert_eq!(got, brute_force(&pos, radius), "radius {radius} on borders");
            }
        }
    }

    /// Such a graph has more nodes than a test can build.
    #[test]
    fn steps_around_a_circle_do_not_overflow_32_bits() {
        let n = (1usize << 31) + 1;
        assert_eq!(stepped(n - 1, n - 1, n), n - 2);
        assert_eq!(stepped(1 << 31, 1, n), 0);
        assert_eq!(stepped(2, 3, n), 5);
        // Offsets with one remainder are one step.
        let s = circulant_graph(5, &[1, 6, 11]).unwrap();
        assert_eq!(s.edge_count(), 5);
    }
}
