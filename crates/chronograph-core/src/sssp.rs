//! Persistent single-source shortest paths with incremental advancement.
//!
//! A [`ShortestPaths`] index stores, for one source and one version, a persistent trie of
//! labels `(distance, predecessor)` (see [`crate::pvec`]). [`ShortestPaths::at`] moves the
//! index to a descendant version:
//!
//! * If every commit on the path only adds nodes, inserts edges or keeps/decreases weights,
//!   the update is **incremental**: the parent's labels are shared, changed arcs seed a
//!   priority queue on strict improvement, and improvements propagate by relaxing every
//!   outgoing arc of each settled vertex in the target version.
//! * Any node removal, edge deletion or weight increase on any traversed commit triggers a
//!   full **rebuild** on the target version with a recorded reason. Results are never stale.
//!
//! Correctness argument (incremental case): old distances remain upper bounds because every
//! old path still exists with no larger cost. A strictly shorter path must use at least one
//! changed arc. Consider the first vertex on such a path whose label is too large: its
//! predecessor on the path is either unchanged (then the arc into it is a changed arc and was
//! seeded) or was improved, popped with its final distance and had all outgoing arcs relaxed.
//! Either way the label is corrected; induction over pop order (nonnegative weights) completes
//! the argument. Unchanged labels keep their predecessor; every improved vertex's predecessor
//! was settled before it, so predecessor chains stay acyclic even with zero-weight cycles.
//! Worst-case work is a full Dijkstra (the affected region can be the whole graph).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::algo::{ByName, ByRank, Dist, Heap, Label, TieOrder, Work, dijkstra_dense};
use crate::error::{Error, Result};
use crate::graph::{SharingReport, Snapshot};
use crate::pvec::{CopyStats, PVec};
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, VersionMeta, descendant_path};

/// One changed distance reported by [`ShortestPaths::diff`]: `(node, old, new)`, where `None`
/// means unreachable.
pub type DistanceChange = (Arc<str>, Option<u128>, Option<u128>);

/// How an index version was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdateMode {
    /// Built from scratch by an explicit build call.
    Build,
    /// Derived from an ancestor index by applying only the changes.
    Incremental,
    /// Rebuilt from scratch because a traversed commit contained an unsupported change.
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

/// Counters describing how one [`ShortestPaths`] version was produced. All counters refer to
/// that single operation (they are not cumulative across a chain).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SsspStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (inserted, deleted or reweighted).
    pub changed_edges: u64,
    /// Adjacency entries examined while relaxing settled vertices.
    pub scanned_edges: u64,
    /// Strict label improvements (each one wrote a distance and predecessor).
    pub successful_relaxations: u64,
    /// Distinct nodes whose label was written.
    pub changed_labels: u64,
    /// Changed arcs checked as seeds (incremental only).
    pub seed_checks: u64,
    /// Priority-queue insertions.
    pub heap_pushes: u64,
    /// Priority-queue removals (including stale entries).
    pub heap_pops: u64,
    /// Shared label-trie nodes copied by path copying (incremental only).
    pub copied_blocks: u64,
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
    labels: PVec<Label>,
    stats: SsspStats,
}

/// Immutable single-source shortest-path index for one version. Cloning is `O(1)`.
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
    /// First unsupported change, if any.
    pub(crate) reason: Option<String>,
}

/// Scans the path once. `weights_matter = false` treats reweights as irrelevant (connectivity).
pub(crate) fn classify(
    path: &[&VersionMeta],
    target: &Snapshot,
    weights_matter: bool,
) -> PathChanges {
    let names = target.names();
    let mut arcs = BTreeMap::new();
    let mut all = HashSet::new();
    let mut added_nodes = Vec::new();
    let mut seen_nodes = HashSet::new();
    let mut reason: Option<String> = None;
    for meta in path {
        for c in meta.delta.nodes.iter() {
            if c.before && !c.after {
                reason.get_or_insert_with(|| {
                    format!(
                        "node {:?} removed in version {}",
                        names.get(c.node),
                        meta.id()
                    )
                });
            } else if !c.before && c.after && seen_nodes.insert(c.node) {
                added_nodes.push(c.node);
            }
        }
        for c in meta.delta.edges.iter() {
            all.insert((c.u, c.v));
            match (c.before, c.after) {
                (Some(_), None) => {
                    reason.get_or_insert_with(|| {
                        format!(
                            "edge ({:?}, {:?}) removed in version {}",
                            names.get(c.u),
                            names.get(c.v),
                            meta.id()
                        )
                    });
                }
                (Some(b), Some(a)) if a > b => {
                    if weights_matter {
                        reason.get_or_insert_with(|| {
                            format!(
                                "weight of edge ({:?}, {:?}) increased from {b} to {a} in version {}",
                                names.get(c.u),
                                names.get(c.v),
                                meta.id()
                            )
                        });
                    }
                }
                (Some(_), Some(a)) => {
                    if weights_matter {
                        arcs.insert((c.u, c.v), a);
                    }
                }
                (None, Some(a)) => {
                    arcs.insert((c.u, c.v), a);
                }
                (None, None) => {}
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

impl ShortestPaths {
    /// Runs a full Dijkstra from `source` on `snapshot` (mode `Build`).
    pub fn build(snapshot: &Snapshot, source: &str) -> Result<Self> {
        let s = snapshot.resolve(source)?;
        Self::full(snapshot, s, SsspStats::new(UpdateMode::Build))
    }

    fn full(snapshot: &Snapshot, source: Handle, mut stats: SsspStats) -> Result<Self> {
        let mut work = Work::default();
        let dense = dijkstra_dense(snapshot, source, None, true, &mut work)?;
        stats.absorb(&work);
        let labels = PVec::from_dense(&dense);
        stats.changed_labels = labels.len() as u64;
        Ok(ShortestPaths {
            inner: Arc::new(PathsInner {
                snapshot: snapshot.clone(),
                source,
                labels,
                stats,
            }),
        })
    }

    /// Index for `target`, which must be this version or a descendant in the same lineage.
    ///
    /// Returns `self` (cheap clone) for the same version, an incremental update when every
    /// traversed commit is insertion/decrease-only, and a full rebuild otherwise. Errors leave
    /// `self` untouched: `UnrelatedLineage`, `NotDescendant` (ancestors, siblings) and
    /// `SourceMissing` (the source was removed in `target`).
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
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
        let changes = classify(&path, target, true);
        if let Some(reason) = changes.reason {
            let mut stats = SsspStats::new(UpdateMode::Rebuild);
            stats.reason = Some(reason);
            stats.version_steps = path.len() as u64;
            stats.changed_edges = changes.changed_edges;
            return Self::full(target, self.inner.source, stats);
        }
        let mut stats = SsspStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        stats.changed_edges = changes.changed_edges;
        self.advance(target, &changes.arcs, stats)
    }

    /// Incremental propagation. Ties use the lineage's rank table only when it already covers
    /// `target`; computing one (`O(n log n)`) is never part of an incremental update. Both tie
    /// orders and both distance widths produce identical labels.
    fn advance(
        &self,
        target: &Snapshot,
        arcs: &BTreeMap<(Handle, Handle), u64>,
        stats: SsspStats,
    ) -> Result<Self> {
        let narrow = target.state().distances_fit_u64();
        match target.tie_ranks(false) {
            Some(ranks) => {
                let tie = ByRank(&ranks);
                if narrow {
                    self.advance_with::<u64, _>(target, arcs, stats, &tie)
                } else {
                    self.advance_with::<u128, _>(target, arcs, stats, &tie)
                }
            }
            None => {
                let names = target.names();
                let tie = ByName(&names);
                if narrow {
                    self.advance_with::<u64, _>(target, arcs, stats, &tie)
                } else {
                    self.advance_with::<u128, _>(target, arcs, stats, &tie)
                }
            }
        }
    }

    fn advance_with<D: Dist, T: TieOrder>(
        &self,
        target: &Snapshot,
        arcs: &BTreeMap<(Handle, Handle), u64>,
        mut stats: SsspStats,
        tie: &T,
    ) -> Result<Self> {
        let state = target.state();
        let directed = target.is_directed();
        let mut cx = Relax::<D, T> {
            labels: self.inner.labels.clone(),
            heap: BinaryHeap::new(),
            tie,
            copies: CopyStats::default(),
            touched: HashSet::new(),
            work: Work::default(),
        };
        for (&(u, v), &w) in arcs {
            let dirs: &[(Handle, Handle)] = if directed || u == v {
                &[(u, v)]
            } else {
                &[(u, v), (v, u)]
            };
            for &(a, b) in dirs {
                stats.seed_checks += 1;
                if let Some(da) = cx.labels.get(a as usize).map(Label::dist) {
                    cx.relax(a, D::narrow(da), b, w)?;
                }
            }
        }
        while let Some(Reverse((d, _, x))) = cx.heap.pop() {
            cx.work.heap_pops += 1;
            if cx.labels.get(x as usize).map(Label::dist) != Some(d.wide()) {
                continue;
            }
            let out = state.out(x);
            cx.work.scanned_edges += out.len() as u64;
            for adj in out {
                cx.relax(x, d, adj.node, adj.weight())?;
            }
        }
        stats.absorb(&cx.work);
        stats.changed_labels = cx.touched.len() as u64;
        stats.copied_blocks = cx.copies.copied;
        Ok(ShortestPaths {
            inner: Arc::new(PathsInner {
                snapshot: target.clone(),
                source: self.inner.source,
                labels: cx.labels,
                stats,
            }),
        })
    }

    /// Source node ID.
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

    /// Exact distance, `None` if unreachable; `NodeNotFound` if `node` is not in this version.
    pub fn distance_to(&self, node: &str) -> Result<Option<u128>> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.inner.labels.get(h as usize).map(Label::dist))
    }

    /// One minimum-cost path from the source (`[source]` for the source itself), `None` if
    /// unreachable. `O(path length · log n)`.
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
        path.reverse();
        Ok(Some(path.into_iter().map(|x| names.arc(x)).collect()))
    }

    /// Changed distances `(node, old, new)` from `self` to `other` for nodes present in both
    /// versions, sorted by ID (`None` = unreachable). Both indexes must share lineage and
    /// source; any two versions of the lineage are accepted (including siblings). Witness-only
    /// changes are ignored. Cost is proportional to the label-trie regions the two indexes do
    /// not share (a full scan when one was rebuilt).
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
        let names = a.snapshot.names();
        let (sa, sb) = (a.snapshot.state(), b.snapshot.state());
        let mut out = Vec::new();
        a.labels.diff_with(&b.labels, |i, x, y| {
            let (dx, dy) = (x.map(Label::dist), y.map(Label::dist));
            let h = i as Handle;
            if dx != dy && sa.contains(h) && sb.contains(h) {
                out.push((names.arc(h), dx, dy));
            }
        });
        // Nodes reachable on neither side never appear; nodes present on one side only are
        // excluded above. Sort by external ID.
        out.sort_unstable_by(|x, y| x.0.cmp(&y.0));
        Ok(out)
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

/// Builds a shortest-path index (alias of [`ShortestPaths::build`]).
pub fn sssp(snapshot: &Snapshot, source: &str) -> Result<ShortestPaths> {
    ShortestPaths::build(snapshot, source)
}

/// Mutable state of one incremental propagation.
struct Relax<'t, D: Dist, T: TieOrder> {
    labels: PVec<Label>,
    heap: Heap<D, T::Key>,
    tie: &'t T,
    copies: CopyStats,
    touched: HashSet<Handle>,
    work: Work,
}

impl<D: Dist, T: TieOrder> Relax<'_, D, T> {
    /// Relaxes `from → to` with tail distance `d`; strict improvements only.
    #[inline]
    fn relax(&mut self, from: Handle, d: D, to: Handle, w: u64) -> Result<()> {
        let nd = d.plus(w).ok_or(Error::Overflow("distance"))?;
        if self
            .labels
            .get(to as usize)
            .is_none_or(|l| nd.wide() < l.dist())
        {
            self.labels
                .set(to as usize, Label::new(nd.wide(), from)?, &mut self.copies);
            self.touched.insert(to);
            self.heap.push(Reverse((nd, self.tie.key(to), to)));
            self.work.successful_relaxations += 1;
            self.work.heap_pushes += 1;
        }
        Ok(())
    }
}
