//! Persistent single-source shortest paths with incremental advancement.
//!
//! A [`ShortestPaths`] index stores, for one root and one version, a persistent trie of labels
//! `(distance, predecessor)` (see [`crate::pvec`]). [`ShortestPaths::at`] moves the index to a
//! descendant version. What it may do incrementally is set by the index's [`UpdatePolicy`]:
//!
//! * [`UpdatePolicy::Conservative`] (default, the 0.1 contract): if every commit on the path
//!   only adds nodes, inserts edges or keeps/decreases weights, the update is **incremental**:
//!   the parent's labels are shared, changed arcs seed a priority queue on strict improvement,
//!   and improvements propagate by relaxing every outgoing arc of each settled vertex in the
//!   target version. Any node removal, edge deletion or weight increase on any traversed commit
//!   triggers a full **rebuild** with a recorded reason.
//! * [`UpdatePolicy::Dynamic`]: removals and weight increases are repaired as well. The labels
//!   whose shortest-path-tree path uses a removed or more expensive arc (the *affected region*)
//!   are invalidated, re-seeded from their incoming arcs and settled together with the
//!   improvements. When the affected region exceeds half of the reachable labels the update
//!   rebuilds instead (recorded reason), so the repair never costs much more than a rebuild.
//!
//! [`Direction::Reverse`] computes distances *to* the root along arc direction (a single-target
//! index); every statement here applies to the reversed graph.
//!
//! Correctness, insertion-only paths: old distances remain upper bounds because every old path
//! still exists with no larger cost. A strictly shorter path must use at least one changed arc.
//! Consider the first vertex on such a path whose label is too large: its predecessor on the
//! path is either unchanged (then the arc into it is a changed arc and was seeded) or was
//! improved, popped with its final distance and had all outgoing arcs relaxed. Either way the
//! label is corrected; induction over pop order (nonnegative weights) completes the argument.
//!
//! Correctness, dynamic repair (net changes between the two versions): a label outside the
//! affected region `A` belongs to a tree path whose arcs all still exist at no larger cost, so
//! it is an upper bound; labels in `A` restart from their incoming arcs from outside `A`. Take a
//! vertex `z` whose final label is too large, first on some shortest target path, and its
//! predecessor `q` on that path (exact label). If `q` was popped, it relaxed `q → z`. Otherwise
//! `q` kept its old label, is outside `A` and its old distance is exact; then `q → z` is either
//! a seeded improvement, an unchanged or more expensive arc into `A` (a candidate of `z`), or an
//! unchanged arc into a vertex outside `A`, whose old label already satisfied the triangle
//! inequality. Each case contradicts the assumption; and no label ever drops below the true
//! distance because every write is the cost of an existing path.
//!
//! In both modes the last write of a label happens after the last write of its predecessor,
//! and untouched labels keep untouched predecessors, so predecessor chains stay acyclic even
//! with zero-weight cycles. Worst-case work is a full Dijkstra (the affected region can be the
//! whole graph). An update that writes many labels copies its working labels into a dense array
//! once and settles the rest in the fresh build's own loop, so it does the build's work per
//! relaxation but only for the vertices that change; the result re-shares every unchanged label
//! block with the previous index and is identical either way.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::algo::{ByName, ByRank, Dist, Heap, Label, TieOrder, Work, dijkstra_dense, settle};
use crate::cancel::Ticker;
use crate::diff::{ValueChange, changed_values, compose};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Neighbors, SharingReport, Snapshot};
use crate::order::{IdOrder, end_ids};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::slots::{All, PerNode, with_slots};
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, VersionMeta, descendant_path};

/// One changed distance reported by [`ShortestPaths::diff`]: `(node, old, new)`, where `None`
/// means unreachable.
pub type DistanceChange = ValueChange<Option<u128>>;

/// How an index version was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdateMode {
    /// Built from scratch by an explicit build call.
    Build,
    /// Derived from an ancestor index by applying only the changes.
    Incremental,
    /// Rebuilt from scratch because the changes were not eligible for an incremental update.
    Rebuild,
}

impl UpdateMode {
    /// `"build"`, `"incremental"` or `"rebuild"`.
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateMode::Build => "build",
            UpdateMode::Incremental => "incremental",
            UpdateMode::Rebuild => "rebuild",
        }
    }
}

impl fmt::Display for UpdateMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which changes an index repairs incrementally when it moves to a descendant version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UpdatePolicy {
    /// Insertions, node additions and non-increasing weights are incremental; any removal or
    /// weight increase on the way rebuilds with a recorded reason. This is the 0.1 contract.
    #[default]
    Conservative,
    /// Removals and weight increases are repaired incrementally too (see the module
    /// documentation); very large affected regions still rebuild with a recorded reason.
    Dynamic,
}

impl UpdatePolicy {
    /// `"conservative"` or `"dynamic"`.
    pub fn as_str(self) -> &'static str {
        match self {
            UpdatePolicy::Conservative => "conservative",
            UpdatePolicy::Dynamic => "dynamic",
        }
    }
}

impl fmt::Display for UpdatePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Orientation of a shortest-path index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Distances *from* the root along arc direction (classic single-source shortest paths).
    #[default]
    Forward,
    /// Distances *to* the root along arc direction (single-target shortest paths). Identical to
    /// `Forward` on undirected graphs.
    Reverse,
}

impl Direction {
    /// `"forward"` or `"reverse"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Forward => "forward",
            Direction::Reverse => "reverse",
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Options of a [`ShortestPaths`] index. Every index derived with
/// [`ShortestPaths::at`] inherits them.
///
/// ```
/// use chronograph_core::{Direction, SsspOptions, UpdatePolicy};
///
/// let opts = SsspOptions::new()
///     .with_policy(UpdatePolicy::Dynamic)
///     .with_direction(Direction::Reverse);
/// assert_eq!((opts.policy, opts.direction), (UpdatePolicy::Dynamic, Direction::Reverse));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SsspOptions {
    /// Which changes are repaired incrementally.
    pub policy: UpdatePolicy,
    /// Distances from or to the root.
    pub direction: Direction,
}

impl SsspOptions {
    /// Default options: conservative policy, forward direction.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with `policy`.
    pub fn with_policy(mut self, policy: UpdatePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Returns these options with `direction`.
    pub fn with_direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }
}

/// Counters describing how one [`ShortestPaths`] version was produced. All counters refer to
/// that single operation (they are not cumulative across a chain).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SsspStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (inserted, deleted or reweighted).
    pub changed_edges: u64,
    /// Adjacency entries examined: relaxations of settled vertices, plus the affected-region
    /// and re-seeding scans of a dynamic repair.
    pub scanned_edges: u64,
    /// Label writes with a finite distance (strict improvements and re-seeded labels).
    pub successful_relaxations: u64,
    /// Distinct nodes whose label was written or invalidated.
    pub changed_labels: u64,
    /// Changed arcs checked as improvement seeds (incremental only).
    pub seed_checks: u64,
    /// Priority-queue insertions.
    pub heap_pushes: u64,
    /// Priority-queue removals (including stale entries).
    pub heap_pops: u64,
    /// Label-trie allocations during a sparse update (including blocks later pruned or
    /// re-shared), or in the result of a densified update. Includes new roots of a taller
    /// trie. Zero for builds and rebuilds.
    pub copied_blocks: u64,
    /// Labels invalidated because their tree path used a removed or more expensive arc
    /// (dynamic policy only).
    pub invalidated_labels: u64,
    /// Whether the update made so many label writes that it continued on a dense working array,
    /// settled by the fresh build's Dijkstra loop. Results are identical either way; unchanged
    /// label blocks are still shared.
    pub densified: bool,
}

impl SsspStats {
    fn new(mode: UpdateMode) -> Self {
        SsspStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            successful_relaxations: 0,
            changed_labels: 0,
            seed_checks: 0,
            heap_pushes: 0,
            heap_pops: 0,
            copied_blocks: 0,
            invalidated_labels: 0,
            densified: false,
        }
    }

    fn absorb(&mut self, w: &Work) {
        self.scanned_edges += w.scanned_edges;
        self.successful_relaxations += w.successful_relaxations;
        self.heap_pushes += w.heap_pushes;
        self.heap_pops += w.heap_pops;
    }
}

struct PathsInner {
    snapshot: Snapshot,
    source: Handle,
    options: SsspOptions,
    labels: PVec<Label>,
    stats: Arc<SsspStats>,
}

/// Immutable single-source (or, with [`Direction::Reverse`], single-target) shortest-path index
/// for one version. Cloning is `O(1)`.
#[derive(Clone)]
pub struct ShortestPaths {
    inner: Arc<PathsInner>,
}

impl fmt::Debug for ShortestPaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShortestPaths")
            .field("source", &self.source())
            .field("version_id", &self.version_id())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.options.policy)
            .field("direction", &self.inner.options.direction)
            .finish()
    }
}

/// Classification of the commits between two versions for insertion-only algorithms.
pub(crate) struct PathChanges {
    /// Changed edge keys with their final weight (insertions and non-increasing reweights),
    /// sorted by key; empty when `reason` is set.
    pub(crate) arcs: BTreeMap<(Handle, Handle), u64>,
    /// Nodes added on the path (in path order, deduplicated).
    pub(crate) added_nodes: Vec<Handle>,
    /// Distinct changed logical edges of any kind.
    pub(crate) changed_edges: u64,
    /// First unsupported change, if any (see [`first_loss`]).
    pub(crate) reason: Option<String>,
}

/// The change that a conservative update cannot follow in the commit `meta` on the way to `target`,
/// as a rebuild reason: the removed node with the smallest ID, or else the smallest edge that was
/// removed or whose weight changed in a way that `worse` holds for, `change` being its name.
pub(crate) fn first_loss(
    meta: &VersionMeta,
    target: &Snapshot,
    worse: impl Fn(u64, u64) -> bool,
    [what, change]: [&str; 2],
) -> Option<String> {
    let (names, directed) = (target.names(), target.is_directed());
    let removed = meta.delta.nodes.iter().filter(|c| c.before && !c.after);
    if let Some(node) = removed.map(|c| names.get(c.node)).min() {
        return Some(format!("node {node:?} removed in version {}", meta.id()));
    }
    let lost = meta.delta.edges.iter().filter_map(|c| {
        let before = c.before?;
        if c.after.is_some_and(|after| !worse(before, after)) {
            return None;
        }
        Some((end_ids(&names, directed, (c.u, c.v)), before, c.after))
    });
    lost.min().map(|((u, v), before, after)| match after {
        None => format!("edge ({u:?}, {v:?}) removed in version {}", meta.id()),
        Some(after) => format!(
            "{what} of edge ({u:?}, {v:?}) {change} from {before} to {after} in version {}",
            meta.id()
        ),
    })
}

/// Scans the path once. `weights_matter = false` treats reweights as irrelevant (connectivity).
pub(crate) fn classify(
    path: &[&VersionMeta],
    target: &Snapshot,
    weights_matter: bool,
) -> PathChanges {
    let mut arcs = BTreeMap::new();
    let mut all = HashSet::new();
    let mut added_nodes = Vec::new();
    let mut seen_nodes = HashSet::new();
    let mut reason: Option<String> = None;
    for meta in path {
        if reason.is_none() {
            let heavier = |before, after| weights_matter && after > before;
            reason = first_loss(meta, target, heavier, ["weight", "increased"]);
        }
        for c in meta.delta.nodes.iter() {
            if !c.before && c.after && seen_nodes.insert(c.node) {
                added_nodes.push(c.node);
            }
        }
        for c in meta.delta.edges.iter() {
            all.insert((c.u, c.v));
            if let Some(after) = c.after
                && (c.before.is_none() || weights_matter)
            {
                arcs.insert((c.u, c.v), after);
            }
        }
    }
    if reason.is_some() {
        arcs.clear();
    }
    PathChanges {
        arcs,
        added_nodes,
        changed_edges: all.len() as u64,
        reason,
    }
}

/// Adjacency of one version seen in an index's orientation.
#[derive(Clone, Copy)]
struct View<'a> {
    state: &'a GraphState,
    directed: bool,
    reverse: bool,
}

impl<'a> View<'a> {
    fn new(snapshot: &'a Snapshot, direction: Direction) -> Self {
        View {
            state: snapshot.state(),
            directed: snapshot.is_directed(),
            reverse: direction == Direction::Reverse,
        }
    }

    /// Arcs leaving `x` in the index orientation.
    fn out(&self, x: Handle) -> Neighbors<'a> {
        if self.directed && self.reverse {
            self.state.inc(x)
        } else {
            self.state.out(x)
        }
    }

    /// Arcs entering `x` in the index orientation (undirected graphs keep one bucket).
    fn inc(&self, x: Handle) -> Neighbors<'a> {
        if self.directed && !self.reverse {
            self.state.inc(x)
        } else {
            self.state.out(x)
        }
    }

    /// Whether [`View::out`] follows the stored incoming adjacency (the `incoming` flag of the
    /// build's Dijkstra loop).
    fn incoming(&self) -> bool {
        self.directed && self.reverse
    }

    /// The arcs `(tail, head)` of stored edge key `(u, v)` in the index orientation.
    fn orient(&self, u: Handle, v: Handle) -> impl Iterator<Item = (Handle, Handle)> + use<> {
        let (first, second) = if !self.directed && u != v {
            ((u, v), Some((v, u)))
        } else if self.directed && self.reverse {
            ((v, u), None)
        } else {
            ((u, v), None)
        };
        std::iter::once(first).chain(second)
    }
}

/// An update moves to a dense working array after `max(DENSE_MIN, bound / DENSE_DIVISOR)` label
/// writes, repeated writes of a label included: every path-copied write costs more than a dense
/// one, while the conversion to the array and back costs `O(bound)` once. Mid-sized updates stay
/// path-copied, near-global ones convert early.
const DENSE_MIN: usize = 256;
const DENSE_DIVISOR: usize = 16;

fn dense_threshold(bound: usize) -> usize {
    DENSE_MIN.max(bound / DENSE_DIVISOR)
}

impl ShortestPaths {
    /// Runs a full Dijkstra from `source` on `snapshot` (mode `Build`) with default options
    /// (conservative policy, forward direction).
    pub fn build(snapshot: &Snapshot, source: &str) -> Result<Self> {
        Self::build_with(snapshot, source, SsspOptions::default())
    }

    /// Runs a full Dijkstra from (or, with [`Direction::Reverse`], towards) `root` on
    /// `snapshot` (mode `Build`).
    pub fn build_with(snapshot: &Snapshot, root: &str, options: SsspOptions) -> Result<Self> {
        let s = snapshot.resolve(root)?;
        Self::full(snapshot, s, options, SsspStats::new(UpdateMode::Build))
    }

    fn full(
        snapshot: &Snapshot,
        source: Handle,
        options: SsspOptions,
        mut stats: SsspStats,
    ) -> Result<Self> {
        let mut work = Work::default();
        let reverse = options.direction == Direction::Reverse;
        let labels = with_slots!(snapshot.state(), slots => {
            dijkstra_dense(slots, snapshot, source, None, true, reverse, &mut work)?.into_trie()
        });
        stats.absorb(&work);
        stats.changed_labels = labels.len() as u64;
        Ok(ShortestPaths {
            inner: Arc::new(PathsInner {
                snapshot: snapshot.clone(),
                source,
                options,
                labels,
                stats: Arc::new(stats),
            }),
        })
    }

    fn rebuild(&self, target: &Snapshot, mut stats: SsspStats, reason: String) -> Result<Self> {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        Self::full(target, self.inner.source, self.inner.options, stats)
    }

    /// Options this index was built with (inherited by [`ShortestPaths::at`]).
    pub fn options(&self) -> SsspOptions {
        self.inner.options
    }

    /// Update policy (see [`UpdatePolicy`]).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.options.policy
    }

    /// Orientation (see [`Direction`]).
    pub fn direction(&self) -> Direction {
        self.inner.options.direction
    }

    /// The same index (same labels, version and stats) with another update policy for future
    /// [`ShortestPaths::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        ShortestPaths {
            inner: Arc::new(PathsInner {
                snapshot: inner.snapshot.clone(),
                source: inner.source,
                options: inner.options.with_policy(policy),
                labels: inner.labels.clone(),
                stats: inner.stats.clone(),
            }),
        }
    }

    /// Index for `target`, which must be this version or a descendant in the same lineage.
    ///
    /// Returns `self` (cheap clone) for the same version, otherwise an incremental update or a
    /// rebuild as described by the index's [`UpdatePolicy`]. Errors leave `self` untouched:
    /// `UnrelatedLineage`, `NotDescendant` (ancestors, siblings) and `SourceMissing` (the root
    /// was removed in `target`).
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        self.at_with_threshold(target, dense_threshold(target.state().bound))
    }

    /// [`ShortestPaths::at`] with an explicit dense-switch threshold in label writes (tests force
    /// both representations and switches in the middle of an update; results must be
    /// identical).
    pub(crate) fn at_with_threshold(&self, target: &Snapshot, dense_at: usize) -> Result<Self> {
        let me = &self.inner.snapshot;
        if !me.same_lineage(target) {
            return Err(Error::UnrelatedLineage);
        }
        if me.same_version(target) {
            return Ok(self.clone());
        }
        let path =
            descendant_path(me.meta(), target.meta()).ok_or_else(|| Error::NotDescendant {
                from: me.version_id().to_string(),
                to: target.version_id().to_string(),
            })?;
        if !target.state().contains(self.inner.source) {
            return Err(Error::SourceMissing(self.source().to_string()));
        }
        let mut stats = SsspStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let view = View::new(target, self.direction());
        match self.policy() {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, true);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return self.rebuild(target, stats, reason);
                }
                let seeds: Vec<(Handle, Handle, u64)> = changes
                    .arcs
                    .iter()
                    .flat_map(|(&(u, v), &w)| view.orient(u, v).map(move |(a, b)| (a, b, w)))
                    .collect();
                self.update(target, &[], &seeds, stats, dense_at)
            }
            UpdatePolicy::Dynamic => {
                let (_, edges) = compose(&path);
                stats.changed_edges = edges.len() as u64;
                let mut raised = Vec::new();
                let mut seeds = Vec::new();
                for ((u, v), (before, after)) in edges {
                    match (before, after) {
                        (Some(b), Some(a)) if a == b => {}
                        (Some(b), Some(a)) if a > b => raised.extend(view.orient(u, v)),
                        (Some(_), None) => raised.extend(view.orient(u, v)),
                        (_, Some(a)) => seeds.extend(view.orient(u, v).map(|(x, y)| (x, y, a))),
                        (None, None) => {}
                    }
                }
                IdOrder::new(target, raised.len()).sort_arcs(&mut raised);
                let limit = self.inner.labels.len() / 2;
                #[cfg(test)]
                let limit = crate::order::EXACT.get().map_or(limit, |n| n as usize);
                match self.affected_region(&raised, limit, &mut stats) {
                    Some(region) => self.update(target, &region, &seeds, stats, dense_at),
                    None => {
                        let reason = format!(
                            "more than half of the {} reachable labels depend on removed or more \
                             expensive arcs",
                            self.inner.labels.len()
                        );
                        self.rebuild(target, stats, reason)
                    }
                }
            }
        }
    }

    /// Labels whose tree path uses one of the `raised` arcs (tail, head in index orientation):
    /// the heads whose tree arc is raised, and their subtrees in the shortest-path tree of this
    /// index's version. `None` once the region exceeds `limit` labels.
    fn affected_region(
        &self,
        raised: &[(Handle, Handle)],
        limit: usize,
        stats: &mut SsspStats,
    ) -> Option<Vec<Handle>> {
        let ticker = Ticker::new();
        let labels = &self.inner.labels;
        let old = View::new(&self.inner.snapshot, self.direction());
        let is_child =
            |tail: Handle, head: Handle| labels.get(head as usize).is_some_and(|l| l.pred == tail);
        let mut seen = HashSet::new();
        // Found nodes in the order in which they are read, a queue whose head is `next`.
        let mut region = Vec::new();
        let mut next = 0;
        for &(tail, head) in raised {
            if is_child(tail, head) && seen.insert(head) {
                region.push(head);
            }
        }
        while let Some(&y) = region.get(next) {
            ticker.tick();
            if region.len() > limit {
                return None;
            }
            next += 1;
            let out = old.out(y);
            stats.scanned_edges += out.len() as u64;
            for adj in out {
                if is_child(y, adj.node) && seen.insert(adj.node) {
                    region.push(adj.node);
                }
            }
        }
        Some(region)
    }

    /// Repairs labels for `target`: invalidates `affected`, re-seeds it from incoming arcs,
    /// relaxes the improvement `seeds` and settles everything with Dijkstra. Ties use the
    /// lineage's rank table only when it already covers `target`: how many labels will tie is not
    /// known here, and computing one costs `O(n log n)`. Both tie orders, both distance widths and
    /// both label representations produce identical labels.
    fn update(
        &self,
        target: &Snapshot,
        affected: &[Handle],
        seeds: &[(Handle, Handle, u64)],
        stats: SsspStats,
        dense_at: usize,
    ) -> Result<Self> {
        let narrow = target.state().distances_fit_u64();
        match target.tie_ranks(false) {
            Some(ranks) => {
                let tie = ByRank(&ranks);
                if narrow {
                    self.update_with::<u64, _>(target, affected, seeds, stats, &tie, dense_at)
                } else {
                    self.update_with::<u128, _>(target, affected, seeds, stats, &tie, dense_at)
                }
            }
            None => {
                let names = target.names();
                let tie = ByName(&names);
                if narrow {
                    self.update_with::<u64, _>(target, affected, seeds, stats, &tie, dense_at)
                } else {
                    self.update_with::<u128, _>(target, affected, seeds, stats, &tie, dense_at)
                }
            }
        }
    }

    fn update_with<D: Dist, T: TieOrder>(
        &self,
        target: &Snapshot,
        affected: &[Handle],
        seeds: &[(Handle, Handle, u64)],
        mut stats: SsspStats,
        tie: &T,
        dense_at: usize,
    ) -> Result<Self> {
        let ticker = Ticker::new();
        let view = View::new(target, self.direction());
        let bound = view.state.bound;
        let mut cx = Relax::<D, T> {
            labels: Labels::new(self.inner.labels.clone(), bound, dense_at),
            heap: BinaryHeap::new(),
            tie,
            work: Work::default(),
        };
        // 1. Invalidate the affected region.
        if affected.len() >= dense_at {
            cx.labels.densify();
        }
        for &x in affected {
            cx.labels.put(x, Label::vacant());
        }
        stats.invalidated_labels = affected.len() as u64;
        // 2. Re-seed it from incoming arcs whose tails kept their labels. Every affected label
        //    is vacant now, so a present tail label is never one of them.
        let mut restart = Vec::new();
        for &x in affected {
            ticker.tick();
            let inc = view.inc(x);
            cx.work.scanned_edges += inc.len() as u64;
            let mut best: Option<(D, Handle)> = None;
            for adj in inc {
                if let Some(l) = cx.labels.get(adj.node) {
                    let d = D::narrow(l.dist())
                        .plus(adj.weight())
                        .ok_or(Error::Overflow("distance"))?;
                    if best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, adj.node));
                    }
                }
            }
            if let Some(b) = best {
                restart.push((x, b));
            }
        }
        for (x, (d, from)) in restart {
            cx.write(x, d, from)?;
        }
        // 3. Seed improvements from changed arcs in ID order of (tail, head): seeds of equal cost
        //    race for a label (only strict improvements write), so their order must not follow
        //    handles, which reflect the order in which the lineage first saw each ID.
        let mut ordered: Vec<&(Handle, Handle, u64)> = seeds.iter().collect();
        ordered.sort_unstable_by(|x, y| {
            (tie.key(x.0), tie.key(x.1)).cmp(&(tie.key(y.0), tie.key(y.1)))
        });
        for &&(a, b, w) in &ordered {
            ticker.tick();
            stats.seed_checks += 1;
            if let Some(l) = cx.labels.get(a) {
                cx.relax(a, D::narrow(l.dist()), b, w)?;
            }
        }
        // 4. Settle with path copying while the update is small. Once it has switched to the
        //    dense array, finish in the fresh build's loop: the same relaxations in the same pop
        //    order, so the labels do not depend on when the switch happened.
        while cx.labels.dense.is_none() {
            let Some(Reverse((d, _, x))) = cx.heap.pop() else {
                break;
            };
            ticker.tick();
            cx.work.heap_pops += 1;
            if cx.labels.get(x).map(|l| l.dist()) != Some(d.wide()) {
                continue;
            }
            let out = view.out(x);
            cx.work.scanned_edges += out.len() as u64;
            for adj in out {
                cx.relax(x, d, adj.node, adj.weight())?;
            }
        }
        if let Some(dense) = cx.labels.dense.as_mut() {
            settle(
                view.state,
                view.incoming(),
                tie,
                &mut PerNode {
                    slots: All(view.state.bound),
                    values: &mut dense[..],
                },
                &mut cx.heap,
                None,
                &mut cx.work,
            )?;
        }
        stats.absorb(&cx.work);
        let done = cx.labels.finish(affected);
        stats.changed_labels = done.changed;
        stats.copied_blocks = done.copied;
        stats.densified = done.densified;
        Ok(ShortestPaths {
            inner: Arc::new(PathsInner {
                snapshot: target.clone(),
                source: self.inner.source,
                options: self.inner.options,
                labels: done.labels,
                stats: Arc::new(stats),
            }),
        })
    }

    /// Root node ID: the source, or with [`Direction::Reverse`] the target of every path.
    pub fn source(&self) -> Arc<str> {
        self.inner.snapshot.names().arc(self.inner.source)
    }

    /// Version this index describes.
    pub fn version_id(&self) -> VersionId {
        self.inner.snapshot.version_id()
    }

    /// Snapshot this index describes.
    pub fn snapshot(&self) -> &Snapshot {
        &self.inner.snapshot
    }

    /// How this index was produced.
    pub fn mode(&self) -> UpdateMode {
        self.inner.stats.mode
    }

    /// Work counters of the operation that produced this index.
    pub fn stats(&self) -> &SsspStats {
        &self.inner.stats
    }

    /// Exact distance from (or, reversed, to) the root, `None` if unreachable;
    /// `NodeNotFound` if `node` is not in this version.
    pub fn distance_to(&self, node: &str) -> Result<Option<u128>> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.inner.labels.get(h as usize).map(Label::dist))
    }

    /// One minimum-cost path in travel order, `None` if unreachable: `[root, ..., node]`, or
    /// with [`Direction::Reverse`] `[node, ..., root]`. `O(path length · log n)`.
    pub fn path_to(&self, node: &str) -> Result<Option<Vec<Arc<str>>>> {
        let h = self.inner.snapshot.resolve(node)?;
        let Some(mut label) = self.inner.labels.get(h as usize).copied() else {
            return Ok(None);
        };
        let names = self.inner.snapshot.names();
        let mut path = vec![h];
        let limit = self.inner.labels.len();
        while label.pred != NO_HANDLE {
            path.push(label.pred);
            if path.len() > limit {
                unreachable!("predecessor cycle");
            }
            label = *self
                .inner
                .labels
                .get(label.pred as usize)
                .expect("predecessor is reachable");
        }
        if self.direction() == Direction::Forward {
            path.reverse();
        }
        Ok(Some(path.into_iter().map(|x| names.arc(x)).collect()))
    }

    /// Number of nodes with a finite distance (the root included). `O(1)`.
    pub fn reachable_count(&self) -> usize {
        self.inner.labels.len()
    }

    /// Every finite distance `(node, distance)`, sorted by node ID. `O(r log r)` for `r`
    /// reachable nodes.
    pub fn distances(&self) -> Vec<(Arc<str>, u128)> {
        let names = self.inner.snapshot.names();
        let mut out: Vec<(Arc<str>, u128)> = self
            .inner
            .labels
            .iter()
            .map(|(h, l)| (names.arc(h as Handle), l.dist()))
            .collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The shortest-path tree as `(node, predecessor)` pairs for every reachable node except the
    /// root, sorted by node ID. The predecessor is the previous node on the witness path (with
    /// [`Direction::Reverse`]: the next hop towards the root).
    pub fn tree(&self) -> Vec<(Arc<str>, Arc<str>)> {
        let names = self.inner.snapshot.names();
        let mut out: Vec<(Arc<str>, Arc<str>)> = self
            .inner
            .labels
            .iter()
            .filter(|(_, l)| l.pred != NO_HANDLE)
            .map(|(h, l)| (names.arc(h as Handle), names.arc(l.pred)))
            .collect();
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Changed distances `(node, old, new)` from `self` to `other` for nodes present in both
    /// versions, sorted by ID (`None` = unreachable). Both indexes must share lineage, root and
    /// direction; any two versions of the lineage are accepted (including siblings).
    /// Witness-only changes are ignored. Cost is proportional to the label-trie regions the two
    /// indexes do not share (a full scan when one was rebuilt).
    pub fn diff(&self, other: &ShortestPaths) -> Result<Vec<DistanceChange>> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.source != b.source {
            return Err(Error::SourceMismatch {
                left: self.source().to_string(),
                right: other.source().to_string(),
            });
        }
        if a.options.direction != b.options.direction {
            return Err(Error::DirectionMismatch);
        }
        changed_values((&a.snapshot, &a.labels), (&b.snapshot, &b.labels), |l| {
            l.map(Label::dist)
        })
    }

    /// Diagnostic: label-trie sharing with another index of the same lineage.
    pub fn label_sharing(&self, other: &ShortestPaths) -> SharingReport {
        let (leaves, shared_leaves) = self.inner.labels.leaf_sharing(&other.inner.labels);
        SharingReport {
            leaves,
            shared_leaves,
            buckets: 0,
            shared_buckets: 0,
            trie_nodes: self.inner.labels.node_count(),
        }
    }
}

/// Builds a shortest-path index with default options (alias of [`ShortestPaths::build`]).
pub fn sssp(snapshot: &Snapshot, source: &str) -> Result<ShortestPaths> {
    ShortestPaths::build(snapshot, source)
}

/// Working labels of one update: the previous labels, path-copied, until the update has made
/// `dense_at` label writes; then a dense array that the build's Dijkstra loop settles directly.
/// Both produce identical labels, and either way the result shares every unchanged label block
/// with the previous labels.
struct Labels {
    /// The previous index's labels (never modified).
    base: PVec<Label>,
    trie: PVec<Label>,
    dense: Option<Vec<Label>>,
    /// Distinct labels written while path copying.
    touched: HashSet<Handle>,
    /// Label writes while path copying (repeated writes of a label included).
    writes: usize,
    copies: CopyStats,
    bound: usize,
    dense_at: usize,
}

struct Finished {
    labels: PVec<Label>,
    changed: u64,
    copied: u64,
    densified: bool,
}

impl Labels {
    fn new(base: PVec<Label>, bound: usize, dense_at: usize) -> Self {
        Labels {
            trie: base.clone(),
            base,
            dense: None,
            touched: HashSet::new(),
            writes: 0,
            copies: CopyStats::default(),
            bound,
            dense_at,
        }
    }

    #[inline]
    fn get(&self, h: Handle) -> Option<Label> {
        match &self.dense {
            Some(d) => d.get(h as usize).copied().filter(|l| !l.is_vacant()),
            None => self.trie.get(h as usize).copied(),
        }
    }

    /// Writes (or with a vacant label, invalidates) `h`.
    #[inline]
    fn put(&mut self, h: Handle, label: Label) {
        match &mut self.dense {
            Some(d) => d[h as usize] = label,
            None => {
                self.trie.set(h as usize, label, &mut self.copies);
                self.touched.insert(h);
                self.writes += 1;
                if self.writes >= self.dense_at {
                    self.densify();
                }
            }
        }
    }

    /// Continues on a dense array. The path-copied trie is dropped: the result is rebuilt from
    /// the array against `base`.
    fn densify(&mut self) {
        if self.dense.is_some() {
            return;
        }
        self.dense = Some(self.trie.to_dense(self.bound));
        self.trie = self.base.clone();
        self.touched = HashSet::new();
    }

    /// The new labels. `affected` are the labels the update invalidated. Every other written
    /// label strictly improved, so on the dense path the labels that differ from `base` plus the
    /// invalidated labels restored unchanged are exactly the distinct labels written.
    fn finish(mut self, affected: &[Handle]) -> Finished {
        match self.dense {
            None => {
                if !affected.is_empty() {
                    self.trie.reshare_restored(&self.base);
                }
                Finished {
                    labels: self.trie,
                    changed: self.touched.len() as u64,
                    copied: self.copies.copied + self.copies.created,
                    densified: false,
                }
            }
            Some(dense) => {
                let mut copies = CopyStats::default();
                let (labels, differing) = PVec::from_dense_sharing(&dense, &self.base, &mut copies);
                let restored = affected
                    .iter()
                    .filter(|&&x| self.base.get(x as usize) == Some(&dense[x as usize]))
                    .count() as u64;
                Finished {
                    labels,
                    changed: differing + restored,
                    copied: copies.copied + copies.created,
                    densified: true,
                }
            }
        }
    }
}

/// Mutable state of one incremental propagation.
struct Relax<'t, D: Dist, T: TieOrder> {
    labels: Labels,
    heap: Heap<D, T::Key>,
    tie: &'t T,
    work: Work,
}

impl<D: Dist, T: TieOrder> Relax<'_, D, T> {
    /// Relaxes `from → to` with tail distance `d`; strict improvements only.
    #[inline]
    fn relax(&mut self, from: Handle, d: D, to: Handle, w: u64) -> Result<()> {
        let nd = d.plus(w).ok_or(Error::Overflow("distance"))?;
        if self.labels.get(to).is_none_or(|l| nd.wide() < l.dist()) {
            self.write(to, nd, from)?;
        }
        Ok(())
    }

    #[inline]
    fn write(&mut self, to: Handle, d: D, from: Handle) -> Result<()> {
        self.labels.put(to, Label::new(d.wide(), from)?);
        self.heap.push(Reverse((d, self.tie.key(to), to)));
        self.work.successful_relaxations += 1;
        self.work.heap_pushes += 1;
        Ok(())
    }
}
