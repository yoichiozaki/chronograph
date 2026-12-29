//! Random walks and walk-based ranking: personalized PageRank (NetworkX's power iteration),
//! uniform and weighted random walks (DeepWalk), node2vec's biased second-order walks,
//! approximate personalized PageRank by push (Andersen, Chung and Lang), sweep cuts and
//! PageRank-Nibble local clustering.

use std::collections::{HashMap, HashSet, VecDeque};

use super::frozen::Frozen;
use super::portable::{ln, ln_1p};
use super::rng::Rng;
use super::{
    NodeMap, Nodes, Path, check_positive, check_probability, require_undirected, to_ids, to_map,
};
use crate::cancel::{self, Large, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// A dense probability vector from `(node, value)` pairs (missing nodes 0), normalized
/// to sum 1; `InvalidArgument` for repeated nodes, negative or non-finite values or a zero
/// sum. If the sum overflows, the values are summed again scaled by a power of two
/// (exact, and the same probabilities) that brings the largest one below 4.
fn distribution(g: &Frozen, what: &str, values: &[(&str, f64)]) -> Result<Vec<f64>> {
    let entries = checked_entries(g, what, values)?;
    let gather = |scale: f64| {
        let mut x = vec![0.0; g.n()];
        for &(v, value) in &entries {
            x[v] = value * scale;
        }
        let total: f64 = x.iter().sum();
        (x, total)
    };
    let (mut x, mut total) = gather(1.0);
    if !total.is_finite() {
        let top = entries.iter().fold(0.0f64, |m, e| m.max(e.1));
        // 2^-e for the binary exponent e of `top` (at most 1023), as a normal float.
        let e = ((top.to_bits() >> 52) & 0x7ff) as i64 - 1023;
        (x, total) = gather(f64::from_bits(((1023 - e.min(1022)) as u64) << 52));
    }
    if total <= 0.0 {
        return Err(Error::InvalidArgument(format!(
            "{what} must have a positive sum"
        )));
    }
    x.iter_mut().for_each(|v| *v /= total);
    Ok(x)
}

/// The `(node index, value)` pairs of a distribution, in input order; `InvalidArgument` for a
/// negative or non-finite value and `NodeNotFound` for an unknown node, the first in input order.
fn checked_entries(g: &Frozen, what: &str, values: &[(&str, f64)]) -> Result<Vec<(usize, f64)>> {
    let mut seen = vec![false; g.n()];
    values
        .iter()
        .map(|&(node, value)| {
            if !(value >= 0.0 && value.is_finite()) {
                return Err(Error::InvalidArgument(format!(
                    "{what} values must be nonnegative and finite, got {value} for {node:?}"
                )));
            }
            let v = g.index(node)?;
            if std::mem::replace(&mut seen[v], true) {
                return Err(super::duplicate_node(node));
            }
            Ok((v, value))
        })
        .collect()
}

/// PageRank with optional personalization, start and dangling vectors, computed exactly as
/// NetworkX's pure-Python `pagerank`: power iteration on the out-arcs (both directions of an
/// undirected edge) with transition probabilities proportional to the edge weights (or 1),
/// teleporting to `personalization` (uniform if `None`) with probability `1 - alpha`, and
/// redistributing the score of nodes without out-weight by `dangling` (default:
/// `personalization`). Stops when the L1 change is below `n * tol`; `NoConvergence` after
/// `max_iter` iterations. `alpha` in `[0, 1]`.
#[allow(clippy::too_many_arguments)]
pub fn personalized_pagerank(
    snapshot: &Snapshot,
    personalization: Option<&[(&str, f64)]>,
    alpha: f64,
    max_iter: u32,
    tol: f64,
    nstart: Option<&[(&str, f64)]>,
    dangling: Option<&[(&str, f64)]>,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    check_probability("alpha", alpha)?;
    if tol.is_nan() || tol < 0.0 {
        return Err(Error::InvalidArgument(format!(
            "tol must be nonnegative, got {tol}"
        )));
    }
    let n = g.n();
    if n == 0 {
        // Nothing to rank, but the mappings must still name existing nodes.
        for (what, values) in [
            ("personalization", personalization),
            ("dangling", dangling),
            ("nstart", nstart),
        ] {
            if let Some(values) = values {
                checked_entries(&g, what, values)?;
            }
        }
        return Ok(NodeMap::new());
    }
    let uniform = vec![1.0 / n as f64; n];
    let p = match personalization {
        Some(values) => distribution(&g, "personalization", values)?,
        None => uniform.clone(),
    };
    let dangling_weights = match dangling {
        Some(values) => distribution(&g, "dangling", values)?,
        None => p.clone(),
    };
    let mut x = match nstart {
        Some(values) => distribution(&g, "nstart", values)?,
        None => uniform,
    };
    // Row-stochastic out-arcs.
    let arcs: Vec<Vec<(usize, f64)>> = (0..n)
        .map(|v| {
            let w: Vec<f64> = g
                .out_w(v)
                .iter()
                .map(|&w| if weighted { w as f64 } else { 1.0 })
                .collect();
            let total: f64 = w.iter().sum();
            g.out(v)
                .iter()
                .zip(w)
                .map(|(&u, w)| (u as usize, if total == 0.0 { 0.0 } else { w / total }))
                .collect()
        })
        .collect();
    let dangling_nodes: Vec<usize> = (0..n)
        .filter(|&v| arcs[v].iter().map(|&(_, w)| w).sum::<f64>() == 0.0)
        .collect();
    for _ in 0..max_iter {
        let last = x;
        x = vec![0.0; n];
        let danglesum = alpha * dangling_nodes.iter().map(|&v| last[v]).sum::<f64>();
        for v in 0..n {
            g.tick();
            for &(u, w) in &arcs[v] {
                x[u] += alpha * last[v] * w;
            }
            x[v] += danglesum * dangling_weights[v] + (1.0 - alpha) * p[v];
        }
        let err: f64 = (0..n).map(|v| (x[v] - last[v]).abs()).sum();
        if err < n as f64 * tol {
            return Ok(to_map(&g, x.into_iter().enumerate()));
        }
    }
    Err(Error::NoConvergence(max_iter))
}

/// Out-neighbors of every node with cumulative transition weights, for sampling by binary
/// search (`None` for a node with no positive transition).
struct Sampler {
    nbrs: Vec<Vec<u32>>,
    cumulative: Vec<Vec<f64>>,
}

impl Sampler {
    fn new(g: &Frozen, weighted: bool) -> Sampler {
        let nbrs: Vec<Vec<u32>> = (0..g.n()).map(|v| g.out(v).to_vec()).collect();
        let cumulative = (0..g.n())
            .map(|v| {
                let mut acc = 0.0;
                g.out_w(v)
                    .iter()
                    .map(|&w| {
                        acc += if weighted { w as f64 } else { 1.0 };
                        acc
                    })
                    .collect()
            })
            .collect();
        Sampler { nbrs, cumulative }
    }

    fn step(&self, v: usize, rng: &mut Rng) -> Option<usize> {
        let acc = &self.cumulative[v];
        let total = *acc.last()?;
        if total <= 0.0 {
            return None;
        }
        Some(self.nbrs[v][pick(acc, rng.unit() * total)] as usize)
    }
}

/// The entry of `cumulative` (running sums of nonnegative weights with a positive total) that
/// `target`, drawn from `[0, total)`, falls in. Never an entry of weight zero: if rounding
/// carried `target` up to the total, the last entry of positive weight.
fn pick(cumulative: &[f64], target: f64) -> usize {
    let i = cumulative.partition_point(|&c| c <= target);
    if i < cumulative.len() {
        return i;
    }
    (0..cumulative.len())
        .rev()
        .find(|&j| cumulative[j] > if j == 0 { 0.0 } else { cumulative[j - 1] })
        .unwrap_or(cumulative.len() - 1)
}

fn starts(g: &Frozen, start: Option<&[&str]>) -> Result<Vec<usize>> {
    match start {
        Some(ids) => g.indexes(ids),
        None => Ok((0..g.n()).collect()),
    }
}

/// Room for `starts * walks_per_node` walks: `Overflow` if that count or its allocation is
/// not possible, before any walk is drawn.
fn walk_buffer(starts: usize, walks_per_node: usize) -> Result<Large<Vec<Path>>> {
    let count = starts
        .checked_mul(walks_per_node)
        .ok_or(Error::Overflow("walk count"))?;
    let mut walks = Vec::new();
    walks
        .try_reserve_exact(count)
        .map_err(|_| Error::Overflow("walk count"))?;
    Ok(Large::new(walks))
}

/// Random walks (DeepWalk): `walks_per_node` rounds, each starting one walk at every node of
/// `start` (all nodes in ID order by default) and taking up to `walk_length - 1` steps to a
/// uniformly chosen out-neighbor (an undirected edge leads both ways), or to one chosen with
/// probability proportional to the edge weight when `weighted`. A walk ends early at a node
/// without a possible step. Seeded and deterministic.
pub fn random_walks(
    snapshot: &Snapshot,
    walk_length: usize,
    walks_per_node: usize,
    seed: u64,
    weighted: bool,
    start: Option<&[&str]>,
) -> Result<Vec<Path>> {
    let g = snapshot.frozen();
    let sources = starts(&g, start)?;
    let mut walks = walk_buffer(sources.len(), walks_per_node)?;
    if sources.is_empty() {
        return Ok(walks.into_inner());
    }
    let sampler = Sampler::new(&g, weighted);
    let mut rng = Rng::new(seed);
    for _ in 0..walks_per_node {
        for &s in &sources {
            if walk_length == 0 {
                walks.push(Vec::new());
                continue;
            }
            let mut walk = vec![s];
            while walk.len() < walk_length {
                let Some(next) = sampler.step(walk[walk.len() - 1], &mut rng) else {
                    break;
                };
                walk.push(next);
            }
            walks.push(to_ids(&g, walk));
        }
    }
    Ok(walks.into_inner())
}

/// node2vec walks (Grover and Leskovec): like [`random_walks`], but after the first step a walk
/// that came from `t` to `v` moves to a neighbor `x` of `v` with probability proportional to
/// the edge weight (or 1) times `1 / p` if `x == t`, 1 if `t` has an edge to `x`, and `1 / q`
/// otherwise. `p` and `q` must be positive.
#[allow(clippy::too_many_arguments)]
pub fn node2vec_walks(
    snapshot: &Snapshot,
    walk_length: usize,
    walks_per_node: usize,
    p: f64,
    q: f64,
    seed: u64,
    weighted: bool,
    start: Option<&[&str]>,
) -> Result<Vec<Path>> {
    check_positive("p", p)?;
    check_positive("q", q)?;
    let g = snapshot.frozen();
    let sources = starts(&g, start)?;
    let mut walks = walk_buffer(sources.len(), walks_per_node)?;
    if sources.is_empty() {
        return Ok(walks.into_inner());
    }
    let sampler = Sampler::new(&g, weighted);
    let mut rng = Rng::new(seed);
    let mut bias: Vec<f64> = Vec::new();
    for _ in 0..walks_per_node {
        for &s in &sources {
            if walk_length == 0 {
                walks.push(Vec::new());
                continue;
            }
            let mut walk = vec![s];
            while walk.len() < walk_length {
                let v = walk[walk.len() - 1];
                let next = if walk.len() == 1 {
                    sampler.step(v, &mut rng)
                } else {
                    let t = walk[walk.len() - 2];
                    // The bias of a step to `x` is its weight divided by `p` (back to `t`), 1
                    // (to a neighbor of `t`) or `q` (further away).
                    let divisor = |x: usize| {
                        if x == t {
                            p
                        } else if g.has_edge(t, x) {
                            1.0
                        } else {
                            q
                        }
                    };
                    let base = |w: u64| if weighted { w as f64 } else { 1.0 };
                    bias.clear();
                    let mut total = 0.0;
                    for (&x, &w) in g.out(v).iter().zip(g.out_w(v)) {
                        total += base(w) * (1.0 / divisor(x as usize));
                        bias.push(total);
                    }
                    if !total.is_finite() {
                        // 1/p, 1/q or a weight times them overflowed. Dividing every bias by the
                        // largest one among the steps of positive weight keeps the probabilities
                        // and caps each bias at the step's weight; weight zero stays zero.
                        let least = g
                            .out(v)
                            .iter()
                            .zip(g.out_w(v))
                            .filter(|&(_, &w)| base(w) > 0.0)
                            .map(|(&x, _)| divisor(x as usize))
                            .fold(f64::INFINITY, f64::min);
                        bias.clear();
                        total = 0.0;
                        for (&x, &w) in g.out(v).iter().zip(g.out_w(v)) {
                            if base(w) > 0.0 {
                                total += base(w) * (least / divisor(x as usize));
                            }
                            bias.push(total);
                        }
                    }
                    if total > 0.0 {
                        Some(g.out(v)[pick(&bias, rng.unit() * total)] as usize)
                    } else {
                        None
                    }
                };
                let Some(next) = next else { break };
                walk.push(next);
            }
            walks.push(to_ids(&g, walk));
        }
    }
    Ok(walks.into_inner())
}

/// Degrees for the lazy walk of [`approximate_personalized_pagerank`]: weighted (or edge)
/// degree with a self-loop counted twice, and the adjacency rows with self-loops doubled.
fn walk_rows(g: &Frozen, weighted: bool) -> (Vec<Vec<(usize, f64)>>, Vec<f64>) {
    #[cfg(test)]
    WALK_BUILDS.set(WALK_BUILDS.get() + 1);
    let rows: Vec<Vec<(usize, f64)>> = (0..g.n())
        .map(|v| {
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .map(|(&u, &w)| {
                    let w = if weighted { w as f64 } else { 1.0 };
                    (u as usize, if u as usize == v { 2.0 * w } else { w })
                })
                .collect()
        })
        .collect();
    let degree = rows
        .iter()
        .map(|r| r.iter().map(|&(_, w)| w).sum())
        .collect();
    (rows, degree)
}

/// Approximate personalized PageRank by push (Andersen, Chung and Lang): an approximation `p`
/// of the PageRank vector of the lazy random walk `(I + D^-1 A) / 2` with teleport
/// probability `alpha` to the uniform distribution on `seeds`. In exact arithmetic `p` is a
/// componentwise lower bound; accumulated rounding can put a score above its exact value.
/// The residual of every node `v` of positive degree is below `epsilon * d(v)`. Pushes are
/// processed first in, first out. Returns the nodes with a positive score. Undirected graphs
/// only; `alpha` in `(0, 1]` with `1 - alpha` rounding below 1, `epsilon > 0`.
///
/// Work: at most `1 / (epsilon * alpha)` pushes, and on a small graph about
/// `n ln(1 / epsilon) / alpha`. A call that needs more than `2^32` pushes is an
/// [`Error::LimitExceeded`], before the first one if the least number is already larger: about
/// `ln(1 / (epsilon * volume)) / alpha`, for the sum of the degrees in the component of a seed.
pub fn approximate_personalized_pagerank(
    snapshot: &Snapshot,
    seeds: &[&str],
    alpha: f64,
    epsilon: f64,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (p, _, _) = appr(&g, seeds, alpha, epsilon, weighted)?;
    Ok(to_map(
        &g,
        p.into_iter().enumerate().filter(|&(_, x)| x > 0.0),
    ))
}

/// The most pushes of one call, a minute of work or more.
const MAX_PUSHES: u64 = 1 << 32;

/// `2^1000`, the unit in which the push method keeps residuals, thresholds and scores. The
/// smallest `epsilon` is a subnormal float, and a residual as small has too few digits to be
/// shared out without changing the sum of the residuals: they could circulate forever.
const UNIT: f64 = f64::from_bits(((1023 + 1000) as u64) << 52);

/// A number of pushes that no call can do without. A push at `u` moves the share `alpha` of its
/// residual into the estimate, so k pushes in a component leave at least `(1 - alpha)^k` of the
/// residuals there, and in the end their sum is below `epsilon` times the volume of the component.
fn least_pushes(
    rows: &[Vec<(usize, f64)>],
    degree: &[f64],
    start: &[usize],
    alpha: f64,
    epsilon: f64,
) -> f64 {
    let mut seeds = vec![0usize; rows.len()];
    for &s in start {
        seeds[s] += 1;
    }
    let ticker = Ticker::new();
    let mut seen = vec![false; rows.len()];
    let mut least = 0.0;
    for &s in start {
        if degree[s] == 0.0 || std::mem::replace(&mut seen[s], true) {
            continue;
        }
        let (mut inside, mut volume) = (0, 0.0);
        let mut stack = vec![s];
        while let Some(u) = stack.pop() {
            ticker.tick_by(1 + rows[u].len() / 32);
            inside += seeds[u];
            volume += degree[u];
            for &(v, w) in &rows[u] {
                if w > 0.0 && !std::mem::replace(&mut seen[v], true) {
                    stack.push(v);
                }
            }
        }
        let share = inside as f64 / start.len() as f64;
        least += ((ln(share) - ln(epsilon * volume)) / -ln_1p(-alpha)).max(0.0);
    }
    least
}

/// The scores, the number of pushes that they took and the degrees for normalization.
fn appr(
    g: &Frozen,
    seeds: &[&str],
    alpha: f64,
    epsilon: f64,
    weighted: bool,
) -> Result<(Vec<f64>, u64, Vec<f64>)> {
    // Each push moves the share `alpha` of a residual into the estimate, which needs
    // `1 - alpha < 1` in floating point; otherwise a residual can be pushed forever.
    if !(alpha > 0.0 && alpha <= 1.0 && 1.0 - alpha < 1.0) {
        return Err(Error::InvalidArgument(format!(
            "alpha must be in (0, 1] and 1 - alpha must round below 1, got {alpha}"
        )));
    }
    check_positive("epsilon", epsilon)?;
    let start = g.indexes(seeds)?;
    if start.is_empty() {
        return Err(Error::InvalidArgument("seeds must not be empty".into()));
    }
    let (rows, degree) = walk_rows(g, weighted);
    let refused = || {
        Error::LimitExceeded(format!(
            "the push method needs more than {MAX_PUSHES} pushes for alpha = {alpha:e} and \
             epsilon = {epsilon:e}"
        ))
    };
    if least_pushes(&rows, &degree, &start, alpha, epsilon) > MAX_PUSHES as f64 {
        return Err(refused());
    }
    let epsilon = (epsilon * UNIT).min(f64::MAX);
    let n = g.n();
    let mut p = vec![0.0; n];
    let mut r = vec![0.0; n];
    for &s in &start {
        r[s] += UNIT / start.len() as f64;
    }
    let mut queued = vec![false; n];
    let mut queue = VecDeque::new();
    for v in 0..n {
        if r[v] > 0.0 && r[v] >= epsilon * degree[v] {
            queued[v] = true;
            queue.push_back(v);
        }
    }
    let mut pushes = 0;
    while let Some(u) = queue.pop_front() {
        g.tick_by(1 + rows[u].len() / 32);
        queued[u] = false;
        let ru = r[u];
        if degree[u] == 0.0 {
            // The lazy walk never leaves an isolated node.
            p[u] += ru;
            r[u] = 0.0;
            continue;
        }
        if ru < epsilon * degree[u] {
            continue;
        }
        pushes += 1;
        if pushes > MAX_PUSHES {
            return Err(refused());
        }
        p[u] += alpha * ru;
        r[u] = (1.0 - alpha) * ru / 2.0;
        let spread = (1.0 - alpha) * ru / (2.0 * degree[u]);
        for &(v, w) in &rows[u] {
            r[v] += spread * w;
        }
        for &(v, _) in rows[u].iter().chain(std::iter::once(&(u, 0.0))) {
            if !queued[v] && r[v] >= epsilon * degree[v] && r[v] > 0.0 {
                queued[v] = true;
                queue.push_back(v);
            }
        }
    }
    p.iter_mut().for_each(|x| *x = (*x / UNIT).min(1.0));
    Ok((p, pushes, degree))
}

#[cfg(test)]
thread_local! {
    static SWEEP_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WALK_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The best prefix of `order` by conductance (volume with self-loops counted twice, as
/// [`super::conductance`]), ties to the shortest prefix; `None` if no prefix has a positive
/// volume on both sides. Volumes and cuts are exact integers, and each prefix's conductance
/// is the float ratio [`super::conductance`] reports for it.
fn sweep(g: &Frozen, order: &[usize], weighted: bool) -> Option<(f64, Vec<usize>)> {
    let w = |x: u64| {
        #[cfg(test)]
        SWEEP_READS.set(SWEEP_READS.get() + 1);
        if weighted { u128::from(x) } else { 1 }
    };
    // Each logical edge contributes twice, including loops.
    let total = if weighted {
        let mut sum = 0;
        for v in 0..g.n() {
            for (&u, &x) in g.out(v).iter().zip(g.out_w(v)) {
                if u as usize >= v {
                    sum += w(x);
                }
            }
        }
        2 * sum
    } else {
        2 * g.edges as u128
    };
    let mut inside = HashSet::with_capacity(order.len());
    let (mut vol, mut cut) = (0u128, 0u128);
    let mut best: Option<(f64, usize)> = None;
    for (i, &v) in order.iter().enumerate() {
        inside.insert(v);
        for (&u, &x) in g.out(v).iter().zip(g.out_w(v)) {
            let u = u as usize;
            let weight = w(x);
            vol += weight;
            if u == v {
                vol += weight;
                continue;
            }
            // An edge to the prefix joined the cut when its other end did.
            if inside.contains(&u) {
                cut -= weight;
            } else {
                cut += weight;
            }
        }
        let denominator = vol.min(total - vol);
        if denominator > 0 {
            let phi = cut as f64 / denominator as f64;
            if best.is_none_or(|(b, _)| phi < b) {
                best = Some((phi, i + 1));
            }
        }
    }
    best.map(|(phi, len)| {
        let mut nodes = order[..len].to_vec();
        nodes.sort_unstable();
        (phi, nodes)
    })
}

/// Sweep cut: orders the nodes with a positive score by decreasing score (ties by ID) and
/// returns the prefix of smallest conductance with its conductance (ties to the shortest
/// prefix), the nodes sorted. `InvalidArgument` if no prefix has a positive volume on both
/// sides. Undirected graphs only.
pub fn sweep_cut(
    snapshot: &Snapshot,
    scores: &[(&str, f64)],
    weighted: bool,
) -> Result<(f64, Nodes)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut score = HashMap::new();
    for &(node, value) in scores {
        if score.insert(g.index(node)?, value).is_some() {
            return Err(super::duplicate_node(node));
        }
    }
    let mut ranked: Vec<_> = score.into_iter().filter(|&(_, x)| x > 0.0).collect();
    cancel::sort_by(&mut ranked, |&(a, x), &(b, y)| {
        y.total_cmp(&x).then(a.cmp(&b))
    });
    let order: Vec<_> = ranked.into_iter().map(|(v, _)| v).collect();
    sweep(&g, &order, weighted)
        .map(|(phi, nodes)| (phi, to_ids(&g, nodes)))
        .ok_or_else(|| {
            Error::InvalidArgument("no prefix has a positive volume on both sides".into())
        })
}

/// PageRank-Nibble local clustering (Andersen, Chung and Lang): approximate personalized
/// PageRank from `seeds` ([`approximate_personalized_pagerank`]), then the sweep cut over the
/// degree-normalized scores `p(v) / d(v)`. Returns the conductance and the cluster, sorted.
pub fn pagerank_nibble(
    snapshot: &Snapshot,
    seeds: &[&str],
    alpha: f64,
    epsilon: f64,
    weighted: bool,
) -> Result<(f64, Nodes)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (p, _, degree) = appr(&g, seeds, alpha, epsilon, weighted)?;
    let mut order: Vec<usize> = (0..g.n())
        .filter(|&v| p[v] > 0.0 && degree[v] > 0.0)
        .collect();
    let key = |v: usize| p[v] / degree[v];
    cancel::sort_by(&mut order, |&a, &b| {
        key(b).total_cmp(&key(a)).then(a.cmp(&b))
    });
    sweep(&g, &order, weighted)
        .map(|(phi, nodes)| (phi, to_ids(&g, nodes)))
        .ok_or_else(|| {
            Error::InvalidArgument("no prefix has a positive volume on both sides".into())
        })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use super::*;
    use crate::graph::Graph;

    fn snapshot(directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
        let mut names: BTreeSet<&str> = nodes.iter().copied().collect();
        for &(u, v, _) in edges {
            names.extend([u, v]);
        }
        let mut g = Graph::new(directed);
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("test")
    }

    #[test]
    fn walk_counts_beyond_memory_are_size_errors() {
        let s = snapshot(false, &["y"], &[("x", "x", 1)]);
        let huge = 1usize << (usize::BITS - 1);
        for start in [Some(&["x"][..]), None] {
            assert_eq!(
                random_walks(&s, 1, huge, 0, false, start).unwrap_err(),
                Error::Overflow("walk count")
            );
            assert_eq!(
                node2vec_walks(&s, 1, huge, 1.0, 1.0, 0, false, start).unwrap_err(),
                Error::Overflow("walk count")
            );
        }
        // No start: nothing to walk, whatever the count.
        assert_eq!(
            random_walks(&s, 3, huge, 0, false, Some(&[])).unwrap(),
            Vec::<Path>::new()
        );
        assert_eq!(
            node2vec_walks(&s, 3, huge, 1.0, 1.0, 0, false, Some(&[])).unwrap(),
            Vec::<Path>::new()
        );
        // Ordinary counts are unchanged.
        let walks = random_walks(&s, 3, 2, 7, false, None).unwrap();
        assert_eq!(walks.len(), 4);
        assert_eq!(walks, random_walks(&s, 3, 2, 7, false, None).unwrap());
    }

    #[test]
    fn node2vec_never_takes_a_step_of_weight_zero() {
        // From b, the only step of positive weight leads back to a; the zero-weight edge leads
        // to c (after a in ID order) or to 0 (before it). 1/p or 1/q overflows.
        for zero in ["c", "0"] {
            let s = snapshot(true, &[], &[("a", "b", 1), ("b", "a", 1), ("b", zero, 0)]);
            for (p, q) in [
                (1.0, 1.0),
                (1e-310, 1.0),
                (1.0, 1e-310),
                (1e-310, 1e-310),
                (5e-324, 1e300),
            ] {
                for seed in 0..20 {
                    let walks = node2vec_walks(&s, 6, 1, p, q, seed, true, Some(&["a"])).unwrap();
                    let walk: Vec<&str> = walks[0].iter().map(|x| &**x).collect();
                    assert_eq!(
                        walk,
                        ["a", "b", "a", "b", "a", "b"],
                        "{zero} {p} {q} {seed}"
                    );
                }
            }
        }
        // Overflowing biases still give deterministic walks along existing edges.
        let s = snapshot(
            false,
            &[],
            &[("a", "b", 2), ("b", "c", 3), ("c", "a", 1), ("c", "d", 1)],
        );
        let tiny = node2vec_walks(&s, 8, 3, 1e-310, 1e-310, 5, true, None).unwrap();
        let same = node2vec_walks(&s, 8, 3, 1e-310, 1e-310, 5, true, None).unwrap();
        assert_eq!(tiny, same);
        assert!(
            tiny.iter()
                .all(|w| w.windows(2).all(|e| s.has_edge(&e[0], &e[1])))
        );
    }

    #[test]
    fn sampling_never_lands_on_a_trailing_zero_weight() {
        assert_eq!(pick(&[1.0, 2.0, 3.0, 3.0], 3.0), 2);
        assert_eq!(pick(&[0.0, 2.0, 2.0], 2.0), 1);
        assert_eq!(pick(&[0.0, 2.0, 2.0], 1.5), 1);
        assert_eq!(pick(&[1.0, 1.0, 3.0], 0.5), 0);
    }

    #[test]
    fn unweighted_sweep_reads_only_prefix_edges() {
        for n in [0, 8, 32] {
            let names: Vec<_> = (0..n).map(|i| i.to_string()).collect();
            let mut edges = vec![("a", "b", 1)];
            for (i, u) in names.iter().enumerate() {
                for v in &names[..i] {
                    edges.push((u, v, 1));
                }
            }
            let s = snapshot(false, &[], &edges);
            let _ = s.frozen();
            SWEEP_READS.set(0);
            let (phi, nodes) = sweep_cut(&s, &[("a", 1.0)], false).unwrap();
            assert_eq!((phi, nodes), (1.0, vec![Arc::from("a")]));
            assert_eq!(SWEEP_READS.get(), 1);
            assert!(sweep_cut(&s, &[("a", 0.0)], false).is_err());
            WALK_BUILDS.set(0);
            let cluster = pagerank_nibble(&s, &["a"], 1.0, 1e-4, false).unwrap();
            assert_eq!(cluster, (1.0, vec![Arc::from("a")]));
            assert_eq!(WALK_BUILDS.get(), 1);
        }
    }

    #[test]
    fn sweeps_use_exact_volumes() {
        let s = snapshot(
            false,
            &[],
            &[("a", "b", 1 << 54), ("b", "c", 1), ("c", "d", 1)],
        );
        let (phi, nodes) = sweep_cut(&s, &[("a", 2.0), ("b", 1.0)], true).unwrap();
        assert_eq!(phi, 1.0 / 3.0);
        assert_eq!(nodes, [Arc::from("a"), Arc::from("b")]);
        // Every sweep reports the best prefix conductance, ties to the shortest prefix.
        let mut rng = super::super::rng::Rng::new(66);
        for _ in 0..200 {
            let n = 2 + rng.below(6) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in u..n {
                    if rng.below(3) == 0 {
                        let w = match rng.below(4) {
                            0 => 0,
                            1 => u64::MAX - rng.below(3),
                            _ => 1 + rng.below(3),
                        };
                        edges.push((names[u].as_str(), names[v].as_str(), w));
                    }
                }
            }
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let s = snapshot(false, &refs, &edges);
            let scores: Vec<(&str, f64)> = refs
                .iter()
                .map(|&v| (v, 1.0 + rng.below(4) as f64))
                .collect();
            let mut order: Vec<&str> = refs.clone();
            order.sort_by(|a, b| {
                let (x, y) = (
                    scores.iter().find(|p| p.0 == *a),
                    scores.iter().find(|p| p.0 == *b),
                );
                y.unwrap().1.total_cmp(&x.unwrap().1).then(a.cmp(b))
            });
            let mut best: Option<(f64, usize)> = None;
            for len in 1..=n {
                if let Ok(phi) = super::super::conductance(&s, &order[..len], None, true)
                    && best.is_none_or(|(b, _)| phi < b)
                {
                    best = Some((phi, len));
                }
            }
            match (sweep_cut(&s, &scores, true), best) {
                (Ok((phi, nodes)), Some((want, len))) => {
                    let mut prefix: Vec<&str> = order[..len].to_vec();
                    prefix.sort_unstable();
                    assert_eq!(phi, want);
                    assert_eq!(nodes.iter().map(|x| &**x).collect::<Vec<_>>(), prefix);
                }
                (Err(_), None) => {}
                (got, want) => panic!("{edges:?}: {got:?} vs {want:?}"),
            }
        }
    }

    #[test]
    fn pagerank_distributions_are_invariant_under_common_scaling() {
        let s = snapshot(true, &["a", "b"], &[]);
        let half = |r: NodeMap<f64>| r.values().all(|&x| x == 0.5);
        for x in [1.0, 1e300, 1e308, f64::MAX, 1e-320] {
            let v: &[(&str, f64)] = &[("a", x), ("b", x)];
            for (p, start, dangling) in [
                (Some(v), None, None),
                (None, Some(v), None),
                (None, None, Some(v)),
            ] {
                let r =
                    personalized_pagerank(&s, p, 0.85, 100, 1e-10, start, dangling, false).unwrap();
                assert!(half(r), "{x}");
            }
        }
        let v: &[(&str, f64)] = &[("a", 1.6e308), ("b", 8e307)];
        let r = personalized_pagerank(&s, Some(v), 0.85, 200, 1e-12, None, None, false).unwrap();
        assert!((r["a"] - 2.0 / 3.0).abs() < 1e-9 && (r["b"] - 1.0 / 3.0).abs() < 1e-9);
        for bad in [
            &[("a", -1.0)][..],
            &[("a", 0.0), ("b", 0.0)],
            &[("a", f64::INFINITY)],
        ] {
            assert!(matches!(
                personalized_pagerank(&s, Some(bad), 0.85, 100, 1e-10, None, None, false),
                Err(Error::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn duplicate_walk_keys_are_rejected() {
        let s = snapshot(false, &[], &[("a", "b", 1)]);
        for (x, y) in [(1.0, 2.0), (2.0, 1.0), (1e308, 1e308)] {
            let v = &[("a", x), ("a", y)][..];
            for (p, start, dangling) in [
                (Some(v), None, None),
                (None, Some(v), None),
                (None, None, Some(v)),
            ] {
                assert!(matches!(
                    personalized_pagerank(&s, p, 0.85, 200, 1e-10, start, dangling, false),
                    Err(Error::InvalidArgument(_))
                ));
            }
            assert!(matches!(
                sweep_cut(&s, v, false),
                Err(Error::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn pagerank_mappings_are_checked_on_empty_graphs() {
        let empty = snapshot(true, &[], &[]);
        let unknown: &[(&str, f64)] = &[("unknown", 1.0)];
        for (p, start, dangling) in [
            (Some(unknown), None, None),
            (None, Some(unknown), None),
            (None, None, Some(unknown)),
        ] {
            assert_eq!(
                personalized_pagerank(&empty, p, 0.85, 100, 1e-6, start, dangling, false),
                Err(Error::NodeNotFound("unknown".into()))
            );
        }
        let bad: &[(&str, f64)] = &[("x", -1.0)];
        assert!(matches!(
            personalized_pagerank(&empty, Some(bad), 0.85, 100, 1e-6, None, None, false),
            Err(Error::InvalidArgument(_))
        ));
        let none: &[(&str, f64)] = &[];
        for p in [None, Some(none)] {
            assert!(
                personalized_pagerank(&empty, p, 0.85, 100, 1e-6, p, p, false)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn push_rejects_a_decay_that_rounds_to_one() {
        let s = snapshot(false, &[], &[("x", "x", 1)]);
        for alpha in [1e-20, f64::EPSILON / 4.0] {
            for result in [
                approximate_personalized_pagerank(&s, &["x"], alpha, 1e-4, false).map(|_| ()),
                pagerank_nibble(&s, &["x"], alpha, 1e-4, false).map(|_| ()),
            ] {
                assert!(matches!(result, Err(Error::InvalidArgument(_))), "{alpha}");
            }
        }
        let p = approximate_personalized_pagerank(&s, &["x"], 0.15, 1e-4, false).unwrap();
        assert!(p["x"] > 0.99 && p["x"] <= 1.0);
        // A small decay that does not round to one still finishes.
        let p = approximate_personalized_pagerank(&s, &["x"], 1e-3, 0.1, false).unwrap();
        assert!(p["x"] > 0.0);
    }

    /// The unit of the residuals keeps the smallest `epsilon` away from the subnormal floats, whose
    /// rounding once kept the pushes going without end.
    #[test]
    fn the_smallest_epsilon_takes_no_more_pushes_than_it_needs() {
        for w in [1, 1000, 1_000_000_000_000_000_000] {
            let s = snapshot(false, &[], &[("a", "b", 1), ("b", "c", w)]);
            let g = s.frozen();
            let (rows, degree) = walk_rows(&g, true);
            for alpha in [0.15, 1e-2] {
                // The scores by their defining equation, iterated until the start is forgotten.
                let mut scores = vec![0.0; 3];
                for _ in 0..(40.0 / alpha) as usize {
                    let mut next: Vec<f64> =
                        scores.iter().map(|x| (1.0 - alpha) * x / 2.0).collect();
                    next[0] += alpha;
                    for (u, x) in scores.iter().enumerate() {
                        for &(v, w) in &rows[u] {
                            next[v] += (1.0 - alpha) * x * w / (2.0 * degree[u]);
                        }
                    }
                    scores = next;
                }
                for epsilon in [5e-324, 1e-320, 1e-310, 1e-300] {
                    let (p, pushes, _) = appr(&g, &["a"], alpha, epsilon, true).unwrap();
                    for (p, want) in p.iter().zip(&scores) {
                        assert!(
                            (p - want).abs() < 1e-12,
                            "{w} {alpha} {epsilon:e}: {p} {want}"
                        );
                    }
                    let most = 3.0 * (1.0 - ln(epsilon)) / alpha;
                    assert!((pushes as f64) < most, "{w} {alpha} {epsilon:e}: {pushes}");
                }
                let nibble = |epsilon| pagerank_nibble(&s, &["a"], alpha, epsilon, true).unwrap();
                assert_eq!(nibble(5e-324), nibble(1e-30));
            }
        }
    }

    /// A budget of `1 / (alpha * epsilon)` pushes can be infinite, and a call that needs as many
    /// must fail at once. On a small graph a tiny `epsilon` takes few pushes.
    #[test]
    fn pushes_that_would_take_forever_are_refused() {
        // What refuses a call is a number of pushes that it needs, on any graph.
        let mut rng = Rng::new(538);
        for _ in 0..300 {
            let names: Vec<String> = (0..2 + rng.below(6)).map(|i| i.to_string()).collect();
            let mut edges = Vec::new();
            for (i, u) in names.iter().enumerate() {
                for v in &names[i..] {
                    if rng.below(3) == 0 {
                        let w = [0, 1, 2, 1 << 30][rng.below(4) as usize];
                        edges.push((u.as_str(), v.as_str(), w));
                    }
                }
            }
            let nodes: Vec<&str> = names.iter().map(String::as_str).collect();
            let s = snapshot(false, &nodes, &edges);
            let g = s.frozen();
            let (rows, degree) = walk_rows(&g, true);
            let seeds = &nodes[..1 + rng.below(2) as usize];
            let alpha = [0.9, 0.15, 0.01][rng.below(3) as usize];
            let epsilon = [0.5, 1e-3, 1e-12, 1e-200][rng.below(4) as usize];
            let (_, pushes, _) = appr(&g, seeds, alpha, epsilon, true).unwrap();
            let start = g.indexes(seeds).unwrap();
            let least = least_pushes(&rows, &degree, &start, alpha, epsilon);
            assert!(least <= pushes as f64 + 1e-9, "{least} {pushes}");
        }
        // The rest of the graph makes no residual smaller.
        let s = snapshot(false, &[], &[("a", "b", 1), ("c", "d", 1 << 60)]);
        let g = s.frozen();
        let (rows, degree) = walk_rows(&g, true);
        assert!(least_pushes(&rows, &degree, &[0], 1e-12, 1e-6) > MAX_PUSHES as f64);
        let result = approximate_personalized_pagerank(&s, &["a"], 1e-12, 1e-6, true);
        assert!(matches!(result, Err(Error::LimitExceeded(_))));
        let s = snapshot(false, &["lone"], &[("a", "b", 1)]);
        for (alpha, epsilon) in [
            (1e-12, 1e-305),
            (1e-12, 5e-324),
            (1e-16, 1e-2),
            (1e-9, 1e-4),
        ] {
            for result in [
                approximate_personalized_pagerank(&s, &["a"], alpha, epsilon, false).map(|_| ()),
                pagerank_nibble(&s, &["a", "lone"], alpha, epsilon, false).map(|_| ()),
            ] {
                assert!(matches!(result, Err(Error::LimitExceeded(_))), "{alpha:e}");
            }
        }
        for alpha in [0.15, 1e-3, 1.0] {
            for epsilon in [1e-17, 1e-305, 5e-324] {
                // The lazy walk forgets its start in one step.
                let p = approximate_personalized_pagerank(&s, &["a"], alpha, epsilon, false);
                let p = p.unwrap();
                assert!((p["a"] - (1.0 + alpha) / 2.0).abs() < 1e-12, "{p:?}");
                let b = p.get("b").copied().unwrap_or(0.0);
                assert!((b - (1.0 - alpha) / 2.0).abs() < 1e-12, "{p:?}");
            }
        }
        // Nothing to push: the walk never leaves an isolated node.
        let p = approximate_personalized_pagerank(&s, &["lone"], 1e-12, 1e-305, false).unwrap();
        assert_eq!(p["lone"], 1.0);
    }
}
