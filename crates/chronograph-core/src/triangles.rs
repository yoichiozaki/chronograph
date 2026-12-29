//! Persistent triangle counts of an undirected graph, maintained across versions.
//!
//! The index stores the number of triangles at every node in a persistent trie
//! ([`crate::pvec`]) plus the total. Self-loops never belong to a triangle or count towards
//! clustering degrees. Builds use the "forward" algorithm: every non-loop edge is directed
//! from the endpoint of smaller `(adjacency length, ID)` (a loop counts once) to the
//! larger one (one pass over the adjacency builds these forward lists), and each triangle is
//! found once from its smallest vertex by intersecting forward lists, which hold at most
//! `√(2m)` entries each: `O(bound + m^{3/2})`, `O(bound + m)` on a star, plus ID ranking.
//!
//! Advancing to a descendant processes the changed edges one at a time, each against the graph
//! "previous version, minus the removals processed so far, plus the insertions processed so
//! far": inserting or removing edge `{u, v}` adds or removes exactly the triangles `{u, v, w}`
//! for the common neighbors `w` of `u` and `v`. The common neighbors are found by walking the
//! smaller neighborhood and binary-searching the larger one, so each edge costs
//! `O(min(deg u, deg v) · log max(deg u, deg v))`; only nodes whose count changes are written.
//! `Conservative` (default) rebuilds on any node or edge removal with a reason; `Dynamic`
//! repairs removals the same way. An update whose adjacency scans would exceed
//! `max(4096, 2 (n + 2m))` entries rebuilds with a reason instead. The changed edges are
//! processed in ID order (see [`crate::order`]).
//!
//! Counts are unique, so every incremental result equals a fresh build.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::diff::{ValueChange, changed_values, compose};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::order::{IdOrder, budget};
use crate::pvec::{CopyStats, PVec};
use crate::slots::{Slots, with_slots};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::symbols::{Handle, NamesView};
use crate::version::{VersionId, descendant_path};

/// Counters describing how one [`Triangles`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TriangleStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined (intersections of builds and updates).
    pub scanned_edges: u64,
    /// Inserted edges processed (incremental only; self-loops excluded).
    pub inserted_edges: u64,
    /// Removed edges processed (dynamic policy only; self-loops excluded).
    pub removed_edges: u64,
    /// Triangles created plus triangles destroyed.
    pub changed_triangles: u64,
    /// Nodes whose triangle count changed.
    pub changed_nodes: u64,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl TriangleStats {
    fn new(mode: UpdateMode) -> Self {
        TriangleStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            inserted_edges: 0,
            removed_edges: 0,
            changed_triangles: 0,
            changed_nodes: 0,
            copied_blocks: 0,
        }
    }
}

struct TrianglesInner {
    snapshot: Snapshot,
    policy: UpdatePolicy,
    per_node: PVec<Option<u64>>,
    total: u64,
    stats: Arc<TriangleStats>,
}

/// Immutable triangle-count index of one undirected version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{Graph, Triangles, UpdateMode};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("a", "c", 1), ("c", "d", 1)])?;
/// let v1 = Triangles::build(&g.commit("one triangle"))?;
/// assert_eq!(v1.triangle_count(), 1);
/// assert_eq!(v1.clustering("c")?, 1.0 / 3.0);
/// g.add_edge("b", "d", 1)?;
/// let v2 = v1.at(&g.commit("second triangle"))?;
/// assert_eq!((v2.triangle_count(), v2.triangles("b")?), (2, 2));
/// assert_eq!(v2.mode(), UpdateMode::Incremental);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct Triangles {
    inner: Arc<TrianglesInner>,
}

impl fmt::Debug for Triangles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Triangles")
            .field("version_id", &self.version_id())
            .field("triangle_count", &self.inner.total)
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

#[inline]
fn key(a: Handle, b: Handle) -> (Handle, Handle) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Whether edge `{a, b}` exists in `state` and is not hidden by `skip`.
#[inline]
fn present(
    state: &GraphState,
    names: &NamesView,
    skip: &HashSet<(Handle, Handle)>,
    a: Handle,
    b: Handle,
) -> bool {
    !skip.contains(&key(a, b)) && state.edge_weight(a, b, names).is_some()
}

/// Common neighbors `w ∉ {u, v}` of `u` and `v` in `state` without the edges in `skip`, or `None`
/// if the shorter list does not fit in what `scanned` leaves of `budget`: it is not read then.
fn common_neighbors(
    state: &GraphState,
    names: &NamesView,
    skip: &HashSet<(Handle, Handle)>,
    u: Handle,
    v: Handle,
    scanned: &mut u64,
    budget: u64,
) -> Option<Vec<Handle>> {
    let (small, large) = if state.out(u).len() <= state.out(v).len() {
        (u, v)
    } else {
        (v, u)
    };
    let adj = state.out(small);
    if adj.len() as u64 > budget - *scanned {
        return None;
    }
    *scanned += adj.len() as u64;
    let common = adj
        .iter()
        .map(|a| a.node)
        .filter(|&w| w != u && w != v)
        .filter(|&w| !skip.contains(&key(small, w)) && present(state, names, skip, large, w));
    Some(common.collect())
}

/// Why an update whose work does not fit in its budget rebuilds.
const OVER_BUDGET: &str = "triangle updates scanned more than twice the graph";

/// Degree without the self-loop, if any.
fn simple_degree(state: &GraphState, h: Handle) -> u64 {
    state.out(h).iter().filter(|a| a.node != h).count() as u64
}

impl Triangles {
    /// Builds the index (mode `Build`) with the conservative policy. `RequiresUndirected` for
    /// directed graphs.
    pub fn build(snapshot: &Snapshot) -> Result<Self> {
        Self::build_with(snapshot, UpdatePolicy::default())
    }

    /// Builds the index (mode `Build`) with an explicit update policy.
    pub fn build_with(snapshot: &Snapshot, policy: UpdatePolicy) -> Result<Self> {
        if snapshot.is_directed() {
            return Err(Error::RequiresUndirected);
        }
        Self::full(snapshot, policy, TriangleStats::new(UpdateMode::Build))
    }

    fn full(snapshot: &Snapshot, policy: UpdatePolicy, stats: TriangleStats) -> Result<Self> {
        with_slots!(snapshot.state(), slots => Self::full_in(slots, snapshot, policy, stats))
    }

    fn full_in(
        slots: impl Slots,
        snapshot: &Snapshot,
        policy: UpdatePolicy,
        mut stats: TriangleStats,
    ) -> Result<Self> {
        let ticker = Ticker::new();
        let state = snapshot.state();
        let ranks = snapshot.node_ranks(slots).values;
        // From here on, nodes are slots.
        let mut place = slots.array((0usize, 0u32)).values;
        for (slot, p) in place.iter_mut().enumerate() {
            *p = (state.out(slots.handle(slot)).len(), ranks[slot]);
        }
        // Forward lists (compressed): the neighbors of larger (degree, ID), so each edge
        // appears once and self-loops never. Reading every adjacency entry once builds them.
        let mut start = Vec::with_capacity(slots.count() + 1);
        let mut forward: Vec<u32> = Vec::with_capacity(state.edge_count);
        for (slot, own) in place.iter().enumerate() {
            ticker.tick();
            start.push(forward.len());
            let adj = state.out(slots.handle(slot));
            stats.scanned_edges += adj.len() as u64;
            let ends = adj.iter().map(|a| slots.at(a.node));
            forward.extend(ends.filter(|&x| *own < place[x]).map(|x| x as u32));
        }
        start.push(forward.len());
        let fwd = |slot: u32| &forward[start[slot as usize]..start[slot as usize + 1]];
        let mut count = slots.array(0u64).values;
        let mut stamp = slots.array(u32::MAX).values;
        let mut total = 0u64;
        // Each triangle u < v < x is found once, from u: x is a forward neighbor of both u and
        // v. Only forward lists are intersected, at most √(2m) entries each.
        for u in 0..slots.count() as u32 {
            for &v in fwd(u) {
                stamp[v as usize] = u;
            }
            for &v in fwd(u) {
                ticker.tick();
                let next = fwd(v);
                stats.scanned_edges += next.len() as u64;
                for &x in next {
                    if stamp[x as usize] == u {
                        count[u as usize] += 1;
                        count[v as usize] += 1;
                        count[x as usize] += 1;
                        total = total
                            .checked_add(1)
                            .ok_or(Error::Overflow("triangle count"))?;
                    }
                }
            }
        }
        let mut per_node = slots.array(None);
        for (slot, n) in per_node.values.iter_mut().enumerate() {
            *n = state.contains(slots.handle(slot)).then_some(count[slot]);
        }
        Ok(Triangles {
            inner: Arc::new(TrianglesInner {
                snapshot: snapshot.clone(),
                policy,
                per_node: per_node.into_trie(),
                total,
                stats: Arc::new(stats),
            }),
        })
    }

    fn rebuild(&self, target: &Snapshot, mut stats: TriangleStats, reason: String) -> Result<Self> {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        Self::full(target, self.inner.policy, stats)
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`Triangles::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        Triangles {
            inner: Arc::new(TrianglesInner {
                snapshot: inner.snapshot.clone(),
                policy,
                per_node: inner.per_node.clone(),
                total: inner.total,
                stats: inner.stats.clone(),
            }),
        }
    }

    /// Index for `target` (same version or a strict descendant). Same error contract as
    /// [`crate::ShortestPaths::at`]; removals are handled as described by the index's
    /// [`UpdatePolicy`].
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
        let mut stats = TriangleStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let (mut removed_nodes, mut added_nodes) = (Vec::new(), Vec::new());
        let (mut removed, mut inserted) = (Vec::new(), Vec::new());
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, false);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return self.rebuild(target, stats, reason);
                }
                added_nodes = changes.added_nodes;
                inserted = changes.arcs.keys().copied().collect();
            }
            UpdatePolicy::Dynamic => {
                let (nodes, edges) = compose(&path);
                stats.changed_edges = edges.len() as u64;
                for (h, change) in nodes {
                    match change {
                        (true, false) => removed_nodes.push(h),
                        (false, true) => added_nodes.push(h),
                        _ => {}
                    }
                }
                for (k, change) in edges {
                    match change {
                        (Some(_), None) => removed.push(k),
                        (None, Some(_)) => inserted.push(k),
                        _ => {}
                    }
                }
            }
        }
        let order = IdOrder::new(target, removed.len() + inserted.len());
        order.sort_edges(&mut removed, false);
        order.sort_edges(&mut inserted, false);
        let state = target.state();
        let names = target.names();
        let budget = budget((state.node_count() + 2 * state.edge_count) * 2, 4096);
        let mut delta: BTreeMap<Handle, i64> = BTreeMap::new();
        let mut total = i128::from(self.inner.total);
        // Removals against the previous version minus the removals already processed.
        let old = me.state();
        let mut gone: HashSet<(Handle, Handle)> = HashSet::new();
        let ticker = Ticker::new();
        for &(u, v) in &removed {
            ticker.tick();
            if u == v {
                continue;
            }
            let scanned = &mut stats.scanned_edges;
            let Some(common) = common_neighbors(old, &names, &gone, u, v, scanned, budget) else {
                return self.rebuild(target, stats, OVER_BUDGET.to_string());
            };
            gone.insert(key(u, v));
            stats.removed_edges += 1;
            stats.changed_triangles += common.len() as u64;
            total -= common.len() as i128;
            *delta.entry(u).or_default() -= common.len() as i64;
            *delta.entry(v).or_default() -= common.len() as i64;
            for w in common {
                *delta.entry(w).or_default() -= 1;
            }
        }
        // Insertions against the target minus the insertions not processed yet.
        let proper = inserted.iter().filter(|(u, v)| u != v);
        let mut pending: HashSet<_> = proper.map(|&(u, v)| key(u, v)).collect();
        for &(u, v) in &inserted {
            ticker.tick();
            if u == v {
                continue;
            }
            pending.remove(&key(u, v));
            let scanned = &mut stats.scanned_edges;
            let Some(common) = common_neighbors(state, &names, &pending, u, v, scanned, budget)
            else {
                return self.rebuild(target, stats, OVER_BUDGET.to_string());
            };
            stats.inserted_edges += 1;
            stats.changed_triangles += common.len() as u64;
            total += common.len() as i128;
            *delta.entry(u).or_default() += common.len() as i64;
            *delta.entry(v).or_default() += common.len() as i64;
            for w in common {
                *delta.entry(w).or_default() += 1;
            }
        }
        let mut per_node = self.inner.per_node.clone();
        let mut copies = CopyStats::default();
        for &h in &removed_nodes {
            debug_assert_eq!(
                delta.get(&h).copied().unwrap_or(0),
                -(self.count_of(h) as i64)
            );
            delta.remove(&h);
            per_node.set(h as usize, None, &mut copies);
        }
        for &h in &added_nodes {
            per_node.set(h as usize, Some(0), &mut copies);
        }
        for (h, d) in delta {
            if d == 0 {
                continue;
            }
            let now = per_node.get(h as usize).copied().flatten().unwrap_or(0);
            let next = u64::try_from(i128::from(now) + i128::from(d))
                .map_err(|_| Error::Overflow("triangle count"))?;
            per_node.set(h as usize, Some(next), &mut copies);
            stats.changed_nodes += 1;
        }
        stats.copied_blocks = copies.copied + copies.created;
        let total = u64::try_from(total).map_err(|_| Error::Overflow("triangle count"))?;
        Ok(Triangles {
            inner: Arc::new(TrianglesInner {
                snapshot: target.clone(),
                policy: self.inner.policy,
                per_node,
                total,
                stats: Arc::new(stats),
            }),
        })
    }

    fn count_of(&self, h: Handle) -> u64 {
        self.inner
            .per_node
            .get(h as usize)
            .copied()
            .flatten()
            .unwrap_or(0)
    }

    /// Number of triangles in the version.
    pub fn triangle_count(&self) -> u64 {
        self.inner.total
    }

    /// Number of triangles containing `node`. `NodeNotFound` if missing.
    pub fn triangles(&self, node: &str) -> Result<u64> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.count_of(h))
    }

    /// Local clustering coefficient of `node`: triangles at the node divided by the number of
    /// pairs of its neighbors, `2t / (d (d - 1))` with `d` the number of neighbors other than
    /// itself; `0.0` when `d < 2`. `NodeNotFound` if missing. `O(d)`: the neighbors are counted
    /// from the node's adjacency list.
    pub fn clustering(&self, node: &str) -> Result<f64> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.local(h))
    }

    fn local(&self, h: Handle) -> f64 {
        let d = simple_degree(self.inner.snapshot.state(), h);
        if d < 2 {
            0.0
        } else {
            (2 * self.count_of(h)) as f64 / (d * (d - 1)) as f64
        }
    }

    /// Mean local clustering coefficient over all nodes (nodes with fewer than two neighbors
    /// count as `0.0`); `0.0` for a graph without nodes. `O(n log n + m)`: the coefficients are
    /// summed in ID order (a sort) and every node's neighbors are counted from its adjacency
    /// list.
    pub fn average_clustering(&self) -> f64 {
        let state = self.inner.snapshot.state();
        let n = state.node_count();
        if n == 0 {
            return 0.0;
        }
        let names = self.inner.snapshot.names();
        // Summing in ID order makes the floating-point result independent of handles.
        let sum: f64 = self
            .inner
            .snapshot
            .sorted_handles(&names)
            .into_iter()
            .map(|h| self.local(h))
            .sum();
        sum / n as f64
    }

    /// Transitivity (global clustering coefficient): three times the number of triangles
    /// divided by the number of connected triples (pairs of neighbors at a common node);
    /// `0.0` without triples. `O(n + m)`: every node's neighbors are counted from its adjacency
    /// list.
    pub fn transitivity(&self) -> f64 {
        let state = self.inner.snapshot.state();
        let triples: u128 = state
            .nodes
            .iter()
            .map(|(h, _)| {
                let d = u128::from(simple_degree(state, h as Handle));
                d * d.saturating_sub(1) / 2
            })
            .sum();
        if triples == 0 {
            0.0
        } else {
            (3 * u128::from(self.inner.total)) as f64 / triples as f64
        }
    }

    /// Triangle count of every node, sorted by ID. `O(n log n)`.
    pub fn node_triangles(&self) -> Vec<(Arc<str>, u64)> {
        let names = self.inner.snapshot.names();
        self.inner
            .snapshot
            .sorted_handles(&names)
            .into_iter()
            .map(|h| (names.arc(h), self.count_of(h)))
            .collect()
    }

    /// The nodes whose triangle count differs from `self` to `other`: `(node, old, new)` for the
    /// nodes of both versions, sorted by ID. The indexes may describe any two versions of one
    /// lineage (siblings included); `UnrelatedLineage` otherwise. Cost: the regions of the
    /// per-node trie that the indexes do not share (all of it when one was rebuilt).
    pub fn diff(&self, other: &Triangles) -> Result<Vec<ValueChange<u64>>> {
        let (a, b) = (&self.inner, &other.inner);
        changed_values(
            (&a.snapshot, &a.per_node),
            (&b.snapshot, &b.per_node),
            |count| count.copied().flatten().unwrap_or(0),
        )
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
    pub fn stats(&self) -> &TriangleStats {
        &self.inner.stats
    }
}

/// Builds a [`Triangles`] index with the conservative policy (same as [`Triangles::build`]).
pub fn triangles(snapshot: &Snapshot) -> Result<Triangles> {
    Triangles::build(snapshot)
}
