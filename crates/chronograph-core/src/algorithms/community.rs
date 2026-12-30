//! Community detection and partition quality: modularity (Newman; Leicht–Newman for directed
//! graphs), Louvain (seeded), greedy modularity maximization (Clauset–Newman–Moore),
//! semi-synchronous, asynchronous and fast label propagation, k-clique percolation,
//! Girvan–Newman, Kernighan–Lin bisection, coverage and performance.
//!
//! Communities are returned as sorted node lists, sorted by their members. Weights count as
//! strengths only when `weighted` (otherwise every edge counts 1).

use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::sync::Arc;

use super::cliques::{simple_adj, visit_maximal_cliques};
use super::coloring::{greedy, smallest_last};
use super::disjoint::Dsu;
use super::frozen::Frozen;
use super::rng::Rng;
use super::{Halves, NotPartition, block_labels, require_undirected, to_groups};
use crate::cancel::{Large, Ticker, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

type Groups = Vec<Vec<Arc<str>>>;

fn w(weighted: bool, x: u64) -> f64 {
    if weighted { x as f64 } else { 1.0 }
}

/// The votes of an edge for the label at its other end, exact where [`w`] would round.
fn votes(weighted: bool, x: u64) -> u128 {
    if weighted { x.into() } else { 1 }
}

/// Per-key sums in first-seen order with constant-time lookups (keys below the capacity):
/// the neighbor labels of label propagation (exact) and the neighbor communities of Louvain
/// (floats).
struct Tally<T> {
    slot: Vec<usize>,
    items: Vec<(usize, T)>,
}

impl<T: Copy + std::ops::AddAssign> Tally<T> {
    fn new(capacity: usize) -> Self {
        Tally {
            slot: vec![usize::MAX; capacity],
            items: Vec::new(),
        }
    }

    fn add(&mut self, key: usize, x: T) {
        match self.slot[key] {
            usize::MAX => {
                self.slot[key] = self.items.len();
                self.items.push((key, x));
            }
            i => self.items[i].1 += x,
        }
    }

    fn get(&self, key: usize) -> Option<T> {
        match self.slot[key] {
            usize::MAX => None,
            i => Some(self.items[i].1),
        }
    }

    fn clear(&mut self) {
        for &(k, _) in &self.items {
            self.slot[k] = usize::MAX;
        }
        self.items.clear();
    }
}

impl Tally<u128> {
    /// The largest sum (0 when empty).
    fn top(&self) -> u128 {
        self.items.iter().map(|e| e.1).max().unwrap_or(0)
    }
}

/// Community index of every node; `InvalidArgument` unless `communities` partitions the nodes.
fn partition_of(g: &Frozen, communities: &[Vec<&str>]) -> Result<Vec<usize>> {
    block_labels(g, communities, true, |fault| {
        let what = match fault {
            NotPartition::Twice(id) => format!("{id:?} appears twice"),
            NotPartition::Empty(_) => unreachable!("empty communities are allowed"),
            NotPartition::Missing => "some node is in none".into(),
        };
        format!("the communities are not a partition: {what}")
    })
}

/// Whether `communities` partitions the nodes (every node in exactly one community). As in
/// NetworkX, empty communities do not matter; only `quotient_graph` rejects them.
pub fn is_partition(snapshot: &Snapshot, communities: &[Vec<&str>]) -> Result<bool> {
    let g = snapshot.frozen();
    match partition_of(&g, communities) {
        Ok(_) => Ok(true),
        Err(Error::InvalidArgument(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Modularity of the communities `0..k` of `label` (see [`modularity`]) from exact sums. The
/// resolution multiplies the product of the degree shares, which is at most 1: the product of
/// the degrees times a large resolution would overflow where the score is finite.
fn modularity_of(g: &Frozen, label: &[usize], k: usize, resolution: f64, weighted: bool) -> f64 {
    let mut internal = vec![0u128; k];
    // Weights out of and into each community; undirected, the degree is their sum.
    let (mut out_sum, mut in_sum) = (vec![0u128; k], vec![0u128; k]);
    let mut total = 0u128;
    for (u, v, x) in g.edge_list() {
        let x = if weighted { u128::from(x) } else { 1 };
        total += x;
        if label[u] == label[v] {
            internal[label[u]] += x;
        }
        out_sum[label[u]] += x;
        in_sum[label[v]] += x;
    }
    if total == 0 {
        return f64::NAN;
    }
    let share = |x: u128, of: u128| x as f64 / of as f64;
    (0..k)
        .map(|c| {
            let expected = if g.directed {
                share(out_sum[c], total) * share(in_sum[c], total)
            } else {
                let degree = share(out_sum[c] + in_sum[c], 2 * total);
                degree * degree
            };
            share(internal[c], total) - resolution * expected
        })
        .sum()
}

/// `InvalidArgument` unless the resolution of a modularity-based function is finite (NaN or an
/// infinite resolution leaves every gain undefined).
fn check_resolution(resolution: f64) -> Result<()> {
    if resolution.is_finite() {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "resolution must be finite, got {resolution}"
        )))
    }
}

/// Modularity of a partition: `sum over communities c of L_c / m - resolution *
/// (d_c / 2m)^2` (`d_out * d_in / m^2` if directed), where `L_c` is the weight inside `c` and
/// `d_c` its total degree. NaN without edges; `InvalidArgument` if not a partition or if
/// `resolution` is not finite.
pub fn modularity(
    snapshot: &Snapshot,
    communities: &[Vec<&str>],
    resolution: f64,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    check_resolution(resolution)?;
    let label = partition_of(&g, communities)?;
    Ok(modularity_of(
        &g,
        &label,
        communities.len(),
        resolution,
        weighted,
    ))
}

/// Coverage (fraction of edges inside communities) and performance (fraction of node pairs
/// correctly classified: adjacent pairs inside, non-adjacent pairs across).
pub fn partition_quality(snapshot: &Snapshot, communities: &[Vec<&str>]) -> Result<(f64, f64)> {
    let g = snapshot.frozen();
    let label = partition_of(&g, communities)?;
    let n = g.n() as f64;
    let edges = g.edge_list();
    let m = edges.len() as f64;
    let intra = edges
        .iter()
        .filter(|&&(u, v, _)| label[u] == label[v])
        .count() as f64;
    let coverage = if m == 0.0 { 0.0 } else { intra / m };
    // Performance: intra edges plus inter non-edges over all pairs (ordered if directed).
    let mut size = vec![0f64; communities.len()];
    for &c in &label {
        size[c] += 1.0;
    }
    let total_pairs = if g.directed {
        n * (n - 1.0)
    } else {
        n * (n - 1.0) / 2.0
    };
    let same_pairs: f64 = size
        .iter()
        .map(|&s| {
            if g.directed {
                s * (s - 1.0)
            } else {
                s * (s - 1.0) / 2.0
            }
        })
        .sum();
    let inter_edges = edges
        .iter()
        .filter(|&&(u, v, _)| u != v && label[u] != label[v])
        .count() as f64;
    let inter_non_edges = (total_pairs - same_pairs) - inter_edges;
    let intra_no_loops = edges
        .iter()
        .filter(|&&(u, v, _)| u != v && label[u] == label[v])
        .count() as f64;
    let performance = if total_pairs == 0.0 {
        0.0
    } else {
        (intra_no_loops + inter_non_edges) / total_pairs
    };
    Ok((coverage, performance))
}

/// Weighted graph used by Louvain's levels: adjacency maps without self-loops plus self-loop
/// weight per node.
struct Level {
    directed: bool,
    out: Vec<BTreeMap<usize, f64>>,
    inn: Vec<BTreeMap<usize, f64>>,
    selfloop: Vec<f64>,
}

impl Level {
    fn from_graph(g: &Frozen, weighted: bool) -> Self {
        let n = g.n();
        let mut out = vec![BTreeMap::new(); n];
        let mut inn = vec![BTreeMap::new(); n];
        let mut selfloop = vec![0.0; n];
        for (u, v, x) in g.edge_list() {
            g.tick();
            let x = w(weighted, x);
            if u == v {
                selfloop[u] += x;
                continue;
            }
            *out[u].entry(v).or_insert(0.0) += x;
            if g.directed {
                *inn[v].entry(u).or_insert(0.0) += x;
            } else {
                *out[v].entry(u).or_insert(0.0) += x;
            }
        }
        Level {
            directed: g.directed,
            out,
            inn,
            selfloop,
        }
    }

    fn n(&self) -> usize {
        self.out.len()
    }

    /// Weighted degrees (an undirected self-loop counts twice).
    fn degrees(&self) -> (Vec<f64>, Vec<f64>) {
        let ticker = Ticker::new();
        let sums = |side: &[BTreeMap<usize, f64>], loops: f64| -> Vec<f64> {
            let sum = |(row, x): (&BTreeMap<usize, f64>, &f64)| {
                ticker.tick_by(1 + row.len() / 16);
                row.values().sum::<f64>() + loops * x
            };
            side.iter().zip(&self.selfloop).map(sum).collect()
        };
        if self.directed {
            (sums(&self.out, 1.0), sums(&self.inn, 1.0))
        } else {
            let d = sums(&self.out, 2.0);
            (d.clone(), d)
        }
    }

    /// Neighbor weights without self-loops (in and out merged if directed), in neighbor order.
    fn nbr_weights(&self, v: usize) -> BTreeMap<usize, f64> {
        poll_by(1 + self.out[v].len() / 16);
        let mut m = self.out[v].clone();
        if self.directed {
            for (&u, &x) in &self.inn[v] {
                *m.entry(u).or_insert(0.0) += x;
            }
        }
        m
    }

    /// Aggregates nodes by `com` (communities `0..k`).
    fn aggregate(&self, com: &[usize], k: usize) -> Level {
        let mut out = vec![BTreeMap::new(); k];
        let mut inn = vec![BTreeMap::new(); k];
        let mut selfloop = vec![0.0; k];
        for v in 0..self.n() {
            selfloop[com[v]] += self.selfloop[v];
            poll_by(1 + self.out[v].len() / 4);
            for (&u, &x) in &self.out[v] {
                let (a, b) = (com[v], com[u]);
                if a == b {
                    // Each undirected internal edge appears twice.
                    selfloop[a] += if self.directed { x } else { x / 2.0 };
                } else {
                    *out[a].entry(b).or_insert(0.0) += x;
                    if self.directed {
                        *inn[b].entry(a).or_insert(0.0) += x;
                    }
                }
            }
        }
        Level {
            directed: self.directed,
            out,
            inn,
            selfloop,
        }
    }
}

/// Counts only changes of community during local moving, across all levels.
pub(super) struct MoveBudget {
    limit: Option<u32>,
    used: u32,
    /// Whether a move was refused. The search ends then with the communities that it has.
    pub(super) spent: bool,
}

impl MoveBudget {
    pub(super) fn new(limit: Option<u32>) -> Self {
        Self {
            limit,
            used: 0,
            spent: false,
        }
    }

    /// Whether one more move is allowed.
    pub(super) fn take(&mut self) -> bool {
        if let Some(limit) = self.limit {
            if self.used == limit {
                self.spent = true;
                return false;
            }
            self.used += 1;
        }
        true
    }

    /// The communities of a search that has ended, otherwise [`Error::NoConvergence`].
    pub(super) fn only_ended(found: (Groups, bool), max_moves: Option<u32>) -> Result<Groups> {
        match (found, max_moves) {
            ((_, false), Some(limit)) => Err(Error::NoConvergence(limit)),
            ((groups, _), _) => Ok(groups),
        }
    }
}

/// Ends local moves that lead nowhere. Where rounding decides which of two equal gains is larger, two
/// moves can undo each other for ever. So after more rounds than usual, moving goes on only while the
/// quality grows. It is computed from the communities alone: none of them comes twice then.
pub(super) struct Patience {
    rounds: u32,
    best: f64,
}

impl Patience {
    pub(super) fn new() -> Self {
        Self {
            rounds: 0,
            best: f64::NEG_INFINITY,
        }
    }

    /// Whether to go on, asked after every round.
    pub(super) fn lasts(&mut self, quality: impl FnOnce() -> f64) -> bool {
        self.rounds = self.rounds.saturating_add(1);
        if self.rounds <= 16 {
            return true;
        }
        let quality = quality();
        let grows = quality > self.best;
        self.best = quality;
        grows
    }
}

/// One Louvain level (NetworkX's `_one_level`): moves nodes, in a random order, to the
/// neighboring community with the largest positive modularity gain until no move helps or `budget` is spent.
/// Returns the community of every node (renumbered `0..k`), `k`, and whether anything moved.
fn one_level(
    level: &Level,
    m: f64,
    resolution: f64,
    rng: &mut Rng,
    budget: &mut MoveBudget,
) -> (Vec<usize>, usize, bool) {
    let n = level.n();
    let mut node2com: Vec<usize> = (0..n).collect();
    let (outd, ind) = level.degrees();
    let mut stot_out = outd.clone();
    let mut stot_in = ind.clone();
    let nbrs: Vec<Vec<(usize, f64)>> = (0..n)
        .map(|v| level.nbr_weights(v).into_iter().collect())
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    rng.shuffle(&mut order);
    let mut improvement = false;
    // Gains are multiplied by m², as in NetworkX since 3.7: with whole weights and most resolutions
    // both parts are exact then, and moves that are equally good look equally good. What a huge
    // resolution makes of the second part has to stay in the range of a float.
    let shrink = if resolution.abs() > 1e150 {
        1e-160
    } else {
        1.0
    };
    let gamma = shrink * resolution * if level.directed { 1.0 } else { 0.5 };
    let m = shrink * m;
    // Weights to each neighboring community, in first-seen order.
    let mut weights = Tally::new(n);
    let mut patience = Patience::new();
    let ticker = Ticker::new();
    'moving: loop {
        let mut moved = false;
        for &u in &order {
            ticker.tick_by(1 + nbrs[u].len() / 64);
            let current = node2com[u];
            weights.clear();
            for &(v, x) in &nbrs[u] {
                weights.add(node2com[v], x);
            }
            let to_current = weights.get(current).unwrap_or(0.0);
            stot_out[current] -= outd[u];
            if level.directed {
                stot_in[current] -= ind[u];
            }
            // What `u` with weight `x` to community `c` adds there.
            let gain = |c: usize, x: f64| {
                let expected = if level.directed {
                    outd[u] * stot_in[c] + ind[u] * stot_out[c]
                } else {
                    stot_out[c] * outd[u]
                };
                x * m - gamma * expected
            };
            let mut best = (gain(current, to_current), current);
            for &(c, x) in &weights.items {
                let gain = gain(c, x);
                if gain > best.0 {
                    best = (gain, c);
                }
            }
            let target = best.1;
            if level.directed {
                stot_in[target] += ind[u];
                stot_out[target] += outd[u];
            } else {
                stot_out[target] += outd[u];
            }
            if target != current {
                if !budget.take() {
                    break 'moving;
                }
                node2com[u] = target;
                moved = true;
                improvement = true;
            }
        }
        // What the gains add up to: the edges inside of the communities, each twice, less those that
        // are expected there.
        let quality = || {
            let (mut out, mut inn) = (vec![0.0; n], vec![0.0; n]);
            let mut inside = 0.0;
            for (v, &c) in node2com.iter().enumerate() {
                ticker.tick_by(1 + nbrs[v].len() / 64);
                out[c] += outd[v];
                inn[c] += ind[v];
                let same = nbrs[v].iter().filter(|&&(u, _)| node2com[u] == c);
                inside += same.map(|&(_, x)| x).sum::<f64>();
            }
            let expected: f64 = out.iter().zip(&inn).map(|(a, b)| a * b).sum();
            inside * m - if level.directed { 2.0 } else { 1.0 } * gamma * expected
        };
        if !moved || !patience.lasts(quality) {
            break;
        }
    }
    // Renumber communities in order of first appearance by node index.
    let mut renumber: HashMap<usize, usize> = HashMap::new();
    let com: Vec<usize> = node2com
        .iter()
        .map(|&c| {
            let next = renumber.len();
            *renumber.entry(c).or_insert(next)
        })
        .collect();
    (com, renumber.len(), improvement)
}

/// Louvain community detection (Blondel et al., as in NetworkX): local moving in a random
/// order drawn from `seed`, then aggregation, until a level improves modularity by at most
/// `threshold`. Higher `resolution` favors smaller communities. `InvalidArgument` unless
/// `resolution` and `threshold` are finite.
pub fn louvain_communities(
    snapshot: &Snapshot,
    resolution: f64,
    threshold: f64,
    seed: u64,
    weighted: bool,
) -> Result<Groups> {
    louvain_communities_with_max_moves(snapshot, resolution, threshold, seed, weighted, None)
}

/// Like [`louvain_communities`], but returns [`Error::NoConvergence`] if more than
/// `max_moves` local changes of community are needed across all levels (`None`: unlimited).
/// [`louvain_communities_so_far`] returns what it has then.
pub fn louvain_communities_with_max_moves(
    snapshot: &Snapshot,
    resolution: f64,
    threshold: f64,
    seed: u64,
    weighted: bool,
    max_moves: Option<u32>,
) -> Result<Groups> {
    let found =
        louvain_communities_so_far(snapshot, resolution, threshold, seed, weighted, max_moves)?;
    MoveBudget::only_ended(found, max_moves)
}

/// The communities of [`louvain_communities`] after at most `max_moves` local changes of community across
/// all levels (`None`: unlimited), and whether the search has ended: `false` if it needs more moves.
pub fn louvain_communities_so_far(
    snapshot: &Snapshot,
    resolution: f64,
    threshold: f64,
    seed: u64,
    weighted: bool,
    max_moves: Option<u32>,
) -> Result<(Groups, bool)> {
    let g = snapshot.frozen();
    check_resolution(resolution)?;
    if !threshold.is_finite() {
        return Err(Error::InvalidArgument(format!(
            "threshold must be finite, got {threshold}"
        )));
    }
    let n = g.n();
    let singletons: Vec<Vec<usize>> = (0..n).map(|v| vec![v]).collect();
    if g.edges == 0 {
        return Ok((to_groups(&g, singletons), true));
    }
    let mut rng = Rng::new(seed);
    let mut level = Level::from_graph(&g, weighted);
    let m: f64 = g
        .edge_list()
        .into_iter()
        .map(|(_, _, x)| w(weighted, x))
        .sum();
    if m == 0.0 {
        return Ok((to_groups(&g, singletons), true));
    }
    // members[c] = original nodes of level node c.
    let mut members: Vec<Vec<usize>> = singletons;
    let identity: Vec<usize> = (0..n).collect();
    let mut modularity = modularity_of(&g, &identity, n, resolution, weighted);
    let mut budget = MoveBudget::new(max_moves);
    loop {
        let (com, k, improved) = one_level(&level, m, resolution, &mut rng, &mut budget);
        if !improved {
            break;
        }
        let mut grouped: Vec<Vec<usize>> = vec![Vec::new(); k];
        for (v, &c) in com.iter().enumerate() {
            grouped[c].extend(members[v].iter().copied());
        }
        let mut label = vec![0usize; n];
        for (c, list) in grouped.iter().enumerate() {
            for &v in list {
                label[v] = c;
            }
        }
        let new_mod = modularity_of(&g, &label, k, resolution, weighted);
        members = grouped;
        if budget.spent || new_mod - modularity <= threshold {
            break;
        }
        modularity = new_mod;
        level = level.aggregate(&com, k);
    }
    Ok((to_groups(&g, members), !budget.spent))
}

/// Greedy modularity maximization (Clauset, Newman and Moore), merge for merge identical to
/// NetworkX's `greedy_modularity_communities` (same floating-point operations and order):
/// repeatedly merges the pair of communities with the largest modularity gain — ties go to the
/// pair with the smallest lower node, then the smallest other node, and the lower one joins the
/// other — until `cutoff` communities remain or the best gain is negative. With `best_n`,
/// merging goes on through negative gains while more than `best_n` communities remain, and once
/// no two communities are adjacent the largest ones are united. Undirected graphs only.
/// `InvalidArgument` for a non-finite `resolution` and unless `1 <= cutoff <= best_n <= n` (not
/// checked without edges); a graph without edges, or whose weights are all 0, gives singletons
/// whatever `best_n` (there is no modularity signal to merge by).
pub fn greedy_modularity_communities(
    snapshot: &Snapshot,
    resolution: f64,
    cutoff: usize,
    best_n: Option<usize>,
    weighted: bool,
) -> Result<Groups> {
    let groups = merged_by_modularity(snapshot, resolution, cutoff, best_n, weighted, true)?;
    let groups = groups.into_iter().filter(|c| !c.is_empty()).collect();
    Ok(to_groups(&snapshot.frozen(), groups))
}

/// The communities of [`greedy_modularity_communities`], each at the place of the node that the others have
/// joined. The other places are empty. Without `unite`, there are more than `best_n` if no two of them are
/// adjacent.
pub(super) fn merged_by_modularity(
    snapshot: &Snapshot,
    resolution: f64,
    cutoff: usize,
    best_n: Option<usize>,
    weighted: bool,
    unite: bool,
) -> Result<Vec<Vec<usize>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    check_resolution(resolution)?;
    let n = g.n();
    let mut members: Vec<Vec<usize>> = (0..n).map(|v| vec![v]).collect();
    let edges = g.edge_list();
    if edges.is_empty() {
        return Ok(members);
    }
    if !(1..=n).contains(&cutoff) {
        return Err(Error::InvalidArgument(format!(
            "cutoff must be between 1 and {n}, got {cutoff}"
        )));
    }
    let best_n = match best_n {
        Some(b) if !(1..=n).contains(&b) => {
            return Err(Error::InvalidArgument(format!(
                "best_n must be between 1 and {n}, got {b}"
            )));
        }
        Some(b) if b < cutoff => {
            return Err(Error::InvalidArgument(format!(
                "best_n ({b}) must be at least cutoff ({cutoff})"
            )));
        }
        Some(b) => b,
        None => n,
    };
    // NetworkX's arithmetic: exact total weight and degrees, q0 = 1 / m, a_i = d_i q0 / 2 and
    // the gain of joining i and j is q0 w_ij - resolution (a_i a_j + a_i a_j).
    let (mut total, mut degree) = (0u128, vec![0u128; n]);
    for &(u, v, x) in &edges {
        let x = if weighted { u128::from(x) } else { 1 };
        total += x;
        degree[u] += x;
        degree[v] += x;
    }
    if total == 0 {
        return Ok(members);
    }
    if best_n == 1 {
        return Ok(vec![(0..n).collect()]);
    }
    let q0 = 1.0 / total as f64;
    let mut a: Vec<f64> = degree.iter().map(|&d| d as f64 * q0 * 0.5).collect();
    let mut dq: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
    for &(u, v, x) in &edges {
        g.tick();
        if u != v {
            let gain = q0 * w(weighted, x) - resolution * (a[u] * a[v] + a[u] * a[v]);
            dq[u].insert(v, gain);
            dq[v].insert(u, gain);
        }
    }
    // Lazy max-heap of (gain, i, j) with i < j: the largest gain (-0.0 ranks as 0.0), then the
    // smallest i, then the smallest j. Stale entries are skipped when popped.
    #[derive(PartialEq)]
    struct Entry(f64, usize, usize);
    impl Eq for Entry {}
    impl PartialOrd for Entry {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Entry {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            (self.0 + 0.0)
                .total_cmp(&(other.0 + 0.0))
                .then_with(|| other.1.cmp(&self.1))
                .then_with(|| other.2.cmp(&self.2))
        }
    }
    let mut heap: BinaryHeap<Entry> = BinaryHeap::new();
    for (i, row) in dq.iter().enumerate() {
        for (&j, &x) in row.range(i + 1..) {
            heap.push(Entry(x, i, j));
        }
    }
    let mut alive = vec![true; n];
    let mut count = n;
    while count > cutoff {
        let mut best = None;
        while let Some(Entry(gain, i, j)) = heap.pop() {
            g.tick();
            if alive[i] && alive[j] && dq[i].get(&j) == Some(&gain) {
                best = Some((gain, i, j));
                break;
            }
        }
        let Some((gain, i, j)) = best else {
            // No two communities are adjacent: unite the largest ones (ties: lower node first)
            // until `best_n` remain.
            if unite && count > best_n {
                let mut order: Vec<usize> = (0..n).filter(|&v| alive[v]).collect();
                order.sort_by_key(|&v| std::cmp::Reverse(members[v].len()));
                let mut united = Vec::new();
                for &v in &order[..=count - best_n] {
                    united.append(&mut members[v]);
                }
                members[order[0]] = united;
            }
            break;
        };
        if gain < 0.0 && count <= best_n {
            break;
        }
        // Merge i into j.
        let di = std::mem::take(&mut dq[i]);
        let dj = std::mem::take(&mut dq[j]);
        let mut merged: BTreeMap<usize, f64> = BTreeMap::new();
        g.tick_by((di.len() + dj.len()) * 2);
        for (&k, &x) in &di {
            if k == j {
                continue;
            }
            let y = match dj.get(&k) {
                Some(&y) => y + x,
                None => x - resolution * (a[j] * a[k] + a[k] * a[j]),
            };
            merged.insert(k, y);
        }
        for (&k, &y) in &dj {
            if k == i || merged.contains_key(&k) {
                continue;
            }
            merged.insert(k, y - resolution * (a[i] * a[k] + a[k] * a[i]));
        }
        for (&k, &x) in &merged {
            g.tick();
            dq[k].remove(&i);
            dq[k].insert(j, x);
            heap.push(Entry(x, j.min(k), j.max(k)));
        }
        for &k in di.keys() {
            if !merged.contains_key(&k) {
                dq[k].remove(&i);
            }
        }
        dq[j] = merged;
        a[j] += a[i];
        a[i] = 0.0;
        alive[i] = false;
        let moved = std::mem::take(&mut members[i]);
        g.tick_by(moved.len() / 64);
        members[j].extend(moved);
        count -= 1;
    }
    Ok(members)
}

/// Semi-synchronous label propagation (Cordasco and Gargano, as NetworkX's
/// `label_propagation_communities`): nodes start with distinct labels and are updated color
/// class by color class of a greedy coloring; a node adopts the most frequent neighbor label,
/// keeping its own on ties when possible and otherwise taking the largest. Deterministic.
/// Undirected graphs only.
pub fn label_propagation_communities(snapshot: &Snapshot) -> Result<Groups> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let coloring = super::coloring::greedy_color(snapshot, "largest_first", 0)?;
    let color = g.ids.iter().inspect(|_| g.tick()).map(|id| coloring[id]);
    let color: Vec<usize> = color.collect();
    // Color classes in order of first appearance in the largest-first order.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&v| std::cmp::Reverse(g.degree(v)));
    let mut classes: Vec<Vec<usize>> = Vec::new();
    let mut class_of: BTreeMap<usize, usize> = BTreeMap::new();
    for &v in &order {
        let next = classes.len();
        let c = *class_of.entry(color[v]).or_insert(next);
        if c == classes.len() {
            classes.push(Vec::new());
        }
        classes[c].push(v);
    }
    let mut label: Vec<usize> = (0..n).collect();
    let mut tally = Tally::new(n);
    // The label a node takes (NetworkX's Prec-Max rule): its own if among the most frequent
    // neighbor labels, otherwise the largest most frequent one.
    let mut choose = |v: usize, label: &[usize]| -> usize {
        tally.clear();
        for &u in g.out(v) {
            tally.add(label[u as usize], 1);
        }
        let top = tally.top();
        if tally.get(label[v]) == Some(top) {
            label[v]
        } else {
            tally
                .items
                .iter()
                .filter(|e| e.1 == top)
                .map(|e| e.0)
                .max()
                .unwrap_or(label[v])
        }
    };
    let budget = n.saturating_mul(10).saturating_add(100);
    let mut rounds = 0;
    loop {
        let complete = (0..n).all(|v| g.out(v).is_empty() || choose(v, &label) == label[v]);
        if complete {
            break;
        }
        if rounds >= budget {
            // Cordasco and Gargano prove convergence well within this budget; never return
            // labels that are not all most frequent.
            return Err(Error::NoConvergence(
                u32::try_from(budget).unwrap_or(u32::MAX),
            ));
        }
        rounds += 1;
        for class in &classes {
            for &v in class {
                if !g.out(v).is_empty() {
                    label[v] = choose(v, &label);
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for v in 0..n {
        groups.entry(label[v]).or_default().push(v);
    }
    Ok(to_groups(&g, groups.into_values().collect()))
}

/// Asynchronous label propagation (Raghavan, Albert and Kumara, as NetworkX's
/// `asyn_lpa_communities`): nodes in a random order (from `seed`) adopt a label of greatest
/// total neighbor weight (out-neighbors if directed), ties broken at random, until every node
/// holds a most frequent label. `NoConvergence` if `100 n + 100` sweeps all change some label
/// and the last labels are still not all most frequent (NetworkX would keep going).
pub fn asyn_lpa_communities(snapshot: &Snapshot, seed: u64, weighted: bool) -> Result<Groups> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut rng = Rng::new(seed);
    let mut label: Vec<usize> = (0..n).collect();
    let mut order: Vec<usize> = (0..n).collect();
    let mut freq = Tally::new(n);
    // Whether `v` holds a label of greatest total weight among its neighbors (filling `freq`).
    let holds_top = |v: usize, label: &[usize], freq: &mut Tally<u128>| -> bool {
        freq.clear();
        for (&u, &x) in g.out(v).iter().zip(g.out_w(v)) {
            freq.add(label[u as usize], votes(weighted, x));
        }
        freq.get(label[v]) == Some(freq.top())
    };
    let budget = n.saturating_mul(100).saturating_add(100);
    let mut converged = false;
    for _ in 0..budget {
        let mut changing = false;
        rng.shuffle(&mut order);
        for &v in &order {
            if g.out(v).is_empty() {
                continue;
            }
            if !holds_top(v, &label, &mut freq) {
                let top = freq.top();
                let best: Vec<usize> = freq
                    .items
                    .iter()
                    .filter(|e| e.1 == top)
                    .map(|e| e.0)
                    .collect();
                label[v] = best[rng.below(best.len() as u64) as usize];
                changing = true;
            }
        }
        if !changing {
            converged = true;
            break;
        }
    }
    if !converged && !(0..n).all(|v| g.out(v).is_empty() || holds_top(v, &label, &mut freq)) {
        return Err(Error::NoConvergence(
            u32::try_from(budget).unwrap_or(u32::MAX),
        ));
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for v in 0..n {
        groups.entry(label[v]).or_default().push(v);
    }
    Ok(to_groups(&g, groups.into_values().collect()))
}

/// Fast label propagation (Traag and Šubelj, as NetworkX's
/// `fast_label_propagation_communities`): a queue of nodes in random order (from `seed`); each
/// takes a label of greatest total weight among all its neighbors (ties at random), and a
/// change queues the neighbors holding another label.
pub fn fast_label_propagation_communities(
    snapshot: &Snapshot,
    seed: u64,
    weighted: bool,
) -> Result<Groups> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut rng = Rng::new(seed);
    let mut label: Vec<usize> = (0..n).collect();
    let mut order: Vec<usize> = (0..n).collect();
    rng.shuffle(&mut order);
    let mut queue: std::collections::VecDeque<usize> = order.into_iter().collect();
    let mut queued = vec![true; n];
    let nbrs = |v: usize| -> Vec<(usize, u64)> {
        let mut out: Vec<(usize, u64)> = Vec::new();
        if g.directed {
            out.extend(
                g.inc(v)
                    .iter()
                    .zip(g.inc_w(v))
                    .map(|(&u, &x)| (u as usize, x)),
            );
        }
        out.extend(
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .map(|(&u, &x)| (u as usize, x)),
        );
        out
    };
    let mut freq = Tally::new(n);
    while let Some(v) = queue.pop_front() {
        queued[v] = false;
        let list = nbrs(v);
        if list.is_empty() {
            continue;
        }
        freq.clear();
        g.tick_by(1 + list.len() / 32);
        for &(u, x) in &list {
            freq.add(label[u], votes(weighted, x));
        }
        let top = freq.top();
        let best: Vec<usize> = freq
            .items
            .iter()
            .filter(|e| e.1 == top)
            .map(|e| e.0)
            .collect();
        let new = best[rng.below(best.len() as u64) as usize];
        if new == label[v] {
            continue;
        }
        label[v] = new;
        for (u, _) in list {
            if label[u] != new && !queued[u] {
                queued[u] = true;
                queue.push_back(u);
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for v in 0..n {
        groups.entry(label[v]).or_default().push(v);
    }
    Ok(to_groups(&g, groups.into_values().collect()))
}

/// k-clique communities (Palla et al.): unions of k-cliques that can be reached from each
/// other through k-cliques sharing `k - 1` nodes. `k >= 2`; undirected graphs only.
///
/// A greedy coloring with fewer than `k` colors proves that there is no k-clique. Otherwise every
/// maximal clique is enumerated, also the smaller ones, and those of at least `k` nodes are held:
/// both numbers can grow exponentially, whatever the size of the result.
pub fn k_clique_communities(snapshot: &Snapshot, k: usize) -> Result<Groups> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if k < 2 {
        return Err(Error::InvalidArgument("k must be at least 2".into()));
    }
    let adj = simple_adj(&g);
    // The nodes of a clique have different colors.
    if greedy(&adj, &smallest_last(&adj))
        .iter()
        .all(|&c| c + 1 < k)
    {
        return Ok(Vec::new());
    }
    let mut cliques = Large::new(Vec::new());
    visit_maximal_cliques(&adj, &mut |c| {
        if c.len() >= k {
            cliques.push(c.to_vec());
        }
        Ok(())
    })?;
    // Two maximal cliques percolate when they share at least k - 1 nodes.
    let mut joined = Dsu::new(cliques.len());
    let mut by_node: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, c) in cliques.iter().enumerate() {
        for &v in c {
            by_node.entry(v).or_default().push(i);
        }
    }
    let sets: Vec<BTreeSet<usize>> = cliques
        .iter()
        .map(|c| c.iter().copied().collect())
        .collect();
    for list in by_node.values() {
        for (x, &i) in list.iter().enumerate() {
            for &j in &list[x + 1..] {
                g.tick();
                if joined.find(i) != joined.find(j)
                    && sets[i].intersection(&sets[j]).count() >= k - 1
                {
                    joined.union(i, j);
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (i, c) in cliques.iter().enumerate() {
        g.tick();
        let r = joined.find(i);
        groups.entry(r).or_default().extend(c.iter().copied());
    }
    Ok(to_groups(
        &g,
        groups
            .into_values()
            .map(|s| s.into_iter().collect())
            .collect(),
    ))
}

/// The first `levels` partitions of the Girvan–Newman hierarchy, as NetworkX's
/// `girvan_newman`: self-loops are dropped, then the edge of highest betweenness (ties by
/// smallest edge) is removed repeatedly and the components are reported whenever their number
/// grows. A graph without edges reports its components once; one with only self-loops reports
/// nothing. Undirected graphs only; `O(m^2 n)`.
pub fn girvan_newman(snapshot: &Snapshot, levels: usize, weighted: bool) -> Result<Vec<Groups>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let ids: Vec<Arc<str>> = g.ids.clone();
    let mut edges: Vec<(Arc<str>, Arc<str>, u64)> = g
        .edge_list()
        .into_iter()
        .filter(|&(u, v, _)| u != v)
        .map(|(u, v, x)| (g.id(u), g.id(v), x))
        .collect();
    let mut out = Vec::new();
    if g.edges == 0 {
        if levels > 0 {
            out.push(to_groups(&g, super::components::weak_components(&g)));
        }
        return Ok(out);
    }
    if edges.is_empty() {
        return Ok(out);
    }
    let mut current = super::new_snapshot(false, &ids, &edges, "girvan-newman")?;
    let mut count = super::components::weak_components(&current.frozen()).len();
    while out.len() < levels && !edges.is_empty() {
        let bc = super::centrality::edge_betweenness_centrality(&current, weighted, true);
        let top = bc.values().copied().fold(f64::MIN, f64::max);
        let Some(((u, v), _)) = bc.iter().find(|&(_, &x)| x == top) else {
            break;
        };
        let (u, v) = (u.clone(), v.clone());
        edges.retain(|(a, b, _)| !(*a == u && *b == v));
        current = super::new_snapshot(false, &ids, &edges, "girvan-newman")?;
        let comps = super::components::weak_components(&current.frozen());
        if comps.len() > count {
            count = comps.len();
            out.push(to_groups(&current.frozen(), comps));
        }
    }
    Ok(out)
}

/// NetworkX's `BinaryHeap`: a min-heap of `(value, insertion count, key)` with lazy deletion,
/// where an entry is current while its key maps to an equal value. Values are exact integers
/// (the gains of integer weights), as Python's are.
struct LazyHeap {
    heap: BinaryHeap<std::cmp::Reverse<(i128, u64, usize)>>,
    value: Vec<Option<i128>>,
    len: usize,
    count: u64,
    ticker: Ticker,
}

impl LazyHeap {
    fn new(n: usize) -> LazyHeap {
        LazyHeap {
            heap: BinaryHeap::new(),
            value: vec![None; n],
            len: 0,
            count: 0,
            ticker: Ticker::new(),
        }
    }

    fn insert(&mut self, key: usize, value: i128, allow_increase: bool) {
        match self.value[key] {
            Some(old) if !(value < old || (allow_increase && value > old)) => return,
            Some(_) => {}
            None => self.len += 1,
        }
        self.value[key] = Some(value);
        self.heap.push(std::cmp::Reverse((value, self.count, key)));
        self.count += 1;
    }

    fn pop(&mut self) -> Option<(usize, i128)> {
        while let Some(std::cmp::Reverse((value, _, key))) = self.heap.pop() {
            self.ticker.tick();
            if self.value[key] == Some(value) {
                self.value[key] = None;
                self.len -= 1;
                return Some((key, value));
            }
        }
        None
    }
}

/// Kernighan–Lin bisection, replicating NetworkX's: starting from `side` against the rest (or
/// a random balanced half drawn from `seed`), each pass tentatively moves the unlocked node of
/// best gain from the second half, then the one from the first half (ties to the node queued
/// first, as NetworkX's heap does), and applies the best prefix of these swaps if it lowers
/// the cut weight, for at most `max_iter` passes. Gains are exact integers (`i128`), so a pass
/// never accepts a prefix that does not lower the exact cut weight. Self-loops count as internal
/// edges. Undirected graphs only; returns the first half (grown from `side`) and the second,
/// sorted.
pub fn kernighan_lin_bisection(
    snapshot: &Snapshot,
    side: Option<&[&str]>,
    max_iter: usize,
    seed: u64,
    weighted: bool,
) -> Result<Halves> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    // first[v]: v is in the first half (NetworkX's side 1).
    let mut first = vec![false; n];
    match side {
        Some(nodes) => {
            for v in g.indexes(nodes)? {
                first[v] = true;
            }
        }
        None => {
            let mut order: Vec<usize> = (0..n).collect();
            Rng::new(seed).shuffle(&mut order);
            for &v in &order[..n / 2] {
                first[v] = true;
            }
        }
    }
    let nbrs: Vec<Vec<(usize, i128)>> = (0..n)
        .map(|v| {
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .map(|(&u, &x)| (u as usize, if weighted { i128::from(x) } else { 1 }))
                .collect()
        })
        .collect();
    for _ in 0..max_iter {
        // heaps[s] holds the unlocked nodes of side s keyed by minus their gain.
        let mut heaps = [LazyHeap::new(n), LazyHeap::new(n)];
        for u in 0..n {
            g.tick_by(1 + nbrs[u].len() / 32);
            let cost: i128 = nbrs[u]
                .iter()
                .map(|&(v, x)| if first[v] { x } else { -x })
                .sum();
            if first[u] {
                heaps[1].insert(u, cost, false);
            } else {
                heaps[0].insert(u, -cost, false);
            }
        }
        let update = |node: usize, heaps: &mut [LazyHeap; 2]| {
            g.tick_by(1 + nbrs[node].len() / 8);
            for &(nbr, x) in &nbrs[node] {
                let s = usize::from(first[nbr]);
                let x = if first[nbr] == first[node] { -x } else { x };
                if let Some(old) = heaps[s].value[nbr] {
                    heaps[s].insert(nbr, old + 2 * x, true);
                }
            }
        };
        let mut total: i128 = 0;
        let mut best = (i128::MAX, 0usize);
        let mut swaps: Vec<(usize, usize)> = Vec::new();
        while heaps[0].len > 0 && heaps[1].len > 0 {
            let Some((u, cu)) = heaps[0].pop() else { break };
            update(u, &mut heaps);
            let Some((v, cv)) = heaps[1].pop() else { break };
            update(v, &mut heaps);
            total += cu + cv;
            swaps.push((u, v));
            if total < best.0 {
                best = (total, swaps.len());
            }
        }
        if swaps.is_empty() || best.0 >= 0 {
            break;
        }
        for &(u, v) in &swaps[..best.1] {
            first[u] = true;
            first[v] = false;
        }
    }
    Ok((
        super::to_ids(&g, (0..n).filter(|&v| first[v])),
        super::to_ids(&g, (0..n).filter(|&v| !first[v])),
    ))
}
