//! Traveling salesman tours, Hamiltonian paths and cycles, and tournaments.
//!
//! [`traveling_salesman_problem`] solves the problem on the metric closure of the chosen nodes
//! (shortest-path distances), then expands the tour into graph paths, as NetworkX does; the
//! methods are Christofides' 3/2-approximation (undirected), nearest-neighbor greedy, 2-opt and
//! node relocation local search, seeded simulated annealing and threshold accepting, and the
//! exact Held–Karp dynamic program. [`christofides`] and [`greedy_tsp`] run directly on a
//! complete graph's edge weights.

use super::frozen::Frozen;
use super::memory::{check_dense, dense, square};
use super::portable::exp;
use super::rng::Rng;
use super::search::{INF, search};
use super::{Path, not_connected, require_directed, require_undirected, to_ids};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Total weight of a path given as node IDs (edges counted 1 unless `weighted`);
/// `EdgeNotFound` if two consecutive nodes are not adjacent.
pub fn path_weight(snapshot: &Snapshot, path: &[&str], weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    let idx = g.indexes(path)?;
    let mut total = 0u128;
    for pair in idx.windows(2) {
        let w = g.weight(pair[0], pair[1]).ok_or_else(|| {
            Error::EdgeNotFound(g.ids[pair[0]].to_string(), g.ids[pair[1]].to_string())
        })?;
        total += if weighted { u128::from(w) } else { 1 };
    }
    Ok(total)
}

/// TSP method of [`traveling_salesman_problem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TspMethod {
    /// Christofides' algorithm (undirected graphs; a 3/2-approximation on metric distances).
    Christofides,
    /// Nearest neighbor from the source.
    Greedy,
    /// Nearest neighbor improved by 2-opt moves and node relocations until no move helps.
    TwoOpt,
    /// Seeded simulated annealing from the greedy tour (NetworkX's parameters).
    SimulatedAnnealing,
    /// Seeded threshold accepting from the greedy tour (NetworkX's parameters).
    ThresholdAccepting,
    /// Held–Karp dynamic programming: optimal, at most 16 nodes.
    Exact,
}

impl TspMethod {
    /// Parses a method name (`"christofides"`, `"greedy"`, `"two_opt"`,
    /// `"simulated_annealing"`, `"threshold_accepting"` or `"exact"`).
    pub fn parse(name: &str) -> Result<TspMethod> {
        Ok(match name {
            "christofides" => TspMethod::Christofides,
            "greedy" => TspMethod::Greedy,
            "two_opt" => TspMethod::TwoOpt,
            "simulated_annealing" => TspMethod::SimulatedAnnealing,
            "threshold_accepting" => TspMethod::ThresholdAccepting,
            "exact" => TspMethod::Exact,
            other => {
                return Err(Error::InvalidArgument(format!(
                    "unknown TSP method {other:?} (expected christofides, greedy, two_opt, \
                     simulated_annealing, threshold_accepting or exact)"
                )));
            }
        })
    }
}

/// A dense distance matrix (row-major); `d(i, j)` is the cost of going from `i` to `j`.
struct Dist {
    k: usize,
    d: Vec<u128>,
}

impl Dist {
    fn at(&self, i: usize, j: usize) -> u128 {
        self.d[i * self.k + j]
    }

    fn tour_cost(&self, tour: &[usize]) -> u128 {
        tour.windows(2).map(|p| self.at(p[0], p[1])).sum()
    }
}

/// Nearest neighbor tour from `start`, closed (`start` repeated at the end); ties to the
/// smallest index.
fn greedy(dist: &Dist, start: usize) -> Vec<usize> {
    let ticker = Ticker::new();
    let k = dist.k;
    let mut seen = vec![false; k];
    let mut tour = vec![start];
    seen[start] = true;
    let mut cur = start;
    for _ in 1..k {
        ticker.tick_by(1 + k / 16);
        let next = (0..k)
            .filter(|&x| !seen[x])
            .min_by_key(|&x| (dist.at(cur, x), x))
            .expect("an unvisited node remains");
        seen[next] = true;
        tour.push(next);
        cur = next;
    }
    tour.push(start);
    tour
}

/// Christofides on a symmetric distance matrix: minimum spanning tree (Prim, ties to the
/// smallest index), minimum-weight perfect matching of its odd-degree nodes (blossom), an
/// Eulerian circuit of their union from `start`, then shortcutting.
fn christofides_tour(dist: &Dist, start: usize) -> Result<Vec<usize>> {
    let ticker = Ticker::new();
    let k = dist.k;
    let mut in_tree = vec![false; k];
    let mut best = vec![(INF, usize::MAX); k];
    let mut edges: Vec<(usize, usize)> = Vec::new();
    best[start] = (0, usize::MAX);
    for _ in 0..k {
        ticker.tick_by(1 + k / 8);
        let u = (0..k)
            .filter(|&x| !in_tree[x])
            .min_by_key(|&x| (best[x].0, x))
            .expect("a node outside the tree remains");
        in_tree[u] = true;
        if best[u].1 != usize::MAX {
            edges.push((best[u].1, u));
        }
        for x in 0..k {
            if !in_tree[x] && dist.at(u, x) < best[x].0 {
                best[x] = (dist.at(u, x), u);
            }
        }
    }
    let mut degree = vec![0usize; k];
    for &(a, b) in &edges {
        degree[a] += 1;
        degree[b] += 1;
    }
    let odd: Vec<usize> = (0..k).filter(|&v| degree[v] % 2 == 1).collect();
    if !odd.is_empty() {
        // Closure distances are sums of at most `k` u64 weights, far below the matching's
        // limit, so they enter it unnarrowed.
        let mut wedges = Vec::new();
        for (i, &a) in odd.iter().enumerate() {
            ticker.tick_by(1 + odd.len() / 16);
            for (j, &b) in odd.iter().enumerate().skip(i + 1) {
                let w = i128::try_from(dist.at(a, b)).map_err(|_| Error::Overflow("distance"))?;
                wedges.push((i, j, w));
            }
        }
        for (i, j) in super::matching::min_weight_pairs(odd.len(), wedges) {
            edges.push((odd[i], odd[j]));
        }
    }
    // Hierholzer on the multigraph, iterative.
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); k];
    for (e, &(a, b)) in edges.iter().enumerate() {
        adj[a].push((b, e));
        adj[b].push((a, e));
    }
    let mut used = vec![false; edges.len()];
    let mut pos = vec![0usize; k];
    let mut stack = vec![start];
    let mut circuit = Vec::new();
    while let Some(&v) = stack.last() {
        while pos[v] < adj[v].len() && used[adj[v][pos[v]].1] {
            pos[v] += 1;
        }
        if pos[v] == adj[v].len() {
            circuit.push(v);
            stack.pop();
        } else {
            let (u, e) = adj[v][pos[v]];
            used[e] = true;
            stack.push(u);
        }
    }
    circuit.reverse();
    let mut seen = vec![false; k];
    let mut tour = Vec::with_capacity(k + 1);
    for v in circuit {
        if !seen[v] {
            seen[v] = true;
            tour.push(v);
        }
    }
    tour.push(tour[0]);
    Ok(tour)
}

/// Local search from a closed tour: first-improvement 2-opt (reversing a stretch of the tour)
/// and relocation of a single node, until no move lowers the cost. Moves are priced in `O(1)`
/// with prefix sums of the forward and backward leg costs, so asymmetric distances are handled
/// exactly; with three nodes the only move reverses the tour, which can help only then. The first
/// node of the result is that of `tour`, but it takes part in every move like the others.
fn local_search(dist: &Dist, mut tour: Vec<usize>) -> Vec<usize> {
    let ticker = Ticker::new();
    let k = dist.k;
    if k < 3 {
        return tour;
    }
    let d = |a: usize, b: usize| dist.at(a, b) as i128;
    loop {
        // fwd[p]: cost of legs 0..p; bwd[p]: the same legs walked backwards.
        let mut fwd = vec![0i128; k + 1];
        let mut bwd = vec![0i128; k + 1];
        for q in 0..k {
            fwd[q + 1] = fwd[q] + d(tour[q], tour[q + 1]);
            bwd[q + 1] = bwd[q] + d(tour[q + 1], tour[q]);
        }
        let mut applied = false;
        'scan: for i in 1..k {
            ticker.tick_by(1 + k / 8);
            for j in i..k {
                // Reverse all other positions, among them 0. This is a move of its own only if
                // the distances are asymmetric.
                let kept = fwd[j] - fwd[i];
                let others = bwd[i - 1] + (bwd[k] - bwd[j + 1]);
                let joins = d(tour[j], tour[i - 1]) + d(tour[j + 1], tour[i]);
                if kept + others + joins < fwd[k] {
                    tour[1..k].reverse();
                    tour[k - j..=k - i].reverse();
                    applied = true;
                    break 'scan;
                }
                // Reverse positions i..=j.
                let old = d(tour[i - 1], tour[i]) + (fwd[j] - fwd[i]) + d(tour[j], tour[j + 1]);
                let new = d(tour[i - 1], tour[j]) + (bwd[j] - bwd[i]) + d(tour[i], tour[j + 1]);
                if new < old {
                    tour[i..=j].reverse();
                    applied = true;
                    break 'scan;
                }
            }
            let x = tour[i];
            let removal = d(tour[i - 1], tour[i + 1]) - d(tour[i - 1], x) - d(x, tour[i + 1]);
            for p in 0..k {
                if p == i - 1 || p == i {
                    continue;
                }
                let (a, b) = (tour[p], tour[p + 1]);
                if removal + d(a, x) + d(x, b) - d(a, b) < 0 {
                    tour.remove(i);
                    let at = if p < i { p + 1 } else { p };
                    tour.insert(at, x);
                    applied = true;
                    break 'scan;
                }
            }
        }
        if !applied {
            // Move the first node between positions p and p + 1, and start there again.
            let (x, last) = (tour[0], tour[k - 1]);
            let removal = d(last, tour[1]) - d(last, x) - d(x, tour[1]);
            ticker.tick_by(1 + k / 8);
            let better = (1..k - 1).find(|&p| {
                let (a, b) = (tour[p], tour[p + 1]);
                removal + d(a, x) + d(x, b) - d(a, b) < 0
            });
            match better {
                Some(p) => tour[1..k].rotate_left(p),
                None => return tour,
            }
        }
    }
}

/// A random 1-1 move (swap two inner positions) of a closed tour.
fn swap_move(tour: &mut [usize], rng: &mut Rng) {
    let inner = tour.len() - 2;
    let a = 1 + rng.below(inner as u64) as usize;
    let mut b = 1 + rng.below(inner as u64 - 1) as usize;
    if b >= a {
        b += 1;
    }
    tour.swap(a, b);
}

/// Simulated annealing (NetworkX's `simulated_annealing_tsp` defaults: temperature 100 cooled by
/// 1% per round, at most 10 rounds without improvement of 100 moves each), from `tour`.
fn annealing(dist: &Dist, mut tour: Vec<usize>, rng: &mut Rng) -> Vec<usize> {
    let ticker = Ticker::new();
    if dist.k < 3 {
        return tour;
    }
    let (mut temp, alpha, max_rounds, inner) = (100.0f64, 0.01, 10, 100);
    let mut cost = dist.tour_cost(&tour);
    let (mut best, mut best_cost) = (tour.clone(), cost);
    let mut count = 0;
    while count <= max_rounds && temp > 0.0 {
        count += 1;
        for _ in 0..inner {
            ticker.tick_by(1 + tour.len() / 32);
            let mut candidate = tour.clone();
            swap_move(&mut candidate, rng);
            let c = dist.tour_cost(&candidate);
            let accept = c <= cost || exp(-((c - cost) as f64) / temp) >= rng.unit();
            if accept {
                tour = candidate;
                cost = c;
                if cost < best_cost {
                    count = 0;
                    best = tour.clone();
                    best_cost = cost;
                }
            }
        }
        temp -= temp * alpha;
    }
    best
}

/// Whether a tour of cost `new` may follow one of cost `old`. The costs are subtracted exactly,
/// for as floats two large ones can be equal.
fn within_threshold(new: u128, old: u128, threshold: f64) -> bool {
    new <= old || (new - old) as f64 <= threshold
}

/// Threshold accepting (NetworkX's `threshold_accepting_tsp` defaults: threshold 1 lowered by
/// 10% after a round with an accepted move, at most 10 rounds without improvement of 100
/// moves each), from `tour`.
fn threshold_accepting(dist: &Dist, mut tour: Vec<usize>, rng: &mut Rng) -> Vec<usize> {
    let ticker = Ticker::new();
    if dist.k < 3 {
        return tour;
    }
    let (mut threshold, alpha, max_rounds, inner) = (1.0f64, 0.1, 10, 100);
    let mut cost = dist.tour_cost(&tour);
    let (mut best, mut best_cost) = (tour.clone(), cost);
    let mut count = 0;
    while count <= max_rounds {
        count += 1;
        let mut accepted = false;
        for _ in 0..inner {
            ticker.tick_by(1 + tour.len() / 32);
            let mut candidate = tour.clone();
            swap_move(&mut candidate, rng);
            let c = dist.tour_cost(&candidate);
            if within_threshold(c, cost, threshold) {
                accepted = true;
                tour = candidate;
                cost = c;
                if cost < best_cost {
                    count = 0;
                    best = tour.clone();
                    best_cost = cost;
                }
            }
        }
        if accepted {
            threshold -= threshold * alpha;
        }
    }
    best
}

/// Largest number of nodes of the exact method.
const EXACT_LIMIT: usize = 16;

fn exact_limit(k: usize) -> Error {
    Error::InvalidArgument(format!(
        "the exact method supports at most {EXACT_LIMIT} nodes, got {k}"
    ))
}

/// Held–Karp: an optimal closed tour from `start`, or an optimal path (any endpoints) when
/// `!cycle`. At most 16 nodes.
fn held_karp(dist: &Dist, start: usize, cycle: bool) -> Result<Vec<usize>> {
    let ticker = Ticker::new();
    let k = dist.k;
    if k > EXACT_LIMIT {
        return Err(exact_limit(k));
    }
    let full = (1usize << k) - 1;
    let mut dp = vec![INF; (1 << k) * k];
    let mut from = vec![usize::MAX; (1 << k) * k];
    if cycle {
        dp[(1 << start) * k + start] = 0;
    } else {
        for v in 0..k {
            dp[(1 << v) * k + v] = 0;
        }
    }
    for mask in 1..=full {
        for v in 0..k {
            let cur = dp[mask * k + v];
            if cur == INF || mask & (1 << v) == 0 {
                continue;
            }
            ticker.tick();
            for x in 0..k {
                if mask & (1 << x) != 0 {
                    continue;
                }
                let next = mask | (1 << x);
                let c = cur.saturating_add(dist.at(v, x));
                if c < dp[next * k + x] {
                    dp[next * k + x] = c;
                    from[next * k + x] = v;
                }
            }
        }
    }
    let end = (0..k)
        .filter(|&v| dp[full * k + v] != INF)
        .min_by_key(|&v| {
            let c = dp[full * k + v];
            (
                if cycle {
                    c.saturating_add(dist.at(v, start))
                } else {
                    c
                },
                v,
            )
        })
        .ok_or_else(|| Error::InvalidArgument("no tour exists".into()))?;
    let mut path = vec![end];
    let (mut mask, mut v) = (full, end);
    while from[mask * k + v] != usize::MAX {
        let u = from[mask * k + v];
        mask &= !(1 << v);
        v = u;
        path.push(v);
    }
    path.reverse();
    if cycle {
        path.push(path[0]);
    }
    Ok(path)
}

/// Solves the tour on `dist` with `method`; closed (first node repeated) unless the exact
/// method is asked for a path.
fn solve(
    dist: &Dist,
    method: TspMethod,
    directed: bool,
    start: usize,
    cycle: bool,
    seed: u64,
) -> Result<Vec<usize>> {
    let mut rng = Rng::new(seed);
    Ok(match method {
        TspMethod::Christofides => {
            if directed {
                return Err(Error::RequiresUndirected);
            }
            christofides_tour(dist, start)?
        }
        TspMethod::Greedy => greedy(dist, start),
        TspMethod::TwoOpt => local_search(dist, greedy(dist, start)),
        TspMethod::SimulatedAnnealing => annealing(dist, greedy(dist, start), &mut rng),
        TspMethod::ThresholdAccepting => threshold_accepting(dist, greedy(dist, start), &mut rng),
        TspMethod::Exact => held_karp(dist, start, cycle)?,
    })
}

/// A route through `nodes` (all nodes by default) solving the traveling salesman problem on the
/// metric closure (shortest-path distances; hops unless `weighted`), as NetworkX's
/// `traveling_salesman_problem`: the tour over the chosen nodes is expanded into shortest
/// paths, so the route may pass through other nodes. With `cycle`, the route returns to its
/// first node; otherwise the heaviest leg of the tour is dropped (the exact method then
/// optimizes the open path itself). The tour starts at the first of `nodes` in ID order.
/// `NotConnected` if some chosen node cannot reach another. Christofides requires an
/// undirected graph; the exact method at most 16 chosen nodes.
pub fn traveling_salesman_problem(
    snapshot: &Snapshot,
    nodes: Option<&[&str]>,
    cycle: bool,
    method: TspMethod,
    weighted: bool,
    seed: u64,
) -> Result<Path> {
    let g = snapshot.frozen();
    let mut chosen: Vec<usize> = match nodes {
        Some(ids) => g.indexes(ids)?,
        None => (0..g.n()).collect(),
    };
    chosen.sort_unstable();
    chosen.dedup();
    let k = chosen.len();
    // Unsupported requests fail before the metric closure, which takes k searches and k^2
    // distances.
    if method == TspMethod::Christofides && g.directed {
        return Err(Error::RequiresUndirected);
    }
    if method == TspMethod::Exact && k > EXACT_LIMIT {
        return Err(exact_limit(k));
    }
    if k <= 1 {
        return Ok(to_ids(&g, chosen));
    }
    // A distance for every two of them, and a predecessor for every source and node.
    let n = g.n();
    check_dense(k, n, size_of::<u128>() + size_of::<u32>())?;
    let mut d = square(k, 0u128)?;
    let mut pred = dense(k, n, 0u32)?;
    for i in 0..k {
        g.tick_by(1 + k / 32);
        let tree = search(&g, &[chosen[i]], weighted, false, None, None);
        for j in 0..k {
            let x = tree.dist[chosen[j]];
            if x == INF {
                return Err(not_connected(&g));
            }
            d[i * k + j] = x;
        }
        pred[i * n..(i + 1) * n].copy_from_slice(&tree.pred);
    }
    let dist = Dist { k, d };
    let mut tour = solve(&dist, method, g.directed, 0, cycle, seed)?;
    if !cycle && method != TspMethod::Exact {
        // Drop the heaviest leg (the first one on ties) and rotate.
        let (cut, _) = tour
            .windows(2)
            .enumerate()
            .map(|(i, p)| (i, dist.at(p[0], p[1])))
            .fold((0, None::<u128>), |acc, (i, c)| match acc.1 {
                Some(b) if c <= b => acc,
                _ => (i, Some(c)),
            });
        let mut open: Vec<usize> = tour[cut + 1..tour.len() - 1].to_vec();
        open.extend_from_slice(&tour[..=cut]);
        tour = open;
    }
    let mut route: Vec<usize> = Vec::new();
    for leg in tour.windows(2) {
        let (a, b) = (leg[0], leg[1]);
        let mut piece = vec![chosen[b]];
        let mut x = chosen[b];
        while x != chosen[a] {
            g.tick();
            x = pred[a * n + x] as usize;
            piece.push(x);
        }
        piece.reverse();
        piece.pop();
        route.extend(piece);
    }
    route.push(chosen[tour[tour.len() - 1]]);
    Ok(to_ids(&g, route))
}

/// Distance matrix of a complete graph's edge weights (`InvalidArgument` unless every pair of
/// distinct nodes is joined, in both directions if directed; self-loops are ignored).
fn complete_matrix(g: &Frozen, weighted: bool) -> Result<Dist> {
    let k = g.n();
    let loops = (0..k).filter(|&v| g.has_self_loop(v)).count();
    let pairs = k as u64 * (k as u64 - 1) / if g.directed { 1 } else { 2 };
    if (g.edges - loops) as u64 != pairs {
        return Err(Error::InvalidArgument("the graph must be complete".into()));
    }
    let mut d = square(k, 0u128)?;
    for u in 0..k {
        g.tick_by(1 + k / 8);
        for (&v, &w) in g.out(u).iter().zip(g.out_w(u)) {
            let v = v as usize;
            if u == v {
                continue;
            }
            d[u * k + v] = if weighted { u128::from(w) } else { 1 };
        }
    }
    Ok(Dist { k, d })
}

/// Christofides' tour of a complete undirected graph (as NetworkX's `christofides`), from the
/// first node in ID order; closed. `InvalidArgument` unless the graph is complete.
pub fn christofides(snapshot: &Snapshot, weighted: bool) -> Result<Path> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if g.n() <= 1 {
        return Ok(to_ids(&g, 0..g.n()));
    }
    let dist = complete_matrix(&g, weighted)?;
    Ok(to_ids(&g, christofides_tour(&dist, 0)?))
}

/// Nearest-neighbor tour of a complete graph from `source` (default: the first node in ID
/// order), as NetworkX's `greedy_tsp` with ties broken by ID; closed. `InvalidArgument` unless
/// the graph is complete.
pub fn greedy_tsp(snapshot: &Snapshot, source: Option<&str>, weighted: bool) -> Result<Path> {
    let g = snapshot.frozen();
    let start = match source {
        Some(id) => g.index(id)?,
        None if g.n() == 0 => return Ok(Vec::new()),
        None => 0,
    };
    if g.n() == 1 {
        return Ok(to_ids(&g, [start]));
    }
    let dist = complete_matrix(&g, weighted)?;
    Ok(to_ids(&g, greedy(&dist, start)))
}

/// Reachable end nodes for every visited set (bit `v` of `reach[mask]`: some path visiting
/// exactly `mask` ends at `v`), starting anywhere in `starts`.
fn hamilton_table(adj: &[u32], starts: u32) -> Vec<u32> {
    let n = adj.len();
    let mut reach = vec![0u32; 1 << n];
    for v in 0..n {
        if starts & (1 << v) != 0 {
            reach[1 << v] = 1 << v;
        }
    }
    let ticker = Ticker::new();
    for mask in 1..(1usize << n) {
        ticker.tick();
        let mut ends = reach[mask];
        while ends != 0 {
            ticker.tick();
            let v = ends.trailing_zeros() as usize;
            ends &= ends - 1;
            let mut next = adj[v] & !(mask as u32);
            while next != 0 {
                let x = next.trailing_zeros() as usize;
                next &= next - 1;
                reach[mask | (1 << x)] |= 1 << x;
            }
        }
    }
    reach
}

fn hamilton_adj(g: &Frozen) -> Result<Vec<u32>> {
    if g.n() > 22 {
        return Err(Error::InvalidArgument(format!(
            "Hamiltonian search supports at most 22 nodes, got {}",
            g.n()
        )));
    }
    Ok((0..g.n())
        .map(|v| {
            g.out(v)
                .iter()
                .filter(|&&u| u as usize != v)
                .fold(0u32, |m, &u| m | (1 << u))
        })
        .collect())
}

/// Walks back from `end` through `reach`, choosing the smallest possible predecessor.
fn hamilton_walk(adj: &[u32], reach: &[u32], mut mask: usize, mut end: usize) -> Vec<usize> {
    let mut path = vec![end];
    while mask.count_ones() > 1 {
        let prev_mask = mask & !(1 << end);
        let candidates = reach[prev_mask];
        let prev = (0..adj.len())
            .find(|&u| candidates & (1 << u) != 0 && adj[u] & (1 << end) != 0)
            .expect("the table records a predecessor");
        path.push(prev);
        mask = prev_mask;
        end = prev;
    }
    path.reverse();
    path
}

/// A Hamiltonian path (visiting every node once, following arc directions if directed), or
/// `None`. Exact dynamic programming over node subsets: `O(2^n n^2)` operations (`n (n - 1)
/// 2^(n - 2)` extensions on a complete graph) and `4 * 2^n` bytes; at most 22 nodes.
/// Deterministic (smallest possible last node, then smallest predecessors).
pub fn hamiltonian_path(snapshot: &Snapshot) -> Result<Option<Path>> {
    let g = snapshot.frozen();
    let adj = hamilton_adj(&g)?;
    let n = g.n();
    if n == 0 {
        return Ok(Some(Vec::new()));
    }
    let reach = hamilton_table(&adj, (1u32 << n) - 1);
    let full = (1usize << n) - 1;
    let ends = reach[full];
    if ends == 0 {
        return Ok(None);
    }
    let end = ends.trailing_zeros() as usize;
    Ok(Some(to_ids(&g, hamilton_walk(&adj, &reach, full, end))))
}

/// A Hamiltonian cycle as a closed path (first node repeated, starting at the first node in ID
/// order), or `None`. A single node needs a self-loop; two nodes of an undirected graph never
/// form a cycle. Exact dynamic programming; at most 22 nodes.
pub fn hamiltonian_cycle(snapshot: &Snapshot) -> Result<Option<Path>> {
    let g = snapshot.frozen();
    let adj = hamilton_adj(&g)?;
    let n = g.n();
    match n {
        0 => return Ok(None),
        1 => return Ok(g.has_self_loop(0).then(|| to_ids(&g, [0, 0]))),
        2 if !g.directed => return Ok(None),
        _ => {}
    }
    let reach = hamilton_table(&adj, 1);
    let full = (1usize << n) - 1;
    let closing = (0..n).find(|&v| reach[full] & (1 << v) != 0 && adj[v] & 1 != 0);
    Ok(closing.map(|end| {
        let mut path = hamilton_walk(&adj, &reach, full, end);
        path.push(0);
        to_ids(&g, path)
    }))
}

/// Whether a directed graph is a tournament: exactly one arc between every pair of distinct
/// nodes and no self-loops.
pub fn is_tournament(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    if g.edges as u64 != n as u64 * n.saturating_sub(1) as u64 / 2 {
        return Ok(false);
    }
    Ok((0..n).all(|u| {
        let (a, b) = (g.out(u), g.inc(u));
        a.len() + b.len() == n - 1 && super::clustering::common(a, b) == 0
    }))
}

/// A Hamiltonian path of a tournament by insertion, as NetworkX's `tournament.hamiltonian_path`
/// but in a fixed order: nodes are inserted from the last ID to the first, each before the
/// first path node that has no arc to it (`O(n^2)`). `InvalidArgument` unless the graph is a
/// tournament.
pub fn tournament_hamiltonian_path(snapshot: &Snapshot) -> Result<Path> {
    if !is_tournament(snapshot)? {
        return Err(Error::InvalidArgument(
            "the graph is not a tournament".into(),
        ));
    }
    let g = snapshot.frozen();
    let n = g.n();
    let mut path: Vec<usize> = Vec::with_capacity(n);
    let mut successor = vec![false; n];
    for v in (0..n).rev() {
        for &u in g.out(v) {
            successor[u as usize] = true;
        }
        let at = path
            .iter()
            .position(|&u| successor[u])
            .unwrap_or(path.len());
        path.insert(at, v);
        for &u in g.out(v) {
            successor[u as usize] = false;
        }
    }
    Ok(to_ids(&g, path))
}

/// The score sequence of a directed graph: its out-degrees, sorted ascending.
pub fn score_sequence(snapshot: &Snapshot) -> Result<Vec<usize>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let mut scores: Vec<usize> = (0..g.n()).map(|v| g.out(v).len()).collect();
    scores.sort_unstable();
    Ok(scores)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    /// Whether some 2-opt reversal or single relocation lowers the cost of a closed tour,
    /// wherever the tour starts.
    fn improvable(dist: &Dist, tour: &[usize]) -> bool {
        (0..dist.k).any(|start| {
            let mut t = tour[..dist.k].to_vec();
            t.rotate_left(start);
            t.push(t[0]);
            improvable_behind_start(dist, &t)
        })
    }

    fn improvable_behind_start(dist: &Dist, tour: &[usize]) -> bool {
        let k = dist.k;
        let cost = dist.tour_cost(tour);
        for i in 1..k {
            for j in i + 1..k {
                let mut t = tour.to_vec();
                t[i..=j].reverse();
                if dist.tour_cost(&t) < cost {
                    return true;
                }
            }
            for at in 1..k {
                let mut t = tour.to_vec();
                let x = t.remove(i);
                t.insert(at, x);
                if dist.tour_cost(&t) < cost {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn christofides_matches_odd_nodes_beyond_u64_distances() {
        let big = u64::MAX;
        for edges in [
            vec![("a", "b", big), ("b", "c", 1)],
            vec![("a", "b", big), ("b", "c", big), ("c", "d", big)],
            vec![
                ("o", "a", big),
                ("o", "b", big),
                ("o", "c", big),
                ("o", "d", big - 1),
            ],
        ] {
            let mut g = Graph::undirected();
            let mut names: Vec<&str> = edges.iter().flat_map(|&(u, v, _)| [u, v]).collect();
            names.sort_unstable();
            names.dedup();
            g.add_nodes(names.iter().copied()).unwrap();
            g.add_edges(edges.iter().copied()).unwrap();
            let s = g.commit("wide");
            let tour = traveling_salesman_problem(&s, None, true, TspMethod::Christofides, true, 0)
                .unwrap();
            let ids: Vec<&str> = tour.iter().map(|x| &**x).collect();
            assert_eq!(ids.first(), ids.last());
            assert!(names.iter().all(|v| ids.contains(v)));
            // Every edge of these trees is walked once in each direction.
            let twice: u128 = edges.iter().map(|&(_, _, w)| 2 * u128::from(w)).sum();
            assert_eq!(path_weight(&s, &ids, true).unwrap(), twice, "{ids:?}");
        }
    }

    #[test]
    fn unsupported_requests_fail_before_the_closure() {
        let empty = |n: usize, directed: bool| {
            let mut g = Graph::new(directed);
            g.add_nodes((0..n).map(|i| format!("{i:02}"))).unwrap();
            g.commit("empty")
        };
        // Disconnected, so a closure would fail with NotConnected first.
        assert!(matches!(
            traveling_salesman_problem(&empty(17, true), None, true, TspMethod::Exact, true, 0),
            Err(Error::InvalidArgument(_))
        ));
        for n in [1, 2] {
            assert_eq!(
                traveling_salesman_problem(
                    &empty(n, true),
                    None,
                    true,
                    TspMethod::Christofides,
                    true,
                    0
                ),
                Err(Error::RequiresUndirected)
            );
        }
        // The limit counts the chosen nodes, not the graph.
        let mut g = Graph::undirected();
        let names: Vec<String> = (0..20).map(|i| format!("{i:02}")).collect();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges(names.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
            .unwrap();
        let path = g.commit("path");
        let tour = traveling_salesman_problem(
            &path,
            Some(&["00", "05", "09"]),
            true,
            TspMethod::Exact,
            true,
            0,
        )
        .unwrap();
        assert_eq!(
            path_weight(&path, &tour.iter().map(|x| &**x).collect::<Vec<_>>(), true).unwrap(),
            18
        );
        let all: Vec<&str> = names.iter().map(String::as_str).collect();
        assert!(matches!(
            traveling_salesman_problem(&path, Some(&all[..17]), true, TspMethod::Exact, true, 0),
            Err(Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn two_opt_leaves_no_improving_move_even_on_three_nodes() {
        let mut g = Graph::directed();
        g.add_nodes(["a", "b", "c"]).unwrap();
        g.add_edges([
            ("a", "b", 1),
            ("a", "c", 2),
            ("b", "a", 1),
            ("b", "c", 3),
            ("c", "a", 2),
            ("c", "b", 1),
        ])
        .unwrap();
        let s = g.commit("asymmetric");
        let tour = traveling_salesman_problem(&s, None, true, TspMethod::TwoOpt, true, 0).unwrap();
        let ids: Vec<&str> = tour.iter().map(|x| &**x).collect();
        assert_eq!(ids, ["a", "c", "b", "a"]);
        assert_eq!(path_weight(&s, &ids, true).unwrap(), 4);
        // Random asymmetric and symmetric matrices of 2 to 7 nodes.
        let mut rng = Rng::new(127);
        for round in 0..400 {
            let k = 2 + rng.below(6) as usize;
            let mut d = vec![0u128; k * k];
            for i in 0..k {
                for j in 0..k {
                    if i < j || (round % 2 == 0 && i != j) {
                        d[i * k + j] = u128::from(1 + rng.below(9));
                    }
                }
            }
            if round % 2 == 1 {
                for i in 0..k {
                    for j in 0..i {
                        d[i * k + j] = d[j * k + i];
                    }
                }
            }
            let dist = Dist { k, d };
            let start = greedy(&dist, 0);
            let tour = local_search(&dist, start.clone());
            assert!(!improvable(&dist, &tour), "{tour:?}");
            assert!(dist.tour_cost(&tour) <= dist.tour_cost(&start));
            let mut sorted = tour[..k].to_vec();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..k).collect::<Vec<_>>());
            assert_eq!((tour[0], tour[k]), (0, 0));
        }
    }

    /// Distances of `base` plus `extra`, which lists the ordered pairs row by row.
    fn shifted(k: usize, extra: &[u128], base: u128) -> Dist {
        let mut extra = extra.iter();
        let mut d = vec![0; k * k];
        for i in 0..k * k {
            if i / k != i % k {
                d[i] = base + extra.next().unwrap();
            }
        }
        Dist { k, d }
    }

    /// The first node once kept its place between its neighbors.
    #[test]
    fn two_opt_also_moves_the_first_node() {
        let extra = [2, 2, 1, 1, 1, 0, 0, 0, 0, 1, 0, 0, 1, 0, 1, 0, 3, 1, 0, 2];
        let dist = shifted(5, &extra, 4);
        let stuck = vec![0, 4, 2, 3, 1, 0];
        assert_eq!(dist.tour_cost(&stuck), 22);
        let tour = local_search(&dist, stuck);
        assert_eq!((tour[0], tour[5]), (0, 0));
        assert!(dist.tour_cost(&tour) <= 21, "{tour:?}");
        assert!(!improvable(&dist, &tour), "{tour:?}");
    }

    /// Every tour of `k` nodes costs `k * base` more, so no decision may depend on `base`. The
    /// difference of two large costs was once taken after rounding both.
    #[test]
    fn threshold_accepting_does_not_depend_on_a_constant() {
        let extra = [0, 2, 0, 1, 4, 3, 0, 1, 0, 0, 0, 4];
        for base in [5, 1 << 61, 1 << 100] {
            let dist = shifted(4, &extra, base);
            let start = greedy(&dist, 0);
            let mut rng = Rng::new(0);
            let (mut first, mut second) = (start.clone(), start.clone());
            swap_move(&mut first, &mut rng);
            second.clone_from(&first);
            swap_move(&mut second, &mut rng);
            let cost = |t: &[usize]| dist.tour_cost(t);
            assert_eq!(cost(&first) + 3, cost(&start));
            assert_eq!(second, start);
            assert!(within_threshold(cost(&first), cost(&start), 1.0));
            assert!(!within_threshold(cost(&second), cost(&first), 1.0));
            assert!(within_threshold(cost(&first) + 1, cost(&first), 1.0));
        }
        let mut random = Rng::new(777);
        for seed in 0..20 {
            let k = 3 + random.below(5) as usize;
            let extra: Vec<u128> = (0..k * (k - 1))
                .map(|_| u128::from(random.below(5)))
                .collect();
            let tour = |base| {
                let dist = shifted(k, &extra, base);
                threshold_accepting(&dist, greedy(&dist, 0), &mut Rng::new(seed))
            };
            assert_eq!(tour(5), tour(1 << 61));
        }
    }
}
