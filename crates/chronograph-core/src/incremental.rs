//! Incremental versions of whole-graph measures, following versions like the other indexes:
//! [`PageRankIndex`] (dynamic PageRank by residual push) and [`LocalIndex`] (any node-local
//! function, recomputed only around the changes).
//!
//! # Dynamic PageRank
//!
//! [`PageRankIndex`] maintains the PageRank of [`crate::pagerank`] (LDBC Graphalytics: uniform
//! teleport, dangling nodes spread evenly, weights ignored) as an estimate `x` with its *exact*
//! residual `r = b + d·x·P − x`, where `b = (1 − d)/n` and `P` is the random-walk matrix with
//! uniform rows for dangling nodes. Since the scores solve `π = b + d·π·P`, the error satisfies
//! `‖x − π‖₁ ≤ ‖r‖₁ / (1 − d)`. A version change alters `r` only at the out-neighbors of nodes
//! whose arcs changed, plus a uniform term (teleport and dangling mass shift when nodes or
//! dangling nodes come and go); *pushing* a node moves its residual into `x` and spreads
//! `d·r/out` to its out-neighbors (the forward push of Andersen et al. 2006 with signed residuals,
//! as in the dynamic algorithm of Zhang, Lofgren and Goel, KDD 2016). The uniform term is folded
//! in exactly by rescaling: because `Σ_k 1·(dP)^k = n·π/(1 − d)`, a uniform residual `u` gives
//! `π = (x + Σ_k r·(dP)^k) / (1 − u·n/(1 − d))`, so `x` and `r` are divided by that factor, kept
//! as one lazy scale (`O(1)`). Each update pushes every touched node below `ε = tolerance ·
//! (1 − d) / (2n)` and tracks an upper bound on `‖r‖₁`; when the bound would exceed `tolerance ·
//! (1 − d)`, one cleanup pass pushes every node (reported as `cleanup`). So `‖x − π‖₁ ≤
//! tolerance` always holds, up to floating-point rounding, and the work of an update is
//! proportional to the region the change disturbs.
//!
//! # Local measures
//!
//! [`LocalIndex`] keeps one value per node of a function whose value at a node depends only on
//! the graph within `radius` hops of it (ignoring direction): node and edge existence, weights and
//! attributes. Moving to another version recomputes the function at the nodes within `radius`
//! hops of a change (in the old or the new version) and shares every other value.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::attrs::Value;
use crate::diff::{GraphDiff, diff};
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::pvec::{CopyStats, PVec};
use crate::sssp::UpdateMode;
use crate::symbols::Handle;

fn handle(snapshot: &Snapshot, id: &str) -> Option<Handle> {
    snapshot
        .inner
        .lineage
        .symbols
        .lookup(id)
        .filter(|&h| snapshot.state().contains(h))
}

/// Handles of every node, in no particular order.
fn handles(snapshot: &Snapshot) -> Vec<Handle> {
    snapshot
        .state()
        .nodes
        .iter()
        .filter(|(_, e)| e.is_some())
        .map(|(h, _)| h as Handle)
        .collect()
}

/// `(id, value)` for every present value, sorted by ID.
fn sorted_values<T: Clone>(snapshot: &Snapshot, values: &PVec<Option<T>>) -> Vec<(Arc<str>, T)> {
    let names = snapshot.names();
    snapshot
        .sorted_handles(&names)
        .into_iter()
        .filter_map(|h| {
            values
                .get(h as usize)
                .and_then(Option::as_ref)
                .map(|v| (names.arc(h), v.clone()))
        })
        .collect()
}

/// Statistics of one [`PageRankIndex`] build or update.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct PageRankStats {
    /// Nodes whose arcs, existence or residual changed directly.
    pub touched_nodes: usize,
    /// Push operations.
    pub pushes: u64,
    /// Whether a cleanup pass pushed every node.
    pub cleanup: bool,
}

/// Dynamic PageRank (see the [module documentation](self)). Cloning is `O(1)`.
#[derive(Clone)]
pub struct PageRankIndex {
    snapshot: Snapshot,
    damping: f64,
    tolerance: f64,
    /// Scores and residuals per handle, both multiplied by `scale`.
    x: PVec<Option<f64>>,
    r: PVec<Option<f64>>,
    scale: f64,
    /// Sum of the scores of the dangling nodes.
    dangling: f64,
    /// `‖r‖₁` (tracked exactly, up to rounding; remeasured by builds and cleanups).
    residual_bound: f64,
    mode: UpdateMode,
    stats: PageRankStats,
}

impl std::fmt::Debug for PageRankIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageRankIndex")
            .field("version_id", &self.snapshot.version_id())
            .field("mode", &self.mode)
            .field("error_bound", &self.error_bound())
            .finish()
    }
}

/// Mutable push state of one build or update.
struct Push<'s> {
    snapshot: &'s Snapshot,
    d: f64,
    n: usize,
    eps: f64,
    x: PVec<Option<f64>>,
    r: PVec<Option<f64>>,
    scale: f64,
    /// Uniform residual over every node, in actual units.
    uniform: f64,
    dangling: f64,
    bound: f64,
    pushes: u64,
    copies: CopyStats,
}

impl Push<'_> {
    fn get(v: &PVec<Option<f64>>, h: Handle) -> f64 {
        v.get(h as usize).copied().flatten().unwrap_or(0.0)
    }

    fn residual(&self, h: Handle) -> f64 {
        self.scale * Self::get(&self.r, h)
    }

    fn score(&self, h: Handle) -> f64 {
        self.scale * Self::get(&self.x, h)
    }

    fn add_residual(&mut self, h: Handle, delta: f64) {
        let before = Self::get(&self.r, h);
        let stored = before + delta / self.scale;
        self.r.set(h as usize, Some(stored), &mut self.copies);
        self.bound += self.scale * (stored.abs() - before.abs());
    }

    /// Recomputes `bound` (`‖r‖₁` of the sparse part) exactly.
    fn measure(&mut self) {
        self.bound = handles(self.snapshot)
            .into_iter()
            .map(|h| self.residual(h).abs())
            .sum();
    }

    fn add_score(&mut self, h: Handle, delta: f64) {
        let stored = Self::get(&self.x, h) + delta / self.scale;
        self.x.set(h as usize, Some(stored), &mut self.copies);
    }

    /// Folds the uniform residual into `x` and `r` by rescaling; `false` if impossible.
    fn absorb(&mut self) -> bool {
        if self.uniform == 0.0 {
            return true;
        }
        let c = 1.0 - self.uniform * self.n as f64 / (1.0 - self.d);
        if !(c.is_finite() && c > 0.0) {
            return false;
        }
        self.scale /= c;
        self.dangling /= c;
        self.bound /= c;
        self.uniform = 0.0;
        true
    }

    /// Pushes the `initial` nodes (and whatever they activate) until every residual this call
    /// touched is at most `eps`, folding the uniform residual in by rescaling.
    fn run(&mut self, initial: impl IntoIterator<Item = Handle>, limit: u64) -> Result<()> {
        let state = self.snapshot.state();
        let mut queue: VecDeque<Handle> = VecDeque::new();
        let mut queued: HashSet<Handle> = HashSet::new();
        let mut touched: HashSet<Handle> = HashSet::new();
        for h in initial {
            touched.insert(h);
            if queued.insert(h) {
                queue.push_back(h);
            }
        }
        loop {
            while let Some(h) = queue.pop_front() {
                queued.remove(&h);
                let rv = self.residual(h);
                if rv.abs() <= self.eps {
                    continue;
                }
                self.pushes += 1;
                if self.pushes > limit {
                    return Err(Error::NoConvergence(self.pushes.min(u32::MAX as u64) as u32));
                }
                self.r.set(h as usize, Some(0.0), &mut self.copies);
                self.bound = (self.bound - rv.abs()).max(0.0);
                self.add_score(h, rv);
                let out = state.out(h);
                if out.is_empty() {
                    // A dangling node spreads evenly: a uniform residual.
                    self.dangling += rv;
                    self.uniform += self.d * rv / self.n as f64;
                    continue;
                }
                let share = self.d * rv / out.len() as f64;
                for a in out.iter() {
                    self.add_residual(a.node, share);
                    touched.insert(a.node);
                    if !queued.contains(&a.node) && self.residual(a.node).abs() > self.eps {
                        queued.insert(a.node);
                        queue.push_back(a.node);
                    }
                }
            }
            if self.uniform == 0.0 {
                return Ok(());
            }
            if !self.absorb() {
                return Err(Error::InvalidArgument(
                    "the PageRank update cannot fold the uniform residual in".into(),
                ));
            }
            // Rescaling grows the residuals by the same factor; recheck the touched nodes.
            for &h in &touched {
                if self.residual(h).abs() > self.eps && queued.insert(h) {
                    queue.push_back(h);
                }
            }
            if queue.is_empty() {
                return Ok(());
            }
        }
    }
}
impl PageRankIndex {
    /// Builds the index (mode `Build`): scores within `tolerance` (L1) of PageRank with
    /// `damping` in `[0, 1)`. `InvalidArgument` for other parameters (`tolerance > 0`).
    pub fn build(snapshot: &Snapshot, damping: f64, tolerance: f64) -> Result<PageRankIndex> {
        if !(damping.is_finite() && (0.0..1.0).contains(&damping)) {
            return Err(Error::InvalidArgument(format!(
                "damping must lie in [0, 1) for a PageRank index, got {damping}"
            )));
        }
        if !(tolerance.is_finite() && tolerance > 0.0) {
            return Err(Error::InvalidArgument(format!(
                "tolerance must be finite and positive, got {tolerance}"
            )));
        }
        let all = handles(snapshot);
        let n = all.len();
        let mut index = PageRankIndex {
            snapshot: snapshot.clone(),
            damping,
            tolerance,
            x: PVec::new(),
            r: PVec::new(),
            scale: 1.0,
            dangling: 0.0,
            residual_bound: 0.0,
            mode: UpdateMode::Build,
            stats: PageRankStats::default(),
        };
        if n == 0 {
            return Ok(index);
        }
        let state = snapshot.state();
        let nf = n as f64;
        let mut copies = CopyStats::default();
        let mut x = PVec::new();
        let mut dangling = 0.0;
        for &h in &all {
            x.set(h as usize, Some(1.0 / nf), &mut copies);
            if state.out(h).is_empty() {
                dangling += 1.0 / nf;
            }
        }
        // r = b + d·x·P − x with x uniform.
        let mut inflow: HashMap<Handle, f64> = HashMap::with_capacity(n);
        for &u in &all {
            let out = state.out(u);
            if !out.is_empty() {
                let share = damping / nf / out.len() as f64;
                for a in out.iter() {
                    *inflow.entry(a.node).or_insert(0.0) += share;
                }
            }
        }
        let base = (1.0 - damping) / nf + damping * dangling / nf;
        let mut r = PVec::new();
        let mut bound = 0.0;
        for &h in &all {
            let value = base + inflow.get(&h).copied().unwrap_or(0.0) - 1.0 / nf;
            r.set(h as usize, Some(value), &mut copies);
            bound += value.abs();
        }
        let mut push = Push {
            snapshot,
            d: damping,
            n,
            eps: tolerance * (1.0 - damping) / (2.0 * nf),
            x,
            r,
            scale: 1.0,
            uniform: 0.0,
            dangling,
            bound,
            pushes: 0,
            copies,
        };
        let limit = push_limit(snapshot, damping, tolerance);
        push.run(all, limit)?;
        push.measure();
        index.finish(push, n, true);
        Ok(index)
    }

    fn finish(&mut self, push: Push<'_>, touched: usize, cleanup: bool) {
        self.x = push.x;
        self.r = push.r;
        self.scale = push.scale;
        self.dangling = push.dangling;
        self.residual_bound = push.bound;
        self.stats = PageRankStats {
            touched_nodes: touched,
            pushes: push.pushes,
            cleanup,
        };
    }

    /// The index for `target`, any version of the same lineage (`UnrelatedLineage` otherwise):
    /// updated incrementally from the changes between the two versions (mode `Incremental`), or
    /// rebuilt (mode `Rebuild`) when a version has no nodes or the update would not converge.
    pub fn at(&self, target: &Snapshot) -> Result<PageRankIndex> {
        if self.snapshot.same_version(target) {
            return Ok(self.clone());
        }
        let changes = diff(&self.snapshot, target)?;
        let (old, new) = (&self.snapshot, target);
        let (n, n2) = (old.node_count(), new.node_count());
        if n == 0 || n2 == 0 {
            let mut rebuilt = PageRankIndex::build(target, self.damping, self.tolerance)?;
            rebuilt.mode = UpdateMode::Rebuild;
            return Ok(rebuilt);
        }
        match self.update(&changes, target) {
            Ok(index) => Ok(index),
            Err(Error::NoConvergence(_) | Error::InvalidArgument(_)) => {
                let mut rebuilt = PageRankIndex::build(target, self.damping, self.tolerance)?;
                rebuilt.mode = UpdateMode::Rebuild;
                Ok(rebuilt)
            }
            Err(e) => Err(e),
        }
    }

    fn update(&self, changes: &GraphDiff, target: &Snapshot) -> Result<PageRankIndex> {
        let (old, new) = (&self.snapshot, target);
        let d = self.damping;
        let (n, n2) = (old.node_count(), new.node_count());
        let (os, ns) = (old.state(), new.state());
        let mut push = Push {
            snapshot: new,
            d,
            n: n2,
            eps: self.tolerance * (1.0 - d) / (2.0 * n2 as f64),
            x: self.x.clone(),
            r: self.r.clone(),
            scale: self.scale,
            uniform: 0.0,
            dangling: self.dangling,
            bound: self.residual_bound,
            pushes: 0,
            copies: CopyStats::default(),
        };
        // Nodes whose out-arcs changed (both endpoints if undirected).
        let mut rows: BTreeSet<Handle> = BTreeSet::new();
        let directed = new.is_directed();
        for (u, v, _) in changes.added_edges.iter().chain(&changes.removed_edges) {
            for (id, tail) in [(u, true), (v, false)] {
                if (tail || !directed)
                    && let Some(h) = handle(old, id).or_else(|| handle(new, id))
                {
                    rows.insert(h);
                }
            }
        }
        let added: Vec<Handle> = changes
            .added_nodes
            .iter()
            .filter_map(|id| handle(new, id))
            .collect();
        let removed: Vec<Handle> = changes
            .removed_nodes
            .iter()
            .filter_map(|id| handle(old, id))
            .collect();
        let old_dangling_mass = push.dangling;
        let mut sparse: HashMap<Handle, f64> = HashMap::new();
        for &u in &rows {
            let xu = push.score(u);
            let was = os.contains(u).then(|| os.out(u));
            let is = ns.contains(u).then(|| ns.out(u));
            if let Some(out) = was {
                if out.is_empty() {
                    push.dangling -= xu;
                } else {
                    let share = d * xu / out.len() as f64;
                    for a in out.iter() {
                        *sparse.entry(a.node).or_insert(0.0) -= share;
                    }
                }
            }
            if let Some(out) = is {
                if out.is_empty() {
                    push.dangling += xu;
                } else {
                    let share = d * xu / out.len() as f64;
                    for a in out.iter() {
                        *sparse.entry(a.node).or_insert(0.0) += share;
                    }
                }
            }
        }
        // Removed nodes without arcs may still have been dangling; new ones are (x = 0).
        for &h in &removed {
            if !rows.contains(&h) && os.out(h).is_empty() {
                push.dangling -= push.score(h);
            }
        }
        let (nf, n2f) = (n as f64, n2 as f64);
        let uniform =
            (1.0 - d) * (1.0 / n2f - 1.0 / nf) + d * (push.dangling / n2f - old_dangling_mass / nf);
        push.uniform = uniform;
        for &h in &removed {
            let rv = push.residual(h);
            push.bound = (push.bound - rv.abs()).max(0.0);
            push.x.set(h as usize, None, &mut push.copies);
            push.r.set(h as usize, None, &mut push.copies);
        }
        let fresh = (1.0 - d) / nf + d * old_dangling_mass / nf;
        let mut queue: VecDeque<Handle> = VecDeque::new();
        for &h in &added {
            push.x.set(h as usize, Some(0.0), &mut push.copies);
            push.r.set(h as usize, Some(0.0), &mut push.copies);
            push.add_residual(h, fresh);
            queue.push_back(h);
        }
        for (&h, &delta) in &sparse {
            if ns.contains(h) {
                push.add_residual(h, delta);
                queue.push_back(h);
            }
        }
        let touched = rows.len() + added.len() + removed.len();
        let limit = push_limit(new, d, self.tolerance);
        push.run(queue, limit)?;
        let mut cleanup = false;
        if push.bound > self.tolerance * (1.0 - d) {
            cleanup = true;
            push.run(handles(new), limit.saturating_mul(2))?;
            push.measure();
        }
        let mut index = PageRankIndex {
            snapshot: new.clone(),
            damping: d,
            tolerance: self.tolerance,
            x: PVec::new(),
            r: PVec::new(),
            scale: 1.0,
            dangling: 0.0,
            residual_bound: 0.0,
            mode: UpdateMode::Incremental,
            stats: PageRankStats::default(),
        };
        index.finish(push, touched, cleanup);
        Ok(index)
    }

    /// Score of `node` (`None` if absent). `O(log n)`.
    pub fn score(&self, node: &str) -> Option<f64> {
        let h = handle(&self.snapshot, node)?;
        Some(self.scale * self.x.get(h as usize).copied().flatten().unwrap_or(0.0))
    }

    /// Every score, sorted by node ID. `O(n log n)`.
    pub fn scores(&self) -> Vec<(Arc<str>, f64)> {
        sorted_values(&self.snapshot, &self.x)
            .into_iter()
            .map(|(id, x)| (id, x * self.scale))
            .collect()
    }

    /// Guaranteed bound on the L1 distance of [`PageRankIndex::scores`] from the exact PageRank
    /// (at most the tolerance, up to floating-point rounding).
    pub fn error_bound(&self) -> f64 {
        self.residual_bound / (1.0 - self.damping)
    }

    /// The damping factor.
    pub fn damping(&self) -> f64 {
        self.damping
    }

    /// The tolerance (L1 error bound) the index maintains.
    pub fn tolerance(&self) -> f64 {
        self.tolerance
    }

    /// The snapshot the scores describe.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Work done by the last build or update.
    pub fn stats(&self) -> PageRankStats {
        self.stats
    }
}

/// A generous bound on the pushes of one build or update before falling back to a rebuild.
fn push_limit(snapshot: &Snapshot, damping: f64, tolerance: f64) -> u64 {
    let size = (snapshot.node_count() + snapshot.edge_count() + 1) as f64;
    let rounds = ((tolerance * (1.0 - damping) / 4.0).ln() / damping.max(1e-3).ln()).abs() + 8.0;
    (size * rounds * 4.0).min(1e12) as u64
}

/// Statistics of one [`LocalIndex`] build or update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalStats {
    /// Nodes changed directly (added, removed, endpoints of changed edges, nodes or edges whose
    /// attributes changed).
    pub seeds: usize,
    /// Nodes whose value was (re)computed.
    pub recomputed: usize,
    /// Nodes whose value was dropped with the node.
    pub removed: usize,
}

/// One value per node of a local function, maintained along versions (see the [module
/// documentation](self)). Cloning is `O(1)`.
#[derive(Clone)]
pub struct LocalIndex {
    snapshot: Snapshot,
    radius: usize,
    values: PVec<Option<Value>>,
    mode: UpdateMode,
    stats: LocalStats,
}

impl std::fmt::Debug for LocalIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalIndex")
            .field("version_id", &self.snapshot.version_id())
            .field("radius", &self.radius)
            .field("mode", &self.mode)
            .field("stats", &self.stats)
            .finish()
    }
}

/// Nodes within `radius` hops of `seeds` in `snapshot`, ignoring direction.
fn ball(snapshot: &Snapshot, seeds: &[Handle], radius: usize, out: &mut HashSet<Handle>) {
    let state = snapshot.state();
    let directed = snapshot.is_directed();
    let mut frontier: Vec<Handle> = seeds
        .iter()
        .copied()
        .filter(|&h| state.contains(h))
        .collect();
    let mut seen: HashSet<Handle> = frontier.iter().copied().collect();
    out.extend(frontier.iter().copied());
    // An empty frontier stays empty: stop there, so the work never depends on `radius` beyond
    // the eccentricity of the seeds (any radius, up to `usize::MAX`, is valid).
    for _ in 0..radius {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for &h in &frontier {
            let around = state
                .out(h)
                .iter()
                .chain(if directed { state.inc(h) } else { &[] });
            for a in around {
                if seen.insert(a.node) {
                    next.push(a.node);
                }
            }
        }
        out.extend(next.iter().copied());
        frontier = next;
    }
}

impl LocalIndex {
    /// Builds the index: `f(snapshot, node)` for every node, which must depend only on the graph
    /// within `radius` hops of the node (ignoring direction). An error from `f` aborts.
    pub fn build<E: From<Error>>(
        snapshot: &Snapshot,
        radius: usize,
        mut f: impl FnMut(&Snapshot, &str) -> std::result::Result<Value, E>,
    ) -> std::result::Result<LocalIndex, E> {
        let names = snapshot.names();
        let mut values = PVec::new();
        let mut copies = CopyStats::default();
        let all = snapshot.sorted_handles(&names);
        for &h in &all {
            let v = f(snapshot, names.get(h))?;
            values.set(h as usize, Some(v), &mut copies);
        }
        Ok(LocalIndex {
            snapshot: snapshot.clone(),
            radius,
            values,
            mode: UpdateMode::Build,
            stats: LocalStats {
                seeds: all.len(),
                recomputed: all.len(),
                removed: 0,
            },
        })
    }

    /// The index for `target` (any version of the same lineage): `f` is called again only for
    /// the nodes within the radius of a change, in ID order; every other value is shared.
    /// `f` must be the function the index was built with.
    pub fn at<E: From<Error>>(
        &self,
        target: &Snapshot,
        mut f: impl FnMut(&Snapshot, &str) -> std::result::Result<Value, E>,
    ) -> std::result::Result<LocalIndex, E> {
        if self.snapshot.same_version(target) {
            return Ok(self.clone());
        }
        let changes = diff(&self.snapshot, target)?;
        let (old, new) = (&self.snapshot, target);
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        ids.extend(changes.added_nodes.iter().map(|s| &**s));
        ids.extend(changes.removed_nodes.iter().map(|s| &**s));
        for (u, v, _) in changes.added_edges.iter().chain(&changes.removed_edges) {
            ids.extend([&**u, &**v]);
        }
        for (u, v, ..) in &changes.weight_changes {
            ids.extend([&**u, &**v]);
        }
        ids.extend(changes.node_attr_changes.iter().map(|c| &*c.0));
        for c in &changes.edge_attr_changes {
            ids.extend([&*c.0, &*c.1]);
        }
        let seeds_old: Vec<Handle> = ids.iter().filter_map(|id| handle(old, id)).collect();
        let seeds_new: Vec<Handle> = ids.iter().filter_map(|id| handle(new, id)).collect();
        let mut affected: HashSet<Handle> = HashSet::new();
        ball(old, &seeds_old, self.radius, &mut affected);
        ball(new, &seeds_new, self.radius, &mut affected);
        let names = new.names();
        let mut ordered: Vec<Handle> = affected.into_iter().collect();
        ordered.sort_by(|a, b| names.get(*a).cmp(names.get(*b)));
        let mut values = self.values.clone();
        let mut copies = CopyStats::default();
        let (mut recomputed, mut removed) = (0, 0);
        for h in ordered {
            if new.state().contains(h) {
                let v = f(new, names.get(h))?;
                values.set(h as usize, Some(v), &mut copies);
                recomputed += 1;
            } else if values.get(h as usize).is_some_and(Option::is_some) {
                values.set(h as usize, None, &mut copies);
                removed += 1;
            }
        }
        Ok(LocalIndex {
            snapshot: new.clone(),
            radius: self.radius,
            values,
            mode: UpdateMode::Incremental,
            stats: LocalStats {
                seeds: ids.len(),
                recomputed,
                removed,
            },
        })
    }

    /// Value of `node` (`None` if absent). `O(log n)`.
    pub fn value(&self, node: &str) -> Option<Value> {
        let h = handle(&self.snapshot, node)?;
        self.values.get(h as usize).cloned().flatten()
    }

    /// Every value, sorted by node ID. `O(n log n)`.
    pub fn values(&self) -> Vec<(Arc<str>, Value)> {
        sorted_values(&self.snapshot, &self.values)
    }

    /// The radius the index assumes.
    pub fn radius(&self) -> usize {
        self.radius
    }

    /// The snapshot the values describe.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.mode
    }

    /// Work done by the last build or update.
    pub fn stats(&self) -> LocalStats {
        self.stats
    }
}
