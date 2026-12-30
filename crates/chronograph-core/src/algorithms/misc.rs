//! Miscellaneous measures: Markov blankets, maximum weight cliques, communicability
//! betweenness, the linear sum assignment problem, and the neighbourhood function (exact or by
//! HyperANF) with the effective diameter.

use super::components::weak_components;
use super::fixed::{Exact, Scale, with_exact};
use super::memory::{check_dense, square};
use super::portable::{ln, times_pow2};
use super::spectral::nonnegative_expm;
use super::{NodeMap, Nodes, require_directed, require_undirected, to_ids, to_map};
use crate::cancel::{Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

#[cfg(test)]
thread_local! {
    static BLANKET_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LOCAL_SLOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The Markov blanket of `node` in a directed graph (a Bayesian network): its parents, its
/// children and the other parents of its children, sorted.
pub fn markov_blanket(snapshot: &Snapshot, node: &str) -> Result<Nodes> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let v = g.index(node)?;
    let parents = g.inc(v);
    let children = g.out(v);
    #[cfg(test)]
    BLANKET_VISITS.set(BLANKET_VISITS.get() + parents.len());
    if children.is_empty() {
        return Ok(to_ids(&g, parents.iter().map(|&p| p as usize)));
    }
    let mut keep = vec![false; g.n()];
    for &p in parents {
        keep[p as usize] = true;
    }
    for &c in children {
        keep[c as usize] = true;
        for &p in g.inc(c as usize) {
            keep[p as usize] = true;
        }
    }
    keep[v] = false;
    #[cfg(test)]
    BLANKET_VISITS.set(BLANKET_VISITS.get() + keep.len());
    Ok(to_ids(&g, (0..g.n()).filter(|&x| keep[x])))
}

/// A maximum weight clique and its weight, by NetworkX's branch and bound (`max_weight_clique`):
/// nodes by decreasing degree, greedy independent-set coloring bounds. Node weights are
/// `weights` (every node required) or 1 each; nodes of weight 0 never join. Self-loops are
/// ignored. Undirected graphs only; the clique is sorted.
pub fn max_weight_clique(
    snapshot: &Snapshot,
    weights: Option<&[(&str, u64)]>,
) -> Result<(Nodes, u128)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let weight: Vec<u128> = match weights {
        None => vec![1; n],
        Some(pairs) => super::node_values(&g, pairs)?
            .into_iter()
            .enumerate()
            .map(|(v, x)| {
                x.map(u128::from).ok_or_else(|| {
                    Error::InvalidArgument(format!("node {:?} has no weight", &*g.ids[v]))
                })
            })
            .collect::<Result<_>>()?,
    };
    let adj = |u: usize, v: usize| u != v && g.has_edge(u, v);
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&v| std::cmp::Reverse(g.degree(v)));
    order.retain(|&v| weight[v] > 0);
    // Nodes of P worth branching on: those not covered by greedy color classes whose minimum
    // weights already sum to at most `target`.
    let branching = |p: &[usize], target: i128| -> Vec<usize> {
        let mut residual: Vec<(usize, u128)> = p.iter().map(|&v| (v, weight[v])).collect();
        let mut total: i128 = 0;
        while !residual.is_empty() {
            let mut class: Vec<usize> = Vec::new();
            let mut rest: Vec<usize> = (0..residual.len()).collect();
            while let Some(&first) = rest.first() {
                g.tick();
                class.push(first);
                let v = residual[first].0;
                rest.retain(|&i| i != first && !adj(v, residual[i].0));
            }
            let least = class.iter().map(|&i| residual[i].1).min().unwrap_or(0);
            total += least as i128;
            if total > target {
                break;
            }
            for &i in &class {
                residual[i].1 -= least;
            }
            residual.retain(|&(_, r)| r != 0);
        }
        residual.into_iter().map(|(v, _)| v).collect()
    };
    let (mut best, mut best_weight): (Vec<usize>, u128) = (Vec::new(), 0);
    // Explicit-stack version of NetworkX's recursive `expand`.
    struct Frame {
        clique: Vec<usize>,
        weight: u128,
        p: Vec<usize>,
        branch: Vec<usize>,
    }
    let first = branching(&order, 0);
    let mut stack = vec![Frame {
        clique: Vec::new(),
        weight: 0,
        p: order,
        branch: first,
    }];
    while let Some(top) = stack.last_mut() {
        let Some(v) = top.branch.pop() else {
            stack.pop();
            continue;
        };
        top.p.retain(|&x| x != v);
        let mut clique = top.clique.clone();
        clique.push(v);
        let w = top.weight + weight[v];
        let p: Vec<usize> = top.p.iter().copied().filter(|&x| adj(v, x)).collect();
        if w > best_weight {
            best = clique.clone();
            best_weight = w;
        }
        let branch = branching(&p, best_weight as i128 - w as i128);
        stack.push(Frame {
            clique,
            weight: w,
            p,
            branch,
        });
    }
    best.sort_unstable();
    Ok((to_ids(&g, best), best_weight))
}

/// Communicability betweenness centrality (Estrada, Higham and Hamberg), as NetworkX's: for
/// each node `r`, the sum over ordered pairs `p != q` (both other than `r`) of the share of
/// walks from `p` to `q` that pass through `r`, `(G_pq - G_pq(r)) / G_pq` with `G = exp(A)`
/// (`A` unweighted, a self-loop as 1) and `G(r)` computed without `r`'s edges, divided by
/// `(n - 1)^2 - (n - 1)` when `n > 2`. Pairs in different components contribute 0 (NetworkX
/// gives NaN). The exponentials are computed with nonnegative terms only (a Taylor polynomial
/// raised to a power of two by squaring, as [`communicability`](super::communicability) does), so
/// even the tiny `G_pq` of distant pairs keep a small relative error and every share lies in
/// `[0, 1]`; `Overflow`
/// if some `G_pq` is below about `2^-960` times the largest value (very long paths), where no
/// share can be computed reliably. Undirected graphs; `O(n + m)` setup and `O(k^4 log k)`
/// per component of size `k >= 3`.
pub fn communicability_betweenness_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let mut score = vec![0.0f64; n];
    // Every neighbor belongs to the current component, so no old entry can be read.
    let mut local = vec![0; n];
    #[cfg(test)]
    LOCAL_SLOTS.set(LOCAL_SLOTS.get() + local.len());
    // Smallest denominator, relative to the largest entry, whose relative error stays small.
    let reliable = times_pow2(1.0, -960);
    for comp in weak_components(&g) {
        let k = comp.len();
        if k < 3 {
            continue;
        }
        for (i, &v) in comp.iter().enumerate() {
            local[v] = i;
        }
        // The graph with and without a node, an exponential, and two matrices to compute one.
        check_dense(k, k, 5 * size_of::<f64>())?;
        let mut a = square(k, 0.0f64)?;
        let mut cut = square(k, 0.0f64)?;
        for (i, &v) in comp.iter().enumerate() {
            for &u in g.out(v) {
                a[i * k + local[u as usize]] = 1.0;
            }
        }
        let (full, full_exp) = nonnegative_expm(&a, k)?;
        if full.iter().any(|&x| x < reliable) {
            return Err(Error::Overflow("communicability range"));
        }
        for r in 0..k {
            cut.copy_from_slice(&a);
            for x in 0..k {
                cut[r * k + x] = 0.0;
                cut[x * k + r] = 0.0;
            }
            let (without, without_exp) = nonnegative_expm(&cut, k)?;
            let ratio = times_pow2(1.0, without_exp - full_exp);
            let mut total = 0.0;
            for p in 0..k {
                g.tick_by(1 + k / 16);
                for q in 0..k {
                    if p != q && p != r && q != r {
                        let rest = without[p * k + q] * ratio;
                        total += ((full[p * k + q] - rest) / full[p * k + q]).clamp(0.0, 1.0);
                    }
                }
            }
            score[comp[r]] = total;
        }
    }
    if n > 2 {
        let scale = 1.0 / ((n as f64 - 1.0).powi(2) - (n as f64 - 1.0));
        score.iter_mut().for_each(|x| *x *= scale);
    }
    Ok(to_map(&g, score.into_iter().enumerate()))
}

/// Solves the linear sum assignment problem on a rectangular cost matrix (rows of equal
/// length, finite costs): pairs each row with a distinct column (or each column with a distinct
/// row, whichever are fewer) minimizing the total cost, or maximizing it with `maximize`, by
/// shortest augmenting paths with potentials (`O(n^2 m)` for `n <= m`). Returns the row indexes
/// (ascending) and their columns, as SciPy's `linear_sum_assignment`.
///
/// The total is optimal exactly, not up to rounding: potentials and path lengths are integers
/// that count units of the lowest set bit of any cost, 64 or 128 bits wide for costs of similar
/// magnitude and wider (and slower) for costs that differ by more than about `10^20`.
pub fn linear_sum_assignment(
    cost: &[Vec<f64>],
    maximize: bool,
) -> Result<(Vec<usize>, Vec<usize>)> {
    let ticker = Ticker::new();
    let rows = cost.len();
    let cols = cost.first().map_or(0, Vec::len);
    if cost.iter().any(|r| r.len() != cols) {
        return Err(Error::InvalidArgument(
            "the cost matrix rows differ in length".into(),
        ));
    }
    if cost.iter().flatten().any(|x| !x.is_finite()) {
        return Err(Error::InvalidArgument("costs must be finite".into()));
    }
    if rows == 0 || cols == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let transpose = rows > cols;
    let (n, m) = if transpose {
        (cols, rows)
    } else {
        (rows, cols)
    };
    let scale = Scale::of(cost.iter().flatten().copied(), ASSIGNMENT_TERMS);
    let mut cells = Vec::with_capacity(n * m);
    for i in 0..n {
        ticker.tick_by(1 + m / 8);
        for j in 0..m {
            let x = if transpose { cost[j][i] } else { cost[i][j] };
            cells.push(scale.split(if maximize { -x } else { x }));
        }
    }
    let column = with_exact!(scale.bits, assign(&cells, n, m));
    let pairs = column.into_iter().enumerate();
    let mut pairs: Vec<(usize, usize)> = if transpose {
        pairs.map(|(i, j)| (j, i)).collect()
    } else {
        pairs.collect()
    };
    pairs.sort_unstable();
    Ok(pairs.into_iter().unzip())
}

/// Bound on the numbers of [`assign`] as a multiple of the largest cost magnitude `C`.
///
/// Before each search some column is free, and free columns have potential 0. Reduced costs are
/// nonnegative, so every row's potential is at most `C`; matched pairs have reduced cost 0, so it
/// is at least `-C` and the columns' are within `[-2C, 0]`. The shortest path to a free column
/// lies within `[-C, C]`, and a tentative one is a path length minus a row's potential plus a
/// cost minus a column's potential: at most `5C`. The last search moves the potentials to at most
/// `3C` and `4C`.
const ASSIGNMENT_TERMS: u128 = 8;

/// The column of every row in an optimal assignment of the `n x m` matrix `cells` (`n <= m`,
/// row by row, as [`Scale::split`] gives the costs). Adds the rows one at a time: Dijkstra's
/// algorithm on the reduced costs, which the potentials keep nonnegative, finds the shortest
/// alternating path from the new row to a free column (ties to the smaller column). See
/// `potentials.rs` for the method.
fn assign<T: Exact>(cells: &[(i64, u32)], n: usize, m: usize) -> Vec<usize> {
    let ticker = Ticker::new();
    const FREE: usize = usize::MAX;
    let mut row_potential = vec![T::zero(); n];
    let mut column_potential = vec![T::zero(); m];
    let mut row_of = vec![FREE; m];
    let mut column_of = vec![FREE; n];
    // Of the search in progress: path lengths, the row before each column and the settled
    // columns.
    let mut length = vec![T::zero(); m];
    let mut before = vec![0usize; m];
    let mut settled = vec![false; m];
    let mut order: Vec<usize> = Vec::new();
    for start in 0..n {
        settled.fill(false);
        order.clear();
        let mut row = start;
        let mut reached = T::zero();
        let last = loop {
            ticker.tick_by(1 + m / 16);
            let base = reached.sub(row_potential[row]);
            let costs = &cells[row * m..(row + 1) * m];
            let mut nearest: Option<(T, usize)> = None;
            for j in 0..m {
                if settled[j] {
                    continue;
                }
                let (mantissa, shift) = costs[j];
                let through = base
                    .add(T::from_parts(mantissa, shift))
                    .sub(column_potential[j]);
                if order.is_empty() || through < length[j] {
                    length[j] = through;
                    before[j] = row;
                }
                if nearest.is_none_or(|(least, _)| length[j] < least) {
                    nearest = Some((length[j], j));
                }
            }
            let (least, j) = nearest.expect("a column is free: there are at least as many as rows");
            reached = least;
            settled[j] = true;
            order.push(j);
            if row_of[j] == FREE {
                break j;
            }
            row = row_of[j];
        };
        row_potential[start] = reached;
        for &j in &order[..order.len() - 1] {
            let slack = reached.sub(length[j]);
            let row = row_of[j];
            row_potential[row] = row_potential[row].add(slack);
            column_potential[j] = column_potential[j].sub(slack);
        }
        let mut j = last;
        loop {
            let row = before[j];
            row_of[j] = row;
            let next = std::mem::replace(&mut column_of[row], j);
            if row == start {
                break;
            }
            j = next;
        }
    }
    column_of
}

/// HyperLogLog counter with `2^b` registers.
#[derive(Clone)]
struct Hll {
    regs: Vec<u8>,
    b: u32,
}

impl Hll {
    fn new(b: u32) -> Hll {
        Hll {
            regs: vec![0; 1 << b],
            b,
        }
    }

    fn add(&mut self, hash: u64) {
        let j = (hash >> (64 - self.b)) as usize;
        let rest = hash << self.b;
        let rank = (rest.leading_zeros().min(64 - self.b) + 1) as u8;
        self.regs[j] = self.regs[j].max(rank);
    }

    fn union(&mut self, other: &Hll) -> bool {
        let mut changed = false;
        for (a, &b) in self.regs.iter_mut().zip(&other.regs) {
            if b > *a {
                *a = b;
                changed = true;
            }
        }
        changed
    }

    fn estimate(&self) -> f64 {
        poll_by(1 + self.regs.len() / 16);
        let m = self.regs.len() as f64;
        let alpha = match self.regs.len() {
            16 => 0.673,
            32 => 0.697,
            64 => 0.709,
            _ => 0.7213 / (1.0 + 1.079 / m),
        };
        let sum: f64 = self.regs.iter().map(|&r| 2f64.powi(-i32::from(r))).sum();
        let raw = alpha * m * m / sum;
        let zeros = self.regs.iter().filter(|&&r| r == 0).count();
        if raw <= 2.5 * m && zeros > 0 {
            m * ln(m / zeros as f64)
        } else {
            raw
        }
    }
}

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The neighbourhood function `N(t)`: the number of ordered pairs `(u, v)` (including `u = v`)
/// with `v` reachable from `u` in at most `t` hops, for `t = 0, 1, ...` until it stops growing
/// (or up to `max_distance`). Exact by a breadth-first search from every node (`O(n m)`), or
/// estimated by HyperANF (Boldi, Rosa and Vigna) with `2^log2m` HyperLogLog registers per node
/// (`log2m` in `4..=16`; relative standard error about `1.04 / sqrt(2^log2m)`), seeded.
pub fn neighborhood_function(
    snapshot: &Snapshot,
    exact: bool,
    log2m: u32,
    seed: u64,
    max_distance: Option<usize>,
) -> Result<Vec<f64>> {
    if !(4..=16).contains(&log2m) {
        return Err(Error::InvalidArgument(format!(
            "log2m must be in 4..=16, got {log2m}"
        )));
    }
    let g = snapshot.frozen();
    let n = g.n();
    let limit = max_distance.unwrap_or(usize::MAX);
    if exact {
        let mut counts: Vec<u128> = vec![0];
        let mut dist = vec![usize::MAX; n];
        let mut queue = std::collections::VecDeque::new();
        for s in 0..n {
            g.tick_by(1 + n / 64);
            dist.iter_mut().for_each(|d| *d = usize::MAX);
            dist[s] = 0;
            queue.push_back(s);
            while let Some(x) = queue.pop_front() {
                let d = dist[x];
                if counts.len() <= d {
                    counts.resize(d + 1, 0);
                }
                counts[d] += 1;
                if d == limit {
                    continue;
                }
                for &y in g.out(x) {
                    if dist[y as usize] == usize::MAX {
                        dist[y as usize] = d + 1;
                        queue.push_back(y as usize);
                    }
                }
            }
        }
        let mut acc = 0u128;
        return Ok(counts
            .into_iter()
            .map(|c| {
                acc += c;
                acc as f64
            })
            .collect());
    }
    let salt = splitmix(seed);
    let mut counters: Vec<Hll> = (0..n)
        .map(|v| {
            g.tick_by(1 + (1 << log2m) / 256);
            let mut c = Hll::new(log2m);
            c.add(splitmix(v as u64 ^ salt));
            c
        })
        .collect();
    let mut out = vec![counters.iter().map(Hll::estimate).sum::<f64>()];
    let mut t = 0;
    while t < limit {
        let mut next: Vec<Hll> = Vec::with_capacity(n);
        for counter in &counters {
            g.tick_by(1 + counter.regs.len() / 256);
            next.push(counter.clone());
        }
        let mut changed = false;
        for v in 0..n {
            for &u in g.out(v) {
                g.tick_by(1 + next[v].regs.len() / 256);
                changed |= next[v].union(&counters[u as usize]);
            }
        }
        if !changed {
            break;
        }
        counters = next;
        // Switching from linear counting to raw HLL can lower the estimate, but
        // every pair already reached is still reachable at the next hop.
        let estimate = counters.iter().map(Hll::estimate).sum::<f64>();
        out.push(estimate.max(out[out.len() - 1]));
        t += 1;
    }
    Ok(out)
}

/// The effective diameter: the (linearly interpolated) number of hops within which a fraction
/// `alpha` of the ordered pairs of distinct nodes that are connected by a path are connected,
/// from [`neighborhood_function`] (exact or HyperANF). 0 when no such pair exists.
pub fn effective_diameter(
    snapshot: &Snapshot,
    alpha: f64,
    exact: bool,
    log2m: u32,
    seed: u64,
) -> Result<f64> {
    if !(alpha > 0.0 && alpha <= 1.0) {
        return Err(Error::InvalidArgument(format!(
            "alpha must be in (0, 1], got {alpha}"
        )));
    }
    let nf = neighborhood_function(snapshot, exact, log2m, seed, None)?;
    let base = nf[0];
    let total = nf[nf.len() - 1] - base;
    if total <= 0.0 {
        return Ok(0.0);
    }
    let goal = alpha * total;
    for t in 1..nf.len() {
        let (lo, hi) = (nf[t - 1] - base, nf[t] - base);
        if hi >= goal {
            return Ok(if hi > lo {
                (t - 1) as f64 + (goal - lo) / (hi - lo)
            } else {
                t as f64
            });
        }
    }
    Ok((nf.len() - 1) as f64)
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;
    use crate::rational::Rational;

    #[test]
    fn sink_blanket_visits_only_parents() {
        for count in [0, 1, 32] {
            let mut graph = crate::Graph::directed();
            graph.add_node("sink").unwrap();
            let parents: Vec<_> = (0..count).map(|i| format!("parent{i:02}")).collect();
            for p in &parents {
                graph.add_node(p).unwrap();
                graph.add_edge(p, "sink", 1).unwrap();
            }
            for i in 0..64 {
                graph.add_node(&format!("other{i}")).unwrap();
            }
            let snapshot = graph.commit("in-star");
            BLANKET_VISITS.set(0);
            let result = markov_blanket(&snapshot, "sink").unwrap();
            assert!(
                result
                    .iter()
                    .map(|p| &**p)
                    .eq(parents.iter().map(String::as_str))
            );
            assert_eq!(BLANKET_VISITS.get(), count);
        }
    }

    #[test]
    fn communicability_initializes_local_slots_once_across_triangles() {
        // Off-diagonal entries of exp(A) on K3 and on the edge left after cutting a vertex.
        let full = (2.0_f64.exp() - (-1.0_f64).exp()) / 3.0;
        let share = 1.0 - 1.0_f64.sinh() / full;
        for triangles in [1, 2, 16] {
            let snapshot = crate::algorithms::generators::caveman_graph(triangles, 3).unwrap();
            let n = triangles * 3;
            LOCAL_SLOTS.set(0);
            let scores = communicability_betweenness_centrality(&snapshot).unwrap();
            let expected = 2.0 * share / ((n - 1) * (n - 2)) as f64;
            assert_eq!(scores.len(), n);
            assert!(scores.values().all(|x| (x - expected).abs() < 1e-14));
            assert_eq!(LOCAL_SLOTS.get(), n);
        }
    }

    /// The smallest and largest exact total over all ways to pair every row with a column of its
    /// own (`cost` has at most as many rows as columns).
    fn brute_force(cost: &[Vec<Rational>]) -> (Rational, Rational) {
        fn go(
            cost: &[Vec<Rational>],
            row: usize,
            used: &mut Vec<bool>,
            sum: &Rational,
            out: &mut Option<(Rational, Rational)>,
        ) {
            if row == cost.len() {
                let (low, high) = out.get_or_insert_with(|| (sum.clone(), sum.clone()));
                if sum < low {
                    *low = sum.clone();
                }
                if sum > high {
                    *high = sum.clone();
                }
                return;
            }
            for c in 0..used.len() {
                if !used[c] {
                    used[c] = true;
                    go(cost, row + 1, used, &(sum + &cost[row][c]), out);
                    used[c] = false;
                }
            }
        }
        let mut out = None;
        let mut used = vec![false; cost[0].len()];
        go(cost, 0, &mut used, &Rational::zero(), &mut out);
        out.expect("at most as many rows as columns")
    }

    /// Checks both objectives, on `cost` and transposed, against [`brute_force`].
    fn check_assignment(cost: &[Vec<f64>]) {
        let flip = |cost: &[Vec<f64>]| -> Vec<Vec<f64>> {
            (0..cost[0].len())
                .map(|j| cost.iter().map(|row| row[j]).collect())
                .collect()
        };
        let exact = |x: f64| Rational::from_f64(x).unwrap();
        let wide = if cost.len() <= cost[0].len() {
            cost.to_vec()
        } else {
            flip(cost)
        };
        let rational: Vec<Vec<Rational>> = wide
            .iter()
            .map(|row| row.iter().map(|&x| exact(x)).collect())
            .collect();
        let (low, high) = brute_force(&rational);
        for cost in [&wide, &flip(&wide)] {
            for (maximize, want) in [(false, &low), (true, &high)] {
                let (rows, cols) = linear_sum_assignment(cost, maximize).unwrap();
                assert_eq!(rows.len(), wide.len());
                assert!(rows.windows(2).all(|w| w[0] < w[1]));
                let mut distinct = cols.clone();
                distinct.sort_unstable();
                distinct.dedup();
                assert_eq!(distinct.len(), cols.len());
                let total = rows
                    .iter()
                    .zip(&cols)
                    .fold(Rational::zero(), |sum, (&i, &j)| &sum + &exact(cost[i][j]));
                assert_eq!(total, *want, "{cost:?}, maximize: {maximize}");
            }
        }
    }

    #[test]
    fn assignments_of_huge_costs_terminate_and_are_optimal() {
        for x in [1.0, 1e308, f64::MAX] {
            check_assignment(&[vec![-x, x], vec![-x, x]]);
        }
        // Random matrices of multiples of 2^1020.
        let unit = 2f64.powi(1020);
        let mut rng = Rng::new(139);
        for _ in 0..200 {
            let (r, c) = (1 + rng.below(4) as usize, 1 + rng.below(4) as usize);
            let cost: Vec<Vec<f64>> = (0..r)
                .map(|_| {
                    (0..c)
                        .map(|_| (rng.below(15) as f64 - 7.0) * unit)
                        .collect()
                })
                .collect();
            check_assignment(&cost);
        }
    }

    /// Scaling the costs to a common magnitude once lost the small ones, and rounding any that
    /// differ by more than `2^53`.
    #[test]
    fn assignments_are_optimal_for_costs_of_every_magnitude() {
        for cost in [
            vec![vec![1e-30, 0.0, 1e308]],
            vec![vec![1e-30, 0.0, 1e308], vec![0.0, 1e-30, 1e308]],
            vec![vec![1.0, 1e16], vec![1e16, 2e16]],
            vec![vec![f64::MAX, 5e-324, 0.0], vec![f64::MIN, 0.0, 5e-324]],
        ] {
            check_assignment(&cost);
        }
        let mut rng = Rng::new(281);
        for (low, high) in [(0, 0), (0, 60), (-60, 0), (-120, 30), (-1074, 1000)] {
            for _ in 0..60 {
                let (r, c) = (1 + rng.below(4) as usize, 1 + rng.below(5) as usize);
                // Powers of two and small multiples of them: many ties and near ties.
                let cost: Vec<Vec<f64>> = (0..r)
                    .map(|_| {
                        (0..c)
                            .map(|_| {
                                let e = low + rng.below((high - low + 1) as u64) as i64;
                                times_pow2(rng.below(9) as f64 - 4.0, e)
                            })
                            .collect()
                    })
                    .collect();
                check_assignment(&cost);
            }
        }
    }
}
