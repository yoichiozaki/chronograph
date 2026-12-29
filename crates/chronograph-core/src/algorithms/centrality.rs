//! Centrality: degree, closeness, harmonic, betweenness (of nodes and edges; exact, sampled and
//! for subsets), eigenvector, Katz, HITS, Laplacian centrality and VoteRank.
//!
//! Betweenness uses Brandes' accumulation (`O(nm)` unweighted, `O(nm log n)` weighted)
//! and, like closeness and harmonic centrality, runs its per-source searches in parallel with
//! a deterministic reduction. Scores follow the NetworkX definitions and scaling conventions.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use super::frozen::{Frozen, NONE, Rows};
use super::parallel::{chunked, map_items, sum_parts};
use super::portable::{exponent, pow2};
use super::rng::Rng;
use super::search::{INF, search, step};
use super::{
    EdgeMap, NodeMap, check_positive, require_directed, require_nodes, require_undirected, to_edge,
    to_ids, to_map,
};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

fn scaled(g: &Frozen, degree: impl Fn(usize) -> usize) -> NodeMap<f64> {
    let n = g.n();
    if n <= 1 {
        return to_map(g, (0..n).map(|v| (v, 1.0)));
    }
    let s = 1.0 / (n as f64 - 1.0);
    to_map(g, (0..n).map(|v| (v, degree(v) as f64 * s)))
}

/// Degree divided by `n - 1` (every node scores 1 when `n <= 1`). A self-loop adds 2 to an
/// undirected degree; a directed degree is in-degree plus out-degree.
pub fn degree_centrality(snapshot: &Snapshot) -> NodeMap<f64> {
    let g = snapshot.frozen();
    scaled(&g, |v| g.degree(v))
}

/// In-degree divided by `n - 1`. Directed graphs only.
pub fn in_degree_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(scaled(&g, |v| g.inc(v).len()))
}

/// Out-degree divided by `n - 1`. Directed graphs only.
pub fn out_degree_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(scaled(&g, |v| g.out(v).len()))
}

/// Distances *to* every node from the nodes that reach it, one search per node in parallel;
/// `f(distances)` turns each node's distance vector into its score.
fn per_target<T: Send>(g: &Frozen, weighted: bool, f: impl Fn(&[u128]) -> T + Sync) -> Vec<T> {
    let (n, g) = (g.n(), g.rows());
    map_items(
        n,
        n * (n + g.entries()),
        || (),
        |_, v| f(&search(g, &[v], weighted, g.directed, None, None).dist),
    )
}

/// Closeness centrality: `(r - 1) / s` where `s` is the sum of distances from the `r - 1`
/// other nodes that reach the node (incoming distances if directed); 0 if none does. With
/// `wf_improved` (Wasserman–Faust) the score is scaled by `(r - 1) / (n - 1)` so that nodes in
/// small components score lower.
pub fn closeness_centrality(
    snapshot: &Snapshot,
    weighted: bool,
    wf_improved: bool,
) -> NodeMap<f64> {
    let g = snapshot.frozen();
    let n = g.n();
    let scores = per_target(&g, weighted, |dist| {
        let (mut reach, mut total) = (0usize, 0u128);
        for &d in dist {
            if d != INF {
                reach += 1;
                total += d;
            }
        }
        let mut c = 0.0;
        if total > 0 && n > 1 {
            c = (reach as f64 - 1.0) / total as f64;
            if wf_improved {
                c *= (reach as f64 - 1.0) / (n as f64 - 1.0);
            }
        }
        c
    });
    to_map(&g, scores.into_iter().enumerate())
}

/// Harmonic centrality: the sum of `1 / d(u, v)` over the nodes `u` that reach `v`. Pairs at
/// distance 0 (the node itself, or zero-weight edges) are skipped.
pub fn harmonic_centrality(snapshot: &Snapshot, weighted: bool) -> NodeMap<f64> {
    let g = snapshot.frozen();
    let scores = per_target(&g, weighted, |dist| {
        dist.iter()
            .filter(|&&d| d != INF && d != 0)
            .map(|&d| 1.0 / d as f64)
            .sum::<f64>()
            + 0.0 // An empty sum is -0.0.
    });
    to_map(&g, scores.into_iter().enumerate())
}

/// Reusable state of Brandes' single-source path counting and dependency accumulation.
struct Brandes<'g> {
    g: &'g Rows,
    weighted: bool,
    dist: Vec<u128>,
    sigma: Vec<f64>,
    delta: Vec<f64>,
    pos: Vec<u32>,
    order: Vec<u32>,
    heap: BinaryHeap<Reverse<(u128, u32)>>,
    /// Path counts with an unbounded exponent, used instead of `sigma` for a source whose
    /// counts exceed [`WIDE_COUNTS`].
    wide: Vec<Count>,
    use_wide: bool,
    /// Whether the graph has zero-weight arcs between distinct nodes (weighted searches).
    zero_weights: bool,
    /// Whether the current source reaches a zero-weight arc between two equally distant
    /// nodes; then `topo` orders the counting arcs and `comp` holds the strongly connected
    /// components of those zero-weight arcs.
    plateaus: bool,
    source: usize,
    topo: Vec<u32>,
    comp: Vec<u32>,
}

/// Path counts above `2^512` switch to [`Count`]. Below it every quotient and product of the
/// accumulation is a normal `f64`, where both representations round identically.
const WIDE_COUNTS: f64 = f64::from_bits(1535 << 52);

/// A nonnegative path count `m · 2^e` with `m` in `[1, 2)` (or zero) and an exponent that
/// cannot overflow. Its sums, quotients and products round exactly like `f64` arithmetic on
/// the same values whenever that stays in the normal range.
#[derive(Clone, Copy, Debug)]
struct Count {
    m: f64,
    e: i64,
}

impl Count {
    const ZERO: Count = Count { m: 0.0, e: 0 };
    const ONE: Count = Count { m: 1.0, e: 0 };

    /// `x · 2^e` for a finite `x >= 0`.
    fn of(x: f64, e: i64) -> Count {
        if x == 0.0 {
            return Count::ZERO;
        }
        let (x, e) = if x < f64::MIN_POSITIVE {
            (x * pow2(64), e - 64)
        } else {
            (x, e)
        };
        let bits = x.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i64 - 1023;
        Count {
            m: f64::from_bits((bits & ((1 << 52) - 1)) | (1023 << 52)),
            e: e + exponent,
        }
    }

    fn add(self, other: Count) -> Count {
        if self.m == 0.0 {
            return other;
        }
        if other.m == 0.0 {
            return self;
        }
        let (a, b) = if self.e >= other.e {
            (self, other)
        } else {
            (other, self)
        };
        // Beyond 64 binary places `b` is below half an ulp of `a` and rounds away.
        let gap = a.e - b.e;
        if gap > 64 {
            return a;
        }
        Count::of(a.m + b.m * pow2(-gap), a.e)
    }

    /// `x / self` for a finite `x >= 0` (`self` is not zero).
    fn divide(self, x: f64) -> Count {
        let x = Count::of(x, 0);
        if x.m == 0.0 {
            return Count::ZERO;
        }
        Count::of(x.m / self.m, x.e - self.e)
    }

    /// `self · other` as an `f64` (rounded once; `inf` or `0` outside its range).
    fn times(self, other: Count) -> f64 {
        if self.m == 0.0 || other.m == 0.0 {
            return 0.0;
        }
        let (m, e) = (self.m * other.m, self.e + other.e);
        if e > 1023 {
            f64::INFINITY
        } else if e >= -1022 {
            m * pow2(e)
        } else if e >= -2044 {
            // Exact into the lowest normal binade, then one rounding into the subnormals.
            m * pow2(-1022) * pow2(e + 1022)
        } else {
            0.0
        }
    }
}

impl<'g> Brandes<'g> {
    fn new(g: &'g Rows, weighted: bool) -> Self {
        let n = g.n();
        Brandes {
            g,
            weighted,
            dist: vec![INF; n],
            sigma: vec![0.0; n],
            delta: vec![0.0; n],
            pos: vec![NONE; n],
            order: Vec::new(),
            heap: BinaryHeap::new(),
            wide: Vec::new(),
            use_wide: false,
            zero_weights: weighted
                && (0..n).any(|v| {
                    g.out(v)
                        .iter()
                        .zip(g.out_w(v))
                        .any(|(&y, &w)| w == 0 && y as usize != v)
                }),
            plateaus: false,
            source: 0,
            topo: Vec::new(),
            comp: vec![NONE; n],
        }
    }

    /// Counts shortest paths from `s`: `sigma[v]` paths reach `v`; `sequence()` orders the
    /// reached nodes so that every counting arc goes forward.
    ///
    /// A shortest path may run along zero-weight arcs between equally distant nodes. Where
    /// those arcs form no cycle, all of them count, in a topological order of the counting
    /// arcs. Inside a strongly connected set of them (every zero-weight undirected edge is
    /// one) the number of simple paths is #P-hard to count, so there an arc counts only from
    /// the endpoint the search settled first. Arcs into `s`, which no simple path takes, are left
    /// out before the sets are found, so a cycle through `s` is none.
    fn count(&mut self, s: usize) {
        self.search(s);
        self.source = s;
        self.plateaus = self.zero_weights && self.reaches_plateau();
        if self.plateaus {
            self.order_plateaus();
            self.recount();
        }
        self.use_wide = self
            .order
            .iter()
            .any(|&v| self.sigma[v as usize] > WIDE_COUNTS);
        if self.use_wide {
            self.widen();
        }
    }

    /// The reached nodes, ordered so that every counting arc goes forward.
    fn sequence(&self) -> &[u32] {
        if self.plateaus {
            &self.topo
        } else {
            &self.order
        }
    }

    /// Whether arc `x -> y` of weight `w` lies on the counted shortest paths.
    fn counts(&self, x: usize, y: usize, w: u64) -> bool {
        if x == y
            || y == self.source
            || self.pos[x] == NONE
            || self.pos[y] == NONE
            || self.dist[x] + step(self.weighted, w) != self.dist[y]
        {
            return false;
        }
        (self.plateaus && self.comp[x] != self.comp[y]) || self.pos[x] < self.pos[y]
    }

    /// Whether some zero-weight arc joins two distinct reached nodes at equal distance.
    fn reaches_plateau(&self) -> bool {
        self.order.iter().any(|&x| {
            let x = x as usize;
            self.g.out(x).iter().zip(self.g.out_w(x)).any(|(&y, &w)| {
                let y = y as usize;
                w == 0 && y != x && y != self.source && self.dist[y] == self.dist[x]
            })
        })
    }

    /// Strongly connected components of the zero-weight arcs between reached nodes at equal
    /// distance (iterative Tarjan) into `comp`, then a topological order of the counting arcs
    /// into `topo` (Kahn's algorithm, ties by settle order).
    fn order_plateaus(&mut self) {
        let n = self.g.n();
        let zero = |b: &Self, x: usize, y: usize, w: u64| {
            w == 0 && x != y && y != b.source && b.pos[y] != NONE && b.dist[y] == b.dist[x]
        };
        let mut index = vec![NONE; n];
        let mut low = vec![0u32; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<u32> = Vec::new();
        let mut calls: Vec<(u32, u32)> = Vec::new();
        let (mut next_index, mut next_comp) = (0u32, 0u32);
        let ticker = Ticker::new();
        for i in 0..self.order.len() {
            let root = self.order[i] as usize;
            if index[root] != NONE {
                continue;
            }
            index[root] = next_index;
            low[root] = next_index;
            next_index += 1;
            stack.push(root as u32);
            on_stack[root] = true;
            calls.push((root as u32, 0));
            while let Some(&mut (x, ref mut k)) = calls.last_mut() {
                ticker.tick();
                let x = x as usize;
                let (to, ws) = (self.g.out(x), self.g.out_w(x));
                if (*k as usize) < to.len() {
                    let (y, w) = (to[*k as usize] as usize, ws[*k as usize]);
                    *k += 1;
                    if !zero(self, x, y, w) {
                        continue;
                    }
                    if index[y] == NONE {
                        index[y] = next_index;
                        low[y] = next_index;
                        next_index += 1;
                        stack.push(y as u32);
                        on_stack[y] = true;
                        calls.push((y as u32, 0));
                    } else if on_stack[y] {
                        low[x] = low[x].min(index[y]);
                    }
                    continue;
                }
                calls.pop();
                if let Some(&(parent, _)) = calls.last() {
                    let parent = parent as usize;
                    low[parent] = low[parent].min(low[x]);
                }
                if low[x] == index[x] {
                    while let Some(y) = stack.pop() {
                        on_stack[y as usize] = false;
                        self.comp[y as usize] = next_comp;
                        if y as usize == x {
                            break;
                        }
                    }
                    next_comp += 1;
                }
            }
        }
        // Kahn's algorithm over the counting arcs; the source is the only node without one.
        let mut indegree = vec![0u32; n];
        for &x in &self.order {
            ticker.tick();
            let x = x as usize;
            for (&y, &w) in self.g.out(x).iter().zip(self.g.out_w(x)) {
                if self.counts(x, y as usize, w) {
                    indegree[y as usize] += 1;
                }
            }
        }
        self.topo.clear();
        let mut ready = BinaryHeap::from([Reverse(self.pos[self.source])]);
        while let Some(Reverse(p)) = ready.pop() {
            ticker.tick();
            let x = self.order[p as usize] as usize;
            self.topo.push(x as u32);
            for (&y, &w) in self.g.out(x).iter().zip(self.g.out_w(x)) {
                let y = y as usize;
                if self.counts(x, y, w) {
                    indegree[y] -= 1;
                    if indegree[y] == 0 {
                        ready.push(Reverse(self.pos[y]));
                    }
                }
            }
        }
        if self.topo.len() != self.order.len() {
            // The counting arcs are acyclic; this only guards the accumulation.
            self.topo.clone_from(&self.order);
        }
    }

    /// Counts the paths again in `topo` order over the counting arcs.
    fn recount(&mut self) {
        for &v in &self.order {
            self.sigma[v as usize] = 0.0;
        }
        self.sigma[self.source] = 1.0;
        for i in 0..self.topo.len() {
            let x = self.topo[i] as usize;
            for (&y, &w) in self.g.out(x).iter().zip(self.g.out_w(x)) {
                if self.counts(x, y as usize, w) {
                    self.sigma[y as usize] += self.sigma[x];
                }
            }
        }
    }

    /// Recounts the paths of the current search as [`Count`]s, adding the same terms in the
    /// same order as the search (or [`Brandes::recount`]) did, so the counts are those `f64`
    /// would give without overflow.
    fn widen(&mut self) {
        self.wide.clear();
        self.wide.resize(self.g.n(), Count::ZERO);
        self.wide[self.source] = Count::ONE;
        for i in 0..self.sequence().len() {
            let x = self.sequence()[i] as usize;
            let (to, ws) = self.g.adj(x, false);
            for (&y, &w) in to.iter().zip(ws) {
                let y = y as usize;
                if self.counts(x, y, w) {
                    self.wide[y] = self.wide[y].add(self.wide[x]);
                }
            }
        }
    }

    fn search(&mut self, s: usize) {
        for &v in &self.order {
            let v = v as usize;
            self.dist[v] = INF;
            self.sigma[v] = 0.0;
            self.delta[v] = 0.0;
            self.pos[v] = NONE;
        }
        self.order.clear();
        self.dist[s] = 0;
        self.sigma[s] = 1.0;
        let ticker = Ticker::new();
        if !self.weighted {
            self.pos[s] = 0;
            self.order.push(s as u32);
            let mut head = 0;
            while head < self.order.len() {
                ticker.tick();
                let x = self.order[head] as usize;
                head += 1;
                let next = self.dist[x] + 1;
                for &y in self.g.out(x) {
                    let y = y as usize;
                    if self.dist[y] == INF {
                        self.dist[y] = next;
                        self.pos[y] = self.order.len() as u32;
                        self.order.push(y as u32);
                    }
                    if self.dist[y] == next {
                        self.sigma[y] += self.sigma[x];
                    }
                }
            }
            return;
        }
        self.heap.push(Reverse((0, s as u32)));
        while let Some(Reverse((d, x))) = self.heap.pop() {
            ticker.tick();
            let x = x as usize;
            if d > self.dist[x] || self.pos[x] != NONE {
                continue;
            }
            self.pos[x] = self.order.len() as u32;
            self.order.push(x as u32);
            let (to, ws) = self.g.adj(x, false);
            for (&y, &w) in to.iter().zip(ws) {
                let y = y as usize;
                let nd = d + u128::from(w);
                if nd < self.dist[y] {
                    self.dist[y] = nd;
                    self.sigma[y] = self.sigma[x];
                    self.heap.push(Reverse((nd, y as u32)));
                } else if nd == self.dist[y] && self.pos[y] == NONE {
                    self.sigma[y] += self.sigma[x];
                }
            }
        }
    }

    /// Accumulates dependencies in reverse `sequence()` order: `plus(w)` is the share of paths
    /// that end at `w` (1 for all pairs). Calls `arc(entry, c)` for the in-adjacency entry of
    /// every counting arc with the dependency `c` it carries.
    fn accumulate(&mut self, plus: impl Fn(usize) -> f64, mut arc: impl FnMut(usize, f64)) {
        let directed = self.g.directed;
        let ticker = Ticker::new();
        for i in (0..self.order.len()).rev() {
            ticker.tick();
            let w = self.sequence()[i] as usize;
            let total = plus(w) + self.delta[w];
            let coeff = total / self.sigma[w];
            let wide_coeff = if self.use_wide {
                self.wide[w].divide(total)
            } else {
                Count::ZERO
            };
            let start = self.g.inc_start(w);
            let (from, ws) = self.g.adj(w, directed);
            for (k, (&v, &wt)) in from.iter().zip(ws).enumerate() {
                let v = v as usize;
                if !self.counts(v, w, wt) {
                    continue;
                }
                let c = if self.use_wide {
                    self.wide[v].times(wide_coeff)
                } else {
                    self.sigma[v] * coeff
                };
                self.delta[v] += c;
                arc(start + k, c);
            }
        }
    }
}

/// Raw (unscaled) node betweenness from the given sources.
fn node_betweenness(g: &Frozen, weighted: bool, sources: &[usize], endpoints: bool) -> Vec<f64> {
    let (n, g) = (g.n(), g.rows());
    let parts = chunked(
        sources.len(),
        sources.len() * (n + g.entries()),
        || Brandes::new(g, weighted),
        |b, range| {
            let mut bc = vec![0.0; n];
            for &s in &sources[range] {
                b.count(s);
                b.accumulate(|_| 1.0, |_, _| {});
                if endpoints {
                    bc[s] += (b.order.len() - 1) as f64;
                }
                for &w in &b.order {
                    let w = w as usize;
                    if w != s {
                        bc[w] += b.delta[w] + if endpoints { 1.0 } else { 0.0 };
                    }
                }
            }
            bc
        },
    );
    sum_parts(n, parts)
}

/// NetworkX's rescaling of node betweenness, including source sampling.
fn rescale(
    bc: &mut [f64],
    normalized: bool,
    directed: bool,
    k: Option<usize>,
    endpoints: bool,
    sampled: &[usize],
) {
    let n = bc.len();
    let big_n = if endpoints { n } else { n.saturating_sub(1) };
    if big_n < 2 {
        return;
    }
    let pairs = big_n as f64;
    let correction = if directed { 1.0 } else { 2.0 };
    let k_source = k.unwrap_or(big_n) as f64;
    if k.is_none() || endpoints {
        let scale = if normalized {
            1.0 / (k_source * (pairs - 1.0))
        } else {
            pairs / (k_source * correction)
        };
        if scale != 1.0 {
            bc.iter_mut().for_each(|x| *x *= scale);
        }
        return;
    }
    // Sampling without endpoints: a sampled source is never an intermediate node of its own
    // paths, so it is estimated from the other k - 1 sources (undefined, NaN, when k = 1).
    let (source_scale, other_scale) = if normalized {
        (
            if k_source > 1.0 {
                1.0 / ((k_source - 1.0) * (pairs - 1.0))
            } else {
                f64::NAN
            },
            1.0 / (k_source * (pairs - 1.0)),
        )
    } else {
        (
            if k_source > 1.0 {
                pairs / ((k_source - 1.0) * correction)
            } else {
                f64::NAN
            },
            pairs / (k_source * correction),
        )
    };
    let mut is_source = vec![false; n];
    for &s in sampled {
        is_source[s] = true;
    }
    for (v, x) in bc.iter_mut().enumerate() {
        *x *= if is_source[v] {
            source_scale
        } else {
            other_scale
        };
    }
}

/// Betweenness centrality: for every node, the sum over pairs `(s, t)` of the fraction of
/// shortest `s`–`t` paths through it (Brandes). `normalized` divides by the number of pairs;
/// otherwise undirected scores count unordered pairs once. `endpoints` counts the pair's own
/// endpoints too.
pub fn betweenness_centrality(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
    endpoints: bool,
) -> NodeMap<f64> {
    let g = snapshot.frozen();
    let sources: Vec<usize> = (0..g.n()).collect();
    let mut bc = node_betweenness(&g, weighted, &sources, endpoints);
    rescale(&mut bc, normalized, g.directed, None, endpoints, &[]);
    to_map(&g, bc.into_iter().enumerate())
}

/// Betweenness estimated from `k` source nodes sampled with `seed` (Brandes–Pich), scaled to
/// estimate [`betweenness_centrality`]; `k = n` gives the exact scores. `1 <= k <= n`.
pub fn approximate_betweenness_centrality(
    snapshot: &Snapshot,
    k: usize,
    seed: u64,
    weighted: bool,
    normalized: bool,
    endpoints: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    if k == 0 || k > g.n() {
        return Err(Error::InvalidArgument(format!(
            "k must be between 1 and the number of nodes ({}), got {k}",
            g.n()
        )));
    }
    let sources = Rng::new(seed).sample(g.n(), k);
    let mut bc = node_betweenness(&g, weighted, &sources, endpoints);
    rescale(
        &mut bc,
        normalized,
        g.directed,
        Some(k),
        endpoints,
        &sources,
    );
    Ok(to_map(&g, bc.into_iter().enumerate()))
}

/// Betweenness counted only over paths from `sources` to `targets`. `normalized` divides by
/// `(n - 1)(n - 2)`; otherwise undirected scores are halved.
pub fn betweenness_centrality_subset(
    snapshot: &Snapshot,
    sources: &[&str],
    targets: &[&str],
    weighted: bool,
    normalized: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut sources = g.indexes(sources)?;
    sources.sort_unstable();
    sources.dedup();
    let mut is_target = vec![false; n];
    for t in g.indexes(targets)? {
        is_target[t] = true;
    }
    let rows = g.rows();
    let parts = chunked(
        sources.len(),
        sources.len() * (n + g.entries()),
        || Brandes::new(rows, weighted),
        |b, range| {
            let mut bc = vec![0.0; n];
            for &s in &sources[range] {
                b.count(s);
                b.accumulate(
                    |w| if is_target[w] && w != s { 1.0 } else { 0.0 },
                    |_, _| {},
                );
                for &w in &b.order {
                    let w = w as usize;
                    if w != s {
                        bc[w] += b.delta[w];
                    }
                }
            }
            bc
        },
    );
    let mut bc = sum_parts(n, parts);
    let scale = if normalized {
        // The product of two node counts does not fit the 32-bit `usize` of WebAssembly.
        (n > 2).then(|| 1.0 / ((n - 1) as f64 * (n - 2) as f64))
    } else {
        (!g.directed).then_some(0.5)
    };
    if let Some(scale) = scale {
        bc.iter_mut().for_each(|x| *x *= scale);
    }
    Ok(to_map(&g, bc.into_iter().enumerate()))
}

/// Edge betweenness: for every edge, the sum over pairs of the fraction of shortest paths
/// that use it. `normalized` divides by `n (n - 1)`; otherwise undirected scores are halved.
/// Keys are edges `(u, v)` (`u <= v` if undirected).
pub fn edge_betweenness_centrality(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> EdgeMap<f64> {
    let g = snapshot.frozen();
    let n = g.n();
    let (entries, rows) = (g.entries(), g.rows());
    let parts = chunked(
        n,
        n * (n + entries),
        || Brandes::new(rows, weighted),
        |b, range| {
            let mut eb = vec![0.0; entries];
            for s in range {
                b.count(s);
                b.accumulate(|_| 1.0, |e, c| eb[e] += c);
            }
            eb
        },
    );
    let flow = sum_parts(entries, parts);
    let scale = if normalized {
        (n > 1).then(|| 1.0 / (n as f64 * (n - 1) as f64))
    } else {
        (!g.directed).then_some(0.5)
    };
    let mut out = EdgeMap::new();
    for (u, v, _) in g.edge_list() {
        // In-adjacency entry of arc u -> v, plus v -> u for an undirected edge.
        let entry = |from: usize, to: usize| {
            let i = g.inc(to).binary_search(&(from as u32)).unwrap_or(0);
            g.inc_start(to) + i
        };
        let mut value = if u == v { 0.0 } else { flow[entry(u, v)] };
        if !g.directed && u != v {
            value += flow[entry(v, u)];
        }
        if let Some(scale) = scale {
            value *= scale;
        }
        out.insert(to_edge(&g, u, v), value);
    }
    out
}

/// In-neighbor sums `alpha * sum_u x[u] * w(u, v)` (incident neighbors if undirected), with weights
/// as strengths or 1.
fn in_products(g: &Rows, x: &[f64], weighted: bool, alpha: f64, out: &mut [f64]) {
    let ticker = Ticker::new();
    for (v, o) in out.iter_mut().enumerate() {
        ticker.tick();
        let (from, ws) = g.adj(v, g.directed);
        let sum = |scale: f64| {
            from.iter()
                .zip(ws)
                .map(|(&u, &w)| x[u as usize] * scale * if weighted { w as f64 } else { 1.0 })
                .sum::<f64>()
        };
        let product = sum(1.0);
        *o = if product.is_finite() || alpha == 1.0 {
            alpha * product
        } else {
            // Leave room for a u64 weight and the number of neighbors. Restore
            // the scale only after multiplying by the damping factor.
            times_pow2(alpha * sum(pow2(-128)), 128)
        };
    }
}

/// `x · 2^k`, exact unless the result leaves the normal range. Not `portable::times_pow2`: where the
/// result is subnormal, the two can round differently in the last bit, and the scores would change.
fn times_pow2(mut x: f64, mut k: i64) -> f64 {
    while k > 1023 {
        x *= pow2(1023);
        k -= 1023;
    }
    while k < -1022 {
        x *= pow2(-1022);
        k += 1022;
    }
    x * pow2(k)
}

/// Euclidean norm, with the squares summed at the scale of the largest entry so that they
/// neither overflow nor underflow; where they would not, the result is that of the plain sum.
fn norm2(x: &[f64]) -> f64 {
    let top = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if top == 0.0 || !top.is_finite() {
        return top;
    }
    let k = exponent(top);
    let sum: f64 = x
        .iter()
        .map(|&v| {
            let y = times_pow2(v, -k);
            y * y
        })
        .sum();
    times_pow2(sum.sqrt(), k)
}

/// Eigenvector centrality by power iteration on `A + I` (in-edges, so a node is central when
/// central nodes point to it). Weights are strengths when `weighted`. Converges when the L1
/// change is below `n * tol`; [`Error::NoConvergence`] after `max_iter` iterations.
pub fn eigenvector_centrality(
    snapshot: &Snapshot,
    weighted: bool,
    max_iter: u32,
    tol: f64,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_nodes(&g, "eigenvector centrality")?;
    check_positive("tol", tol)?;
    let n = g.n();
    let mut x = vec![1.0 / n as f64; n];
    let mut next = vec![0.0; n];
    for _ in 0..max_iter {
        in_products(&g, &x, weighted, 1.0, &mut next);
        for (y, &old) in next.iter_mut().zip(&x) {
            *y += old;
        }
        let norm = norm2(&next);
        let norm = if norm == 0.0 { 1.0 } else { norm };
        next.iter_mut().for_each(|y| *y /= norm);
        let err: f64 = next.iter().zip(&x).map(|(a, b)| (a - b).abs()).sum();
        std::mem::swap(&mut x, &mut next);
        if err < n as f64 * tol {
            return Ok(to_map(&g, x.into_iter().enumerate()));
        }
    }
    Err(Error::NoConvergence(max_iter))
}

/// Katz centrality: the fixed point of `x = alpha * A^T x + beta` by power iteration, scaled
/// to unit Euclidean norm when `normalized`. `alpha` must be below the reciprocal of the
/// largest eigenvalue of the adjacency matrix for convergence. Empty for a graph without nodes.
///
/// Converges when the L1 change is below `n * tol`, an absolute tolerance on the scores. The
/// fixed point is proportional to `beta`, so normalized scores depend on its sign alone and are
/// computed for `beta = ±1`: they are the same for every scale of `beta`. With `beta = 0` every
/// score is 0, normalized or not.
pub fn katz_centrality(
    snapshot: &Snapshot,
    alpha: f64,
    beta: f64,
    weighted: bool,
    max_iter: u32,
    tol: f64,
    normalized: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    check_positive("tol", tol)?;
    if !alpha.is_finite() || !beta.is_finite() {
        return Err(Error::InvalidArgument(
            "alpha and beta must be finite numbers".into(),
        ));
    }
    let n = g.n();
    if n == 0 {
        return Ok(NodeMap::new());
    }
    let beta = if normalized && beta != 0.0 {
        beta.signum()
    } else {
        beta
    };
    let mut x = vec![0.0; n];
    let mut next = vec![0.0; n];
    for _ in 0..max_iter {
        in_products(&g, &x, weighted, alpha, &mut next);
        next.iter_mut().for_each(|y| *y += beta);
        let err: f64 = next.iter().zip(&x).map(|(a, b)| (a - b).abs()).sum();
        std::mem::swap(&mut x, &mut next);
        if err < n as f64 * tol {
            if normalized {
                // Scale by a power of two first, so that neither the norm nor its reciprocal
                // overflows or underflows; exact where the plain computation was.
                let top = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
                if top > 0.0 && top.is_finite() {
                    let k = exponent(top);
                    x.iter_mut().for_each(|y| *y = times_pow2(*y, -k));
                    let s = 1.0 / norm2(&x);
                    x.iter_mut().for_each(|y| *y *= s);
                }
            }
            return Ok(to_map(&g, x.into_iter().enumerate()));
        }
    }
    Err(Error::NoConvergence(max_iter))
}

/// HITS hub and authority scores (Kleinberg) by power iteration from the uniform vector,
/// `(hubs, authorities)`. Converges when the L1 change of the hub vector is below `tol`;
/// `normalized` scales each vector to sum 1. A graph without edges, or when `weighted` without
/// an edge of positive weight, scores `1/n` everywhere.
pub fn hits(
    snapshot: &Snapshot,
    weighted: bool,
    max_iter: u32,
    tol: f64,
    normalized: bool,
) -> Result<(NodeMap<f64>, NodeMap<f64>)> {
    let g = snapshot.frozen();
    check_positive("tol", tol)?;
    let n = g.n();
    if n == 0 {
        return Ok((NodeMap::new(), NodeMap::new()));
    }
    let uniform = || to_map(&g, (0..n).map(|v| (v, 1.0 / n as f64)));
    let w = |x: u64| if weighted { x as f64 } else { 1.0 };
    if g.out_arrays().2.iter().all(|&x| w(x) == 0.0) {
        return Ok((uniform(), uniform()));
    }
    // From 0.0, because the sum of no terms is -0.0.
    let product = |nbrs: &[u32], ws: &[u64], x: &[f64]| {
        nbrs.iter()
            .zip(ws)
            .fold(0.0, |sum, (&v, &weight)| sum + x[v as usize] * w(weight))
    };
    let mut h = vec![1.0 / n as f64; n];
    let mut a = vec![0.0; n];
    let mut converged = false;
    for _ in 0..max_iter {
        // a = A^T h, then h = A a.
        for (v, av) in a.iter_mut().enumerate() {
            let (from, ws) = g.adj(v, g.directed);
            *av = product(from, ws, &h);
        }
        let mut next = vec![0.0; n];
        for (u, hv) in next.iter_mut().enumerate() {
            *hv = product(g.out(u), g.out_w(u), &a);
        }
        let (hmax, amax) = (
            next.iter().copied().fold(0.0, f64::max),
            a.iter().copied().fold(0.0, f64::max),
        );
        if hmax > 0.0 {
            next.iter_mut().for_each(|x| *x /= hmax);
        }
        if amax > 0.0 {
            a.iter_mut().for_each(|x| *x /= amax);
        }
        let err: f64 = next.iter().zip(&h).map(|(x, y)| (x - y).abs()).sum();
        h = next;
        if err < tol {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(Error::NoConvergence(max_iter));
    }
    if normalized {
        for v in [&mut h, &mut a] {
            let s: f64 = v.iter().sum();
            if s > 0.0 {
                v.iter_mut().for_each(|x| *x /= s);
            }
        }
    }
    Ok((
        to_map(&g, h.into_iter().enumerate()),
        to_map(&g, a.into_iter().enumerate()),
    ))
}

/// Laplacian centrality (Qi et al.): the drop in Laplacian energy (the sum of squared
/// eigenvalues of `L = D - A`) when the node is removed, relative to the full energy when
/// `normalized`. Computed in closed form, `O(n + m)`; self-loops do not affect `L`.
/// Undirected graphs only; `InvalidArgument` without nodes, or without edges when normalized.
pub fn laplacian_centrality(
    snapshot: &Snapshot,
    normalized: bool,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "Laplacian centrality")?;
    let n = g.n();
    let w = |x: u64| if weighted { x as f64 } else { 1.0 };
    let degree: Vec<f64> = (0..n)
        .map(|v| {
            g.out(v)
                .iter()
                .zip(g.out_w(v))
                .filter(|&(&u, _)| u as usize != v)
                .map(|(_, &x)| w(x))
                .sum()
        })
        .collect();
    let mut energy: f64 = degree.iter().map(|d| d * d).sum();
    for (u, v, x) in g.edge_list() {
        if u != v {
            energy += 2.0 * w(x) * w(x);
        }
    }
    if normalized && energy == 0.0 {
        return Err(Error::InvalidArgument(
            "normalized Laplacian centrality is undefined without edges (zero energy)".into(),
        ));
    }
    let scores = (0..n).map(|v| {
        let mut drop = degree[v] * degree[v];
        for (&u, &x) in g.out(v).iter().zip(g.out_w(v)) {
            let u = u as usize;
            if u != v {
                let x = w(x);
                drop += 2.0 * degree[u] * x + x * x;
            }
        }
        (v, if normalized { drop / energy } else { drop })
    });
    Ok(to_map(&g, scores))
}

/// VoteRank (Zhang et al.): repeatedly elects the node with the most votes from its neighbors
/// (in-neighbors' votes go to their predecessors in a directed graph), then lowers the voting
/// ability of the winner's neighbors by `1 / average degree`. Returns up to `number_of_nodes`
/// winners (all nodes by default) in election order; stops early when no votes remain.
pub fn voterank(snapshot: &Snapshot, number_of_nodes: Option<usize>) -> Vec<Arc<str>> {
    let g = snapshot.frozen();
    let n = g.n();
    let rounds = number_of_nodes.unwrap_or(n).min(n);
    if n == 0 || rounds == 0 {
        return Vec::new();
    }
    let total_degree: usize = if g.directed {
        (0..n).map(|v| g.out(v).len()).sum()
    } else {
        (0..n).map(|v| g.degree(v)).sum()
    };
    let average = total_degree as f64 / n as f64;
    let edges = g.edge_list();
    let mut score = vec![0.0f64; n];
    let mut ability = vec![1.0f64; n];
    let mut elected = vec![false; n];
    let mut winners = Vec::new();
    for _ in 0..rounds {
        g.tick_by(1 + (n + edges.len()) / 64);
        score.iter_mut().for_each(|s| *s = 0.0);
        for &(u, v, _) in &edges {
            score[u] += ability[v];
            if !g.directed {
                score[v] += ability[u];
            }
        }
        for (v, s) in score.iter_mut().enumerate() {
            if elected[v] {
                *s = 0.0;
            }
        }
        let mut best = 0;
        for v in 1..n {
            if score[v] > score[best] {
                best = v;
            }
        }
        if score[best] == 0.0 {
            break;
        }
        winners.push(best);
        elected[best] = true;
        ability[best] = 0.0;
        for &u in g.out(best) {
            let u = u as usize;
            ability[u] = (ability[u] - 1.0 / average).max(0.0);
        }
    }
    to_ids(&g, winners)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::graph::Graph;

    /// `s`, then `layers` layers of two nodes, then `t`, every node joined to both nodes of
    /// the next layer: `2^layers` shortest `s`-`t` paths, half of them through each node.
    fn ladder(layers: usize) -> Snapshot {
        let mut levels = vec![vec!["s".to_string()]];
        for i in 0..layers {
            levels.push(vec![format!("{i:04}a"), format!("{i:04}b")]);
        }
        levels.push(vec!["t".to_string()]);
        let mut g = Graph::directed();
        g.add_nodes(levels.iter().flatten().map(String::as_str))
            .unwrap();
        for pair in levels.windows(2) {
            for u in &pair[0] {
                for v in &pair[1] {
                    g.add_edge(u, v, 1).unwrap();
                }
            }
        }
        g.commit("ladder")
    }

    #[test]
    fn path_counts_beyond_the_float_range_keep_their_ratios() {
        for layers in [20, 1024, 1025, 1100] {
            let s = ladder(layers);
            for weighted in [false, true] {
                let bc =
                    betweenness_centrality_subset(&s, &["s"], &["t"], weighted, false).unwrap();
                for (v, &x) in &bc {
                    let want = if &**v == "s" || &**v == "t" { 0.0 } else { 0.5 };
                    assert_eq!(x, want, "{layers} layers, node {v}");
                }
            }
        }
        let s = ladder(1100);
        let bc = betweenness_centrality(&s, false, false, false);
        assert!(bc.values().all(|x| x.is_finite()));
        // Both nodes of a layer are symmetric.
        assert_eq!(bc["0500a"], bc["0500b"]);
        assert!(bc["0500a"] > 0.0);
        let eb = edge_betweenness_centrality(&s, true, false);
        assert!(eb.values().all(|x| x.is_finite() && *x > 0.0));
    }

    #[test]
    fn katz_normalization_is_independent_of_the_scale_of_beta() {
        let mut g = Graph::directed();
        g.add_nodes(["x", "y"]).unwrap();
        let s = g.commit("pair");
        let half = std::f64::consts::FRAC_1_SQRT_2;
        for beta in [1e200, 1e-200, 1e-310, 1.0, 3.0] {
            let k = katz_centrality(&s, 0.1, beta, false, 100, 1e-6, true).unwrap();
            for &x in k.values() {
                assert!((x - half).abs() <= 2.0 * f64::EPSILON, "beta {beta}: {x}");
            }
            let norm: f64 = k.values().map(|x| x * x).sum();
            assert!((norm - 1.0).abs() <= 4.0 * f64::EPSILON);
            let raw = katz_centrality(&s, 0.1, beta, false, 100, 1e-6, false).unwrap();
            assert!(raw.values().all(|&x| x == beta));
        }
        // The arc's weight does not count: the scores are (beta, 3 beta). The absolute tolerance
        // once accepted the first, uniform iterate when beta was below it.
        let mut g = Graph::directed();
        g.add_nodes(["x", "y"]).unwrap();
        g.add_edge("x", "y", 0).unwrap();
        let s = g.commit("arc");
        let root = 10f64.sqrt();
        for beta in [
            1.0,
            1e-7,
            1e-20,
            1e-200,
            5e-324,
            1e200,
            f64::MAX,
            -1.0,
            -1e-9,
        ] {
            let k = katz_centrality(&s, 2.0, beta, false, 100, 1e-6, true).unwrap();
            let want = [beta.signum() / root, beta.signum() * 3.0 / root];
            for (x, want) in k.values().zip(want) {
                assert!((x - want).abs() <= 4.0 * f64::EPSILON, "beta {beta}: {k:?}");
            }
        }
        for normalized in [false, true] {
            let zero = katz_centrality(&s, 2.0, 0.0, false, 100, 1e-6, normalized).unwrap();
            assert!(zero.values().all(|&x| x == 0.0));
        }
        let raw = katz_centrality(&s, 2.0, 1e-3, false, 100, 1e-6, false).unwrap();
        assert_eq!(raw.into_values().collect::<Vec<_>>(), [1e-3, 3e-3]);
        // Unchanged where the plain sum of squares neither overflows nor underflows.
        let plain = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>().sqrt();
        for x in [[3.0, 4.0], [0.1, 0.7], [3e100, -4e100], [1e-100, 2e-100]] {
            assert_eq!(norm2(&x), plain(&x));
        }
        for (x, want) in [([3e200, 4e200], 5e200), ([3e-200, 4e-200], 5e-200)] {
            assert!((norm2(&x) / want - 1.0).abs() <= 2.0 * f64::EPSILON);
        }
        assert_eq!(norm2(&[0.0, -0.0]), 0.0);
    }

    /// Edges of weight 0 carry no strength, so the scores are those of the graph without them, also
    /// where that leaves no edge: there they were once all zero, though called normalized.
    #[test]
    fn weighted_hits_ignore_edges_without_strength() {
        let mut rng = Rng::new(305);
        for round in 0..100 {
            let directed = round % 2 == 0;
            let n = 1 + rng.below(6) as usize;
            let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let (mut all, mut positive) = (Graph::new(directed), Graph::new(directed));
            all.add_nodes(names.iter().map(String::as_str)).unwrap();
            positive
                .add_nodes(names.iter().map(String::as_str))
                .unwrap();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    let weight = rng.below(4 + 4 * (round % 5)).saturating_sub(3);
                    if rng.below(2) == 0 {
                        all.add_edge(&names[u], &names[v], weight).unwrap();
                        if weight > 0 {
                            positive.add_edge(&names[u], &names[v], weight).unwrap();
                        }
                    }
                }
            }
            let score = |g: &mut Graph| hits(&g.commit(""), true, 1_000_000, 1e-10, true).unwrap();
            let (got, want) = (score(&mut all), score(&mut positive));
            assert_eq!(got, want, "round {round}");
            for scores in [&got.0, &got.1] {
                assert!((scores.values().sum::<f64>() - 1.0).abs() < 1e-12);
                assert!(scores.values().all(|x| x.is_sign_positive()));
            }
        }
        // Unweighted, an edge of weight 0 is an edge.
        let mut g = Graph::directed();
        g.add_nodes(["x", "y"]).unwrap();
        g.add_edge("x", "y", 0).unwrap();
        let s = g.commit("arc");
        let (hubs, authorities) = hits(&s, false, 100, 1e-8, true).unwrap();
        assert_eq!((hubs["x"], authorities["y"]), (1.0, 1.0));
        let (hubs, authorities) = hits(&s, true, 100, 1e-8, true).unwrap();
        assert_eq!((hubs["x"], authorities["y"]), (0.5, 0.5));
    }

    /// Node and arc betweenness (unnormalized, ordered pairs from `sources` to `targets`) by
    /// enumerating every shortest simple path of a small directed graph.
    fn brute_force(
        n: usize,
        arcs: &[(usize, usize, u64)],
        sources: &[usize],
        targets: &[usize],
    ) -> (Vec<f64>, BTreeMap<(usize, usize), f64>) {
        fn paths(
            arcs: &[(usize, usize, u64)],
            t: usize,
            path: &mut Vec<usize>,
            cost: u64,
            out: &mut Vec<(u64, Vec<usize>)>,
        ) {
            let x = path[path.len() - 1];
            if x == t {
                out.push((cost, path.clone()));
                return;
            }
            for &(u, v, w) in arcs {
                if u == x && !path.contains(&v) {
                    path.push(v);
                    paths(arcs, t, path, cost + w, out);
                    path.pop();
                }
            }
        }
        let mut node = vec![0.0; n];
        let mut arc = BTreeMap::new();
        for &s in sources {
            for &t in targets {
                if s == t {
                    continue;
                }
                let mut all = Vec::new();
                paths(arcs, t, &mut vec![s], 0, &mut all);
                let Some(best) = all.iter().map(|p| p.0).min() else {
                    continue;
                };
                let shortest: Vec<&Vec<usize>> =
                    all.iter().filter(|p| p.0 == best).map(|p| &p.1).collect();
                let share = 1.0 / shortest.len() as f64;
                for p in shortest {
                    for &v in &p[1..p.len() - 1] {
                        node[v] += share;
                    }
                    for e in p.windows(2) {
                        *arc.entry((e[0], e[1])).or_insert(0.0) += share;
                    }
                }
            }
        }
        (node, arc)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-9 * (1.0 + b.abs())
    }

    #[test]
    fn zero_weight_arcs_between_equally_distant_nodes_count_every_path() {
        // s -> a directly and through b at the same cost, whichever of a and b sorts first.
        for (a, b) in [("a", "b"), ("b", "a")] {
            let mut g = Graph::directed();
            g.add_nodes(["s", a, b]).unwrap();
            g.add_edges([("s", a, 1), ("s", b, 1), (b, a, 0)]).unwrap();
            let snap = g.commit("dag");
            let bc = betweenness_centrality_subset(&snap, &["s"], &[a], true, false).unwrap();
            assert_eq!((bc[a], bc[b], bc["s"]), (0.0, 0.5, 0.0));
            let eb = edge_betweenness_centrality(&snap, true, false);
            let arc = |u: &str, v: &str| eb[&(Arc::from(u), Arc::from(v))];
            assert_eq!((arc(b, a), arc("s", a), arc("s", b)), (1.5, 0.5, 1.5));
            assert_eq!(betweenness_centrality(&snap, true, false, false)[b], 0.5);
        }
        // Random DAGs with zero weights and shuffled IDs against enumeration.
        let mut rng = Rng::new(50);
        for _ in 0..300 {
            let n = 2 + rng.below(6) as usize;
            let mut names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            rng.shuffle(&mut names);
            let mut arcs = Vec::new();
            for u in 0..n {
                for v in u + 1..n {
                    if rng.below(3) != 0 {
                        arcs.push((u, v, rng.below(3)));
                    }
                }
            }
            let mut g = Graph::directed();
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            g.add_edges(
                arcs.iter()
                    .map(|&(u, v, w)| (names[u].as_str(), names[v].as_str(), w)),
            )
            .unwrap();
            let snap = g.commit("dag");
            let all: Vec<usize> = (0..n).collect();
            let (node, arc) = brute_force(n, &arcs, &all, &all);
            let bc = betweenness_centrality(&snap, true, false, false);
            for v in 0..n {
                assert!(close(bc[names[v].as_str()], node[v]), "{arcs:?} {v}");
            }
            let eb = edge_betweenness_centrality(&snap, true, false);
            for &(u, v, _) in &arcs {
                let key = (Arc::from(names[u].as_str()), Arc::from(names[v].as_str()));
                let want = arc.get(&(u, v)).copied().unwrap_or(0.0);
                assert!(close(eb[&key], want), "{arcs:?} ({u}, {v})");
            }
            let (sources, targets) = (vec![0, n / 2], vec![n - 1, n / 2]);
            let (node, _) = brute_force(n, &arcs, &sources, &targets);
            let ids = |vs: &[usize]| vs.iter().map(|&v| names[v].clone()).collect::<Vec<_>>();
            let (s, t) = (ids(&sources), ids(&targets));
            let s: Vec<&str> = s.iter().map(String::as_str).collect();
            let t: Vec<&str> = t.iter().map(String::as_str).collect();
            let sub = betweenness_centrality_subset(&snap, &s, &t, true, false).unwrap();
            for v in 0..n {
                assert!(close(sub[names[v].as_str()], node[v]), "{arcs:?} {v}");
            }
        }
        // Zero-weight cycles (every zero-weight undirected edge) stay finite and deterministic.
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b", "c", "d"]).unwrap();
        g.add_edges([
            ("a", "b", 1),
            ("a", "c", 1),
            ("b", "c", 0),
            ("b", "d", 1),
            ("c", "d", 0),
        ])
        .unwrap();
        let snap = g.commit("cycle");
        let bc = betweenness_centrality(&snap, true, false, false);
        assert!(bc.values().all(|x| x.is_finite() && *x >= 0.0));
        assert_eq!(bc, betweenness_centrality(&snap, true, false, false));
        assert!(
            edge_betweenness_centrality(&snap, true, true)
                .values()
                .all(|x| x.is_finite())
        );
    }

    #[test]
    fn counts_round_like_floats() {
        let x = Count::of(3.0, 0).add(Count::of(1.0, 60));
        assert_eq!(x.times(Count::ONE), 3.0 + 2f64.powi(60));
        let big = Count::of(1.5, 5000);
        assert_eq!(big.divide(3.0).times(big), 3.0);
        assert_eq!(Count::of(1.0, 3000).times(Count::of(1.0, -3001)), 0.5);
        assert_eq!(Count::of(1.0, 1024).times(Count::ONE), f64::INFINITY);
        // The smallest subnormal, spelled as bits: `powi` is not exactly rounded, and
        // `2f64.powi(-1074)` evaluated to 0.0 on the Linux and macOS CI runners.
        assert_eq!(Count::of(1.0, -1074).times(Count::ONE), f64::from_bits(1));
        assert_eq!(
            Count::of(f64::MIN_POSITIVE / 4.0, 0).times(Count::ONE),
            f64::MIN_POSITIVE / 4.0
        );
        assert_eq!(Count::of(0.1, 0).divide(0.3).times(Count::ONE), 0.3 / 0.1);
    }

    /// Subnormal numbers, negative zero and the ends of the range. The last case is rounded twice
    /// here and once by `portable::times_pow2`.
    #[test]
    fn powers_of_two_scale_to_exact_bits() {
        let least = f64::from_bits(1);
        for (x, e, want) in [
            (-0.0, 5, -0.0),
            (-0.0, -5000, -0.0),
            (-1.0, -1074, -least),
            (least, 2097, pow2(1023)),
            (1.5, 1023, 1.5 * pow2(1023)),
            (1.0, 1024, f64::INFINITY),
            (3.0, -1074, f64::from_bits(3)),
            (
                f64::from_bits(0x3d04_abf9_44c4_ff07),
                -1023,
                f64::from_bits(20),
            ),
        ] {
            assert_eq!(times_pow2(x, e).to_bits(), want.to_bits(), "{x:e} {e}");
        }
        for (x, want) in [
            (least, -1074),
            (f64::from_bits(3), -1073),
            (f64::MIN_POSITIVE, -1022),
            (f64::MIN_POSITIVE - least, -1023),
            (1.0, 0),
            (f64::MAX, 1023),
        ] {
            assert_eq!(exponent(x), want, "{x:e}");
        }
    }
}
