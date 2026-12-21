//! Miscellaneous measures: Markov blankets, maximum weight cliques, communicability
//! betweenness, the linear sum assignment problem, and the neighbourhood function (exact or by
//! HyperANF) with the effective diameter.

use super::components::weak_components;
use super::spectral::{nonnegative_expm, times_pow2};
use super::{NodeMap, Nodes, require_directed, require_undirected, to_ids, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// The Markov blanket of `node` in a directed graph (a Bayesian network): its parents, its
/// children and the other parents of its children, sorted.
pub fn markov_blanket(snapshot: &Snapshot, node: &str) -> Result<Nodes> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let v = g.index(node)?;
    let mut keep = vec![false; g.n()];
    for &p in g.inc(v) {
        keep[p as usize] = true;
    }
    for &c in g.out(v) {
        keep[c as usize] = true;
        for &p in g.inc(c as usize) {
            keep[p as usize] = true;
        }
    }
    keep[v] = false;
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
        Some(pairs) => {
            let mut w: Vec<Option<u128>> = vec![None; n];
            for &(id, x) in pairs {
                w[g.index(id)?] = Some(u128::from(x));
            }
            w.iter()
                .enumerate()
                .map(|(v, x)| {
                    x.ok_or_else(|| {
                        Error::InvalidArgument(format!("node {:?} has no weight", &*g.ids[v]))
                    })
                })
                .collect::<Result<_>>()?
        }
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
/// share can be computed reliably. Undirected graphs; `O(n^4 log n)` over the largest
/// component.
pub fn communicability_betweenness_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let mut score = vec![0.0f64; n];
    // Smallest denominator, relative to the largest entry, whose relative error stays small.
    let reliable = times_pow2(1.0, -960);
    for comp in weak_components(&g) {
        let k = comp.len();
        if k < 3 {
            continue;
        }
        let mut local = vec![usize::MAX; n];
        for (i, &v) in comp.iter().enumerate() {
            local[v] = i;
        }
        let mut a = vec![0.0f64; k * k];
        for (i, &v) in comp.iter().enumerate() {
            for &u in g.out(v) {
                a[i * k + local[u as usize]] = 1.0;
            }
        }
        let (full, full_exp) = nonnegative_expm(&a, k);
        if full.iter().any(|&x| x < reliable) {
            return Err(Error::Overflow("communicability range"));
        }
        for r in 0..k {
            let mut cut = a.clone();
            for x in 0..k {
                cut[r * k + x] = 0.0;
                cut[x * k + r] = 0.0;
            }
            let (without, without_exp) = nonnegative_expm(&cut, k);
            let ratio = times_pow2(1.0, without_exp - full_exp);
            let mut total = 0.0;
            for p in 0..k {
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
/// shortest augmenting paths with potentials (`O(n^2 m)`). Returns the row indexes (ascending)
/// and their columns, as SciPy's `linear_sum_assignment`. The costs are scaled by the power of
/// two that brings the largest magnitude below 2, which changes no comparison but keeps the
/// potentials and reduced costs far from overflow.
pub fn linear_sum_assignment(
    cost: &[Vec<f64>],
    maximize: bool,
) -> Result<(Vec<usize>, Vec<usize>)> {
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
    let top = cost.iter().flatten().fold(0.0f64, |m, x| m.max(x.abs()));
    let scale = if top > 0.0 {
        let e = ((top.to_bits() >> 52) & 0x7ff) as i64 - 1023;
        f64::from_bits(((1023 - e.clamp(-1022, 1022)) as u64) << 52)
    } else {
        1.0
    };
    let at = |i: usize, j: usize| -> f64 {
        let x = if transpose { cost[j][i] } else { cost[i][j] };
        (if maximize { -x } else { x }) * scale
    };
    // 1-based Hungarian algorithm (e-maxx), n <= m.
    let mut u = vec![0.0f64; n + 1];
    let mut v = vec![0.0f64; m + 1];
    let mut p = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::INFINITY;
            let mut j1 = 0;
            for j in 1..=m {
                if !used[j] {
                    let cur = at(i0 - 1, j - 1) - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            if j1 == 0 || !delta.is_finite() {
                // Every unused column is unreachable or the reduced costs left the float range:
                // no augmenting path can be priced. Never loop on it.
                return Err(Error::NoConvergence(i as u32));
            }
            for j in 0..=m {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut pairs: Vec<(usize, usize)> = (1..=m)
        .filter(|&j| p[j] != 0)
        .map(|j| {
            if transpose {
                (j - 1, p[j] - 1)
            } else {
                (p[j] - 1, j - 1)
            }
        })
        .collect();
    pairs.sort_unstable();
    Ok(pairs.into_iter().unzip())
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
            m * (m / zeros as f64).ln()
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
    let g = snapshot.frozen();
    let n = g.n();
    let limit = max_distance.unwrap_or(usize::MAX);
    if exact {
        let mut counts: Vec<u128> = vec![0];
        let mut dist = vec![usize::MAX; n];
        let mut queue = std::collections::VecDeque::new();
        for s in 0..n {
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
    if !(4..=16).contains(&log2m) {
        return Err(Error::InvalidArgument(format!(
            "log2m must be in 4..=16, got {log2m}"
        )));
    }
    let salt = splitmix(seed);
    let mut counters: Vec<Hll> = (0..n)
        .map(|v| {
            let mut c = Hll::new(log2m);
            c.add(splitmix(v as u64 ^ salt));
            c
        })
        .collect();
    let mut out = vec![counters.iter().map(Hll::estimate).sum::<f64>()];
    let mut t = 0;
    while t < limit {
        let mut next = counters.clone();
        let mut changed = false;
        for v in 0..n {
            for &u in g.out(v) {
                changed |= next[v].union(&counters[u as usize]);
            }
        }
        if !changed {
            break;
        }
        counters = next;
        out.push(counters.iter().map(Hll::estimate).sum());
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

    /// The smallest and largest sum of `k[i][perm[i]]` over all row-to-column injections.
    fn brute_force(k: &[Vec<i64>]) -> (i64, i64) {
        fn go(k: &[Vec<i64>], row: usize, used: &mut Vec<bool>, sum: i64, out: &mut (i64, i64)) {
            if row == k.len() {
                *out = (out.0.min(sum), out.1.max(sum));
                return;
            }
            for c in 0..used.len() {
                if !used[c] {
                    used[c] = true;
                    go(k, row + 1, used, sum + k[row][c], out);
                    used[c] = false;
                }
            }
        }
        let mut out = (i64::MAX, i64::MIN);
        go(k, 0, &mut vec![false; k[0].len()], 0, &mut out);
        out
    }

    #[test]
    fn assignments_of_huge_costs_terminate_and_are_optimal() {
        for x in [1.0, 1e308, f64::MAX] {
            for maximize in [false, true] {
                let s = if maximize { -1.0 } else { 1.0 };
                let cost = vec![vec![-x * s, x * s], vec![-x * s, x * s]];
                let (rows, cols) = linear_sum_assignment(&cost, maximize).unwrap();
                assert_eq!(rows, [0, 1]);
                let mut c = cols.clone();
                c.sort_unstable();
                assert_eq!(c, [0, 1]);
            }
        }
        // Random matrices of multiples of 2**1020: sums exact in units, optimal by enumeration.
        let unit = 2f64.powi(1020);
        let mut rng = Rng::new(139);
        for _ in 0..300 {
            let (r, c) = (1 + rng.below(4) as usize, 1 + rng.below(4) as usize);
            let k: Vec<Vec<i64>> = (0..r)
                .map(|_| (0..c).map(|_| rng.below(15) as i64 - 7).collect())
                .collect();
            let cost: Vec<Vec<f64>> = k
                .iter()
                .map(|row| row.iter().map(|&x| x as f64 * unit).collect())
                .collect();
            let t: Vec<Vec<i64>> = (0..c).map(|j| (0..r).map(|i| k[i][j]).collect()).collect();
            let (low, high) = brute_force(if r <= c { &k } else { &t });
            for (maximize, want) in [(false, low), (true, high)] {
                let (rows, cols) = linear_sum_assignment(&cost, maximize).unwrap();
                assert_eq!(rows.len(), r.min(c));
                let got: i64 = rows.iter().zip(&cols).map(|(&i, &j)| k[i][j]).sum();
                assert_eq!(got, want, "{k:?}");
            }
        }
    }
}
