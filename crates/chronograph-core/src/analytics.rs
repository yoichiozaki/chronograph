//! Whole-graph analytics with deterministic results: PageRank and label propagation as
//! specified by the LDBC Graphalytics benchmark.
//!
//! Both work on one snapshot. Nodes are processed in ID order and every sum runs in a fixed
//! order (neighbors in ID order), so a result depends only on the graph content: the same
//! content in another lineage, another process or another branch gives bit-identical output.
//! Weights are ignored (both algorithms are defined on the unweighted structure).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::algorithms::frozen::HandleIndex;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::Handle;

/// Parameters of [`pagerank`].
///
/// ```
/// use chronograph_core::PageRankOptions;
///
/// let opts = PageRankOptions::new().with_damping(0.9).with_max_iterations(50);
/// assert_eq!((opts.damping, opts.max_iterations), (0.9, 50));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct PageRankOptions {
    /// Probability of following an arc instead of jumping to a uniformly random node; in
    /// `[0, 1]`. Default `0.85`.
    pub damping: f64,
    /// Upper bound on the number of iterations. Default `100`.
    pub max_iterations: u32,
    /// Stop as soon as one iteration changes the scores by at most this much in total (L1
    /// norm). With `0` the iterations stop early only at an exact fixed point, where further
    /// iterations would reproduce the same values bit for bit. Default `1e-10`.
    pub tolerance: f64,
}

impl Default for PageRankOptions {
    fn default() -> Self {
        PageRankOptions {
            damping: 0.85,
            max_iterations: 100,
            tolerance: 1e-10,
        }
    }
}

impl PageRankOptions {
    /// Default options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with `damping`.
    pub fn with_damping(mut self, damping: f64) -> Self {
        self.damping = damping;
        self
    }

    /// Returns these options with `max_iterations`.
    pub fn with_max_iterations(mut self, max_iterations: u32) -> Self {
        self.max_iterations = max_iterations;
        self
    }

    /// Returns these options with `tolerance`.
    pub fn with_tolerance(mut self, tolerance: f64) -> Self {
        self.tolerance = tolerance;
        self
    }
}

/// Result of [`pagerank`].
#[derive(Clone, Debug, PartialEq)]
pub struct PageRank {
    scores: Vec<(Arc<str>, f64)>,
    iterations: u32,
    converged: bool,
}

impl PageRank {
    /// Score of every node, sorted by ID. Scores sum to 1 up to rounding.
    pub fn scores(&self) -> &[(Arc<str>, f64)] {
        &self.scores
    }

    /// Score of `node`, `None` if the node is not in the analysed version. `O(log n)`.
    pub fn score(&self, node: &str) -> Option<f64> {
        self.scores
            .binary_search_by(|(n, _)| (**n).cmp(node))
            .ok()
            .map(|i| self.scores[i].1)
    }

    /// Iterations performed.
    pub fn iterations(&self) -> u32 {
        self.iterations
    }

    /// Whether the last iteration changed the scores by at most the tolerance.
    pub fn converged(&self) -> bool {
        self.converged
    }
}

/// Nodes in ID order and their positions in it by handle.
fn canonical(snapshot: &Snapshot) -> (Vec<Handle>, HandleIndex) {
    let order = snapshot.sorted_handles(&snapshot.names());
    let index = HandleIndex::new(&order, snapshot.edge_count(), snapshot.state().bound);
    (order, index)
}

/// PageRank as defined by LDBC Graphalytics: every node starts at `1/n`; one iteration gives
/// node `v` the score `(1 - d)/n + d · Σ PR(u)/out(u) + d/n · Σ PR(w)` where the first sum runs
/// over the arcs `u → v` (both directions of an undirected edge; a self-loop is an arc to
/// itself) and the second over the nodes `w` without outgoing arcs, whose score is spread
/// evenly. Iterations stop after `max_iterations` or once an iteration changes the scores by at
/// most `tolerance` (L1). `InvalidArgument` unless `0 <= damping <= 1` and `tolerance >= 0`
/// (both finite). Before iterating, sorts IDs in `O(n log n)` and builds neighbor arrays
/// in `O(n + m)` with a dense handle index. For widely spaced handles the index instead
/// stores `n` sorted entries and each neighbor lookup costs `O(log n)`. Each iteration
/// takes `O(n + m)`.
///
/// ```
/// use chronograph_core::{Graph, PageRankOptions, pagerank};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1)])?;
/// let pr = pagerank(&g.commit(""), PageRankOptions::new())?;
/// assert!((pr.score("a").unwrap() - 1.0 / 3.0).abs() < 1e-12);
/// assert!(pr.converged());
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn pagerank(snapshot: &Snapshot, options: PageRankOptions) -> Result<PageRank> {
    let d = options.damping;
    if !(d.is_finite() && (0.0..=1.0).contains(&d)) {
        return Err(Error::InvalidArgument(format!(
            "damping must lie in [0, 1], got {d}"
        )));
    }
    if !(options.tolerance.is_finite() && options.tolerance >= 0.0) {
        return Err(Error::InvalidArgument(format!(
            "tolerance must be finite and nonnegative, got {}",
            options.tolerance
        )));
    }
    let state = snapshot.state();
    let names = snapshot.names();
    let (order, index) = canonical(snapshot);
    let n = order.len();
    if n == 0 {
        return Ok(PageRank {
            scores: Vec::new(),
            iterations: 0,
            converged: true,
        });
    }
    let directed = snapshot.is_directed();
    let out_degree: Vec<f64> = order.iter().map(|&h| state.out(h).len() as f64).collect();
    // Sources of the arcs entering each node, in ID order (the bucket order).
    let sources: Vec<Vec<u32>> = order
        .iter()
        .map(|&h| {
            let adj = if directed { state.inc(h) } else { state.out(h) };
            adj.iter().map(|a| index.get(a.node)).collect()
        })
        .collect();
    let dangling: Vec<usize> = (0..n).filter(|&i| out_degree[i] == 0.0).collect();
    let nf = n as f64;
    let mut rank = vec![1.0 / nf; n];
    let mut next = vec![0.0; n];
    let ticker = Ticker::new();
    let mut iterations = 0;
    let mut converged = false;
    while iterations < options.max_iterations {
        let mut lost = 0.0;
        for &i in &dangling {
            lost += rank[i];
        }
        let base = (1.0 - d) / nf + d * lost / nf;
        let mut change = 0.0;
        for (v, srcs) in sources.iter().enumerate() {
            ticker.tick();
            let mut sum = 0.0;
            for &u in srcs {
                sum += rank[u as usize] / out_degree[u as usize];
            }
            next[v] = base + d * sum;
            change += (next[v] - rank[v]).abs();
        }
        std::mem::swap(&mut rank, &mut next);
        iterations += 1;
        if change <= options.tolerance {
            converged = true;
            break;
        }
    }
    Ok(PageRank {
        scores: order
            .iter()
            .zip(rank)
            .map(|(&h, r)| (names.arc(h), r))
            .collect(),
        iterations,
        converged,
    })
}

/// Result of [`label_propagation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelPropagation {
    labels: Vec<(Arc<str>, Arc<str>)>,
    iterations: u32,
    converged: bool,
}

impl LabelPropagation {
    /// `(node, label)` for every node, sorted by node. Labels are node IDs.
    pub fn labels(&self) -> &[(Arc<str>, Arc<str>)] {
        &self.labels
    }

    /// Label of `node`, `None` if the node is not in the analysed version. `O(log n)`.
    pub fn label(&self, node: &str) -> Option<Arc<str>> {
        self.labels
            .binary_search_by(|(n, _)| (**n).cmp(node))
            .ok()
            .map(|i| self.labels[i].1.clone())
    }

    /// Nodes grouped by label: each community sorted by ID, communities ordered by their
    /// smallest ID.
    pub fn communities(&self) -> Vec<Vec<Arc<str>>> {
        let mut groups: BTreeMap<&Arc<str>, Vec<Arc<str>>> = BTreeMap::new();
        for (n, l) in &self.labels {
            groups.entry(l).or_default().push(n.clone());
        }
        let mut out: Vec<Vec<Arc<str>>> = groups.into_values().collect();
        crate::cancel::sort_by(&mut out, |a, b| a[0].cmp(&b[0]));
        out
    }

    /// Iterations performed.
    pub fn iterations(&self) -> u32 {
        self.iterations
    }

    /// Whether an iteration changed no label (a fixed point: more iterations change nothing).
    pub fn converged(&self) -> bool {
        self.converged
    }
}

/// Community detection by label propagation as defined by LDBC Graphalytics (CDLP): every node
/// starts with its own ID as label; in each synchronous iteration a node takes the label that
/// is most frequent among its neighbors in the previous iteration, ties going to the smallest
/// label (UTF-8 order of IDs). On a directed graph both incoming and outgoing arcs count, so a
/// neighbor linked in both directions counts twice; a node without neighbors keeps its label.
/// Stops after `max_iterations`, or earlier at a fixed point (which further iterations would
/// not change). As for [`pagerank`], setup sorts IDs in `O(n log n)` and builds neighbor
/// arrays in `O(n + m)` with a dense handle index, or with `O(log n)` lookups for widely
/// spaced handles. Each iteration takes `O(n + m log d)` for maximum neighbor count `d`
/// (at least 2 for the logarithm).
///
/// ```
/// use chronograph_core::{Graph, label_propagation};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "x", "y", "z"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("x", "y", 1), ("y", "z", 1), ("z", "x", 1)])?;
/// let lp = label_propagation(&g.commit(""), 10);
/// assert_eq!(lp.communities().len(), 2);
/// assert_eq!(lp.label("c").as_deref(), Some("a"));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn label_propagation(snapshot: &Snapshot, max_iterations: u32) -> LabelPropagation {
    let state = snapshot.state();
    let names = snapshot.names();
    let (order, index) = canonical(snapshot);
    let n = order.len();
    let directed = snapshot.is_directed();
    // Neighbor indexes (with multiplicity); labels are indexes into `order`, so comparing
    // labels compares IDs.
    let neighbors: Vec<Vec<u32>> = order
        .iter()
        .map(|&h| {
            let mut ns: Vec<u32> = state.out(h).iter().map(|a| index.get(a.node)).collect();
            if directed {
                ns.extend(state.inc(h).iter().map(|a| index.get(a.node)));
            }
            ns
        })
        .collect();
    let mut label: Vec<u32> = (0..n as u32).collect();
    let mut next = label.clone();
    let mut seen: Vec<u32> = Vec::new();
    let mut iterations = 0;
    let mut converged = false;
    let ticker = Ticker::new();
    while iterations < max_iterations {
        let mut changed = false;
        for v in 0..n {
            ticker.tick();
            if neighbors[v].is_empty() {
                next[v] = label[v];
                continue;
            }
            seen.clear();
            seen.extend(neighbors[v].iter().map(|&u| label[u as usize]));
            seen.sort_unstable();
            let (mut best, mut best_count) = (seen[0], 0usize);
            let mut i = 0;
            while i < seen.len() {
                let mut j = i;
                while j < seen.len() && seen[j] == seen[i] {
                    j += 1;
                }
                if j - i > best_count {
                    best = seen[i];
                    best_count = j - i;
                }
                i = j;
            }
            next[v] = best;
            changed |= best != label[v];
        }
        std::mem::swap(&mut label, &mut next);
        iterations += 1;
        if !changed {
            converged = true;
            break;
        }
    }
    LabelPropagation {
        labels: order
            .iter()
            .zip(&label)
            .map(|(&h, &l)| (names.arc(h), names.arc(order[l as usize])))
            .collect(),
        iterations,
        converged,
    }
}
