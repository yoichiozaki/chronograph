//! Persistent strongly connected components of a directed graph, maintained across versions.
//!
//! The index is a persistent disjoint-set forest ([`crate::pvec`]) over node handles: union by
//! size and **no path compression** (queries never mutate shared state), so a find follows
//! `O(log n)` parent links. The root of every component also stores a *topological label* and
//! a label *span*: every arc between two different components goes from a smaller to a larger
//! label (the labels order the condensation topologically), and each component owns the label
//! interval `[label, label + span)`, disjoint from the interval of every other component.
//! Builds run Tarjan's algorithm and space labels `2^32` apart.
//!
//! **Arc insertions** (both policies) follow the ordered-search scheme of Pearce and Kelly and
//! of Haeupler et al. for incremental cycle detection and strong component maintenance. For a
//! new arc `x → y` between components `X` and `Y`:
//!
//! * `label(X) < label(Y)`: the order stays valid and no component changes (a path `Y ⇝ X`
//!   would contradict the order). `O(log n)`.
//! * otherwise the index searches forward from `y` through components with labels at most
//!   `label(X)` (set `F`) and backward from `x` through components with labels at least
//!   `label(Y)` (set `B`). Every component on a path `Y ⇝ X` lies in that label range, so
//!   `X ∈ F` exactly when the arc closes a cycle; then `M = F ∩ B` (every component on such a
//!   path) merges into one component. The label/span pairs of `F ∪ B` are pooled and reassigned
//!   in order to `B \ M` (old relative order), `M`, then `F \ M` (old relative order). Members
//!   of `B` never move up and members of `F` never move down, which keeps every arc to or from
//!   the rest of the graph correctly ordered. Cost: the nodes and arcs of `F ∪ B`. The searches
//!   of one update share a budget of `max(1024, (bound + m) / 4)` adjacency entries (`bound`:
//!   one past the largest node handle the target's history stored; `m`: its arcs), since a
//!   search step costs a few times a step of Tarjan's algorithm; past it, for insertions that
//!   close cycles through much of the graph, the index rebuilds with a recorded reason.
//!
//! **Removals** depend on the [`UpdatePolicy`]. `Conservative` (default) rebuilds on any node
//! or edge removal with a reason. `Dynamic` repairs them: an arc between two components never
//! changes the components (and keeps the order valid); for an arc `x → y` removed inside a
//! component `C` the index searches for another path `x ⇝ y` inside `C` (bidirectional; the
//! searches of one update share a second budget of the same size). If every removed arc of `C`
//! is bypassed this way, `C` stays strongly connected (any path through a removed arc can be
//! rerouted).
//! Otherwise, and when a node of a multi-node component is removed, `C` is recomputed with
//! Tarjan's algorithm restricted to its members; the pieces receive consecutive sub-intervals
//! of `C`'s label interval in topological order, so the order of the whole graph stays valid.
//! Recomputing components that hold more than half of the target's live nodes (not of its
//! handle bound), an exhausted label interval or a search over budget rebuilds with a recorded
//! reason.
//!
//! Partitions are unique, so every incremental result equals a fresh build: the same
//! components, counts, acyclicity and reachability answers. Labels are internal.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::diff::compose;
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot, bucket_find};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::structure::{DenseMarks, SparseMarks, tarjan};
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, descendant_path};

/// Label distance between consecutive components after a build (and the span of each).
const GAP: u64 = 1 << 32;

/// One node of the disjoint-set forest. `size`, `label` and `span` are meaningful for roots
/// only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    parent: Handle,
    size: u32,
    label: u64,
    span: u64,
}

impl Entry {
    fn member(root: Handle) -> Self {
        Entry {
            parent: root,
            size: 0,
            label: 0,
            span: 0,
        }
    }

    fn root(h: Handle, size: u32, label: u64, span: u64) -> Self {
        Entry {
            parent: h,
            size,
            label,
            span,
        }
    }
}

impl Slot for Entry {
    #[inline]
    fn vacant() -> Self {
        Entry {
            parent: NO_HANDLE,
            size: 0,
            label: 0,
            span: 0,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.parent == NO_HANDLE
    }
}

/// Counters describing how one [`StrongComponents`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StrongStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined: Tarjan runs, ordered searches, reconnection searches and
    /// membership walks.
    pub scanned_edges: u64,
    /// Nodes added as singleton components (incremental only).
    pub added_nodes: u64,
    /// Nodes removed (dynamic policy only).
    pub removed_nodes: u64,
    /// Inserted arcs that already respected the topological order (no search needed).
    pub ordered_insertions: u64,
    /// Inserted arcs that needed the forward and backward searches.
    pub searched_insertions: u64,
    /// Components absorbed into another component by cycle-closing insertions.
    pub merged_components: u64,
    /// Components whose topological label changed while reordering.
    pub relabelled_components: u64,
    /// Removed arcs inside a component that were verified to be bypassed (dynamic policy).
    pub verified_removals: u64,
    /// Components recomputed after removals (dynamic policy).
    pub recomputed_components: u64,
    /// Parent links followed by finds during the update.
    pub find_steps: u64,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl StrongStats {
    fn new(mode: UpdateMode) -> Self {
        StrongStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            added_nodes: 0,
            removed_nodes: 0,
            ordered_insertions: 0,
            searched_insertions: 0,
            merged_components: 0,
            relabelled_components: 0,
            verified_removals: 0,
            recomputed_components: 0,
            find_steps: 0,
            copied_blocks: 0,
        }
    }
}

struct StrongInner {
    snapshot: Snapshot,
    policy: UpdatePolicy,
    dsu: PVec<Entry>,
    /// Number of components.
    count: usize,
    /// Components with at least two nodes.
    nontrivial: usize,
    /// Nodes with a self-loop.
    self_loops: usize,
    /// Label of the next added node.
    next_label: u64,
    stats: StrongStats,
}

/// Immutable strongly-connected-components index of one directed version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{Graph, StrongComponents, UpdateMode};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1)])?;
/// let v1 = StrongComponents::build(&g.commit("chain"))?;
/// assert!(v1.is_acyclic() && v1.reaches("a", "c")? && !v1.reaches("c", "a")?);
/// g.add_edge("c", "a", 1)?;
/// let v2 = v1.at(&g.commit("loop"))?;
/// assert_eq!((v1.component_count(), v2.component_count()), (3, 1));
/// assert!(!v2.is_acyclic() && v2.strongly_connected("c", "b")?);
/// assert_eq!(v2.mode(), UpdateMode::Incremental);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct StrongComponents {
    inner: Arc<StrongInner>,
}

impl fmt::Debug for StrongComponents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrongComponents")
            .field("version_id", &self.version_id())
            .field("component_count", &self.inner.count)
            .field("acyclic", &self.is_acyclic())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

fn find(dsu: &PVec<Entry>, mut x: Handle, steps: &mut u64) -> Handle {
    loop {
        let p = dsu.get(x as usize).expect("node present in index").parent;
        if p == x {
            return x;
        }
        x = p;
        *steps += 1;
    }
}

fn root_entry(dsu: &PVec<Entry>, root: Handle) -> Entry {
    *dsu.get(root as usize).expect("component root present")
}

fn count_self_loops(snapshot: &Snapshot) -> usize {
    let state = snapshot.state();
    let names = snapshot.names();
    state
        .nodes
        .iter()
        .filter(|&(h, _)| bucket_find(state.out(h as Handle), h as Handle, &names).is_ok())
        .count()
}

/// Node and arc changes to apply, each list sorted by handle.
#[derive(Default)]
struct Ops {
    removed_nodes: Vec<Handle>,
    removed_arcs: Vec<(Handle, Handle)>,
    added_nodes: Vec<Handle>,
    inserted_arcs: Vec<(Handle, Handle)>,
}

/// Outcome of a bounded reconnection search.
enum Reach {
    Connected,
    Disconnected,
    OverBudget,
}

/// Mutable state of one update.
struct Cx<'a> {
    old: &'a StrongInner,
    state: &'a GraphState,
    dsu: PVec<Entry>,
    copies: CopyStats,
    stats: StrongStats,
    count: usize,
    nontrivial: usize,
    self_loops: usize,
    next_label: u64,
    /// Inserted arcs not processed yet: invisible to every search, so each step works on the
    /// graph "old version, minus removals, plus the insertions processed so far".
    pending: HashSet<(Handle, Handle)>,
    /// Adjacency entries the ordered searches of inserted arcs may still scan.
    search_budget: u64,
}

impl Cx<'_> {
    fn find(&mut self, h: Handle) -> Handle {
        find(&self.dsu, h, &mut self.stats.find_steps)
    }

    fn find_old(&mut self, h: Handle) -> Handle {
        find(&self.old.dsu, h, &mut self.stats.find_steps)
    }

    fn set(&mut self, h: Handle, e: Entry) {
        self.dsu.set(h as usize, e, &mut self.copies);
    }

    /// Removals of the dynamic policy. Returns a rebuild reason when the repair would cost about
    /// as much as a rebuild.
    fn remove(&mut self, ops: &Ops) -> Result<Option<String>> {
        let removed: HashSet<Handle> = ops.removed_nodes.iter().copied().collect();
        let mut recompute = BTreeSet::new();
        let mut singletons = Vec::new();
        for &r in &ops.removed_nodes {
            let root = self.find_old(r);
            if root_entry(&self.old.dsu, root).size == 1 {
                singletons.push(r);
            } else {
                recompute.insert(root);
            }
        }
        let mut checks = Vec::new();
        for &(x, y) in &ops.removed_arcs {
            if x == y {
                self.self_loops -= 1;
                continue;
            }
            if removed.contains(&x) || removed.contains(&y) {
                continue;
            }
            let (rx, ry) = (self.find_old(x), self.find_old(y));
            if rx == ry {
                checks.push((x, y, rx));
            }
        }
        let names = self.old.snapshot.names();
        let mut budget = ((self.state.bound + self.state.edge_count) / 4).max(1024) as u64;
        for (x, y, root) in checks {
            if recompute.contains(&root) {
                continue;
            }
            match self.reconnects(x, y, root, &mut budget) {
                Reach::Connected => self.stats.verified_removals += 1,
                Reach::Disconnected => {
                    recompute.insert(root);
                }
                Reach::OverBudget => {
                    return Ok(Some(format!(
                        "search for another path from {:?} to {:?} exceeded its budget",
                        names.get(x),
                        names.get(y)
                    )));
                }
            }
        }
        let size: u64 = recompute
            .iter()
            .map(|&r| u64::from(root_entry(&self.old.dsu, r).size))
            .sum();
        // Compare with the nodes of the target version, not the handle bound: handles of other
        // branches and of removed nodes leave holes that must not change the decision.
        let nodes = self.state.node_count();
        if size as usize > nodes / 2 {
            return Ok(Some(format!(
                "removals split strongly connected components holding {size} nodes (more than \
                 half of the graph)"
            )));
        }
        for r in singletons {
            self.set(r, Entry::vacant());
            self.count -= 1;
            self.stats.removed_nodes += 1;
        }
        for root in recompute {
            if let Some(reason) = self.recompute(root, &removed) {
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    /// Whether another path `x ⇝ y` exists inside the old component `root` of the graph without
    /// the removed arcs and without the pending insertions: bidirectional BFS growing the
    /// smaller frontier. Each adjacency entry examined costs one budget unit and counts as
    /// scanned; the search stops at the first entry meeting the other side, or when the budget
    /// is spent.
    fn reconnects(&mut self, x: Handle, y: Handle, root: Handle, budget: &mut u64) -> Reach {
        let mut seen = [HashSet::from([x]), HashSet::from([y])];
        let mut frontier = [vec![x], vec![y]];
        let state = self.state;
        loop {
            let side = usize::from(frontier[1].len() < frontier[0].len());
            if frontier[side].is_empty() {
                return Reach::Disconnected;
            }
            let mut next = Vec::new();
            for z in std::mem::take(&mut frontier[side]) {
                let adj = if side == 0 {
                    state.out(z)
                } else {
                    state.inc(z)
                };
                for a in adj {
                    if *budget == 0 {
                        return Reach::OverBudget;
                    }
                    *budget -= 1;
                    self.stats.scanned_edges += 1;
                    let w = a.node;
                    let arc = if side == 0 { (z, w) } else { (w, z) };
                    if self.pending.contains(&arc) {
                        continue;
                    }
                    if seen[1 - side].contains(&w) {
                        return Reach::Connected;
                    }
                    if !seen[side].contains(&w) && self.find_old(w) == root {
                        seen[side].insert(w);
                        next.push(w);
                    }
                }
            }
            frontier[side] = next;
        }
    }

    /// Replaces the old component `root` by the strongly connected components of its surviving
    /// members (Tarjan restricted to them), placed at consecutive sub-intervals of its label
    /// interval in topological order.
    fn recompute(&mut self, root: Handle, removed: &HashSet<Handle>) -> Option<String> {
        let old_state = self.old.snapshot.state();
        let mut members = vec![root];
        let mut seen = HashSet::from([root]);
        let mut i = 0;
        while i < members.len() {
            let z = members[i];
            i += 1;
            let adj = old_state.out(z);
            self.stats.scanned_edges += adj.len() as u64;
            for a in adj {
                if !seen.contains(&a.node) && self.find_old(a.node) == root {
                    seen.insert(a.node);
                    members.push(a.node);
                }
            }
        }
        members.sort_unstable();
        let old = root_entry(&self.old.dsu, root);
        let live: HashSet<Handle> = members
            .iter()
            .copied()
            .filter(|h| !removed.contains(h))
            .collect();
        let pending = &self.pending;
        let mut scanned = 0;
        let pieces = tarjan(
            self.state,
            members.iter().copied().filter(|h| live.contains(h)),
            |a, b| live.contains(&b) && !pending.contains(&(a, b)),
            &mut SparseMarks::default(),
            &mut scanned,
        );
        self.stats.scanned_edges += scanned;
        let k = pieces.len() as u64;
        let sub = old.span.checked_div(k).unwrap_or(0);
        if k > 0 && sub == 0 {
            return Some(format!(
                "topological label interval exhausted after {k} pieces of a split component"
            ));
        }
        for &h in &members {
            if removed.contains(&h) {
                self.set(h, Entry::vacant());
                self.stats.removed_nodes += 1;
            }
        }
        self.count = self.count - 1 + pieces.len();
        self.nontrivial -= 1;
        for (i, piece) in pieces.iter().enumerate() {
            let position = k - 1 - i as u64;
            let proot = *piece.iter().min().expect("components are nonempty");
            for &h in piece {
                self.set(h, Entry::member(proot));
            }
            let label = old.label + position * sub;
            self.set(proot, Entry::root(proot, piece.len() as u32, label, sub));
            self.nontrivial += usize::from(piece.len() > 1);
        }
        self.stats.recomputed_components += 1;
        None
    }

    fn add_node(&mut self, h: Handle) -> Option<String> {
        let label = self.next_label;
        match self.next_label.checked_add(GAP) {
            Some(next) => self.next_label = next,
            None => return Some("topological labels exhausted by added nodes".to_string()),
        }
        self.set(h, Entry::root(h, 1, label, GAP));
        self.count += 1;
        self.stats.added_nodes += 1;
        None
    }

    /// Components (root → root entry) of the nodes reachable from `start` (forward along arcs,
    /// or backward against them) through components whose labels lie in `[lo, hi]`; `None`
    /// once the search budget is spent.
    fn region(
        &mut self,
        start: Handle,
        forward: bool,
        lo: u64,
        hi: u64,
    ) -> Option<BTreeMap<Handle, Entry>> {
        let state = self.state;
        let mut found = BTreeMap::new();
        let mut seen = HashSet::from([start]);
        let mut stack = vec![start];
        while let Some(z) = stack.pop() {
            let root = self.find(z);
            let e = root_entry(&self.dsu, root);
            if e.label < lo || e.label > hi {
                continue;
            }
            found.insert(root, e);
            let adj = if forward { state.out(z) } else { state.inc(z) };
            // The whole list is reserved first: one the budget cannot cover is not counted.
            self.search_budget = self.search_budget.checked_sub(adj.len() as u64)?;
            self.stats.scanned_edges += adj.len() as u64;
            for a in adj {
                let w = a.node;
                let arc = if forward { (z, w) } else { (w, z) };
                if !self.pending.contains(&arc) && seen.insert(w) {
                    stack.push(w);
                }
            }
        }
        Some(found)
    }

    /// Processes one inserted arc `x → y` (already removed from `pending`). Returns a rebuild
    /// reason when the searches exceed their budget.
    fn insert(&mut self, x: Handle, y: Handle) -> Result<Option<String>> {
        let (rx, ry) = (self.find(x), self.find(y));
        if rx == ry {
            return Ok(None);
        }
        let (ex, ey) = (root_entry(&self.dsu, rx), root_entry(&self.dsu, ry));
        if ex.label < ey.label {
            self.stats.ordered_insertions += 1;
            return Ok(None);
        }
        self.stats.searched_insertions += 1;
        let (lo, hi) = (ey.label, ex.label);
        let regions = self
            .region(y, true, lo, hi)
            .and_then(|f| Some((f, self.region(x, false, lo, hi)?)));
        let Some((forward, backward)) = regions else {
            return Ok(Some(
                "ordered searches for inserted arcs exceeded their budget (a quarter of the graph)"
                    .to_string(),
            ));
        };
        let cycle = forward.contains_key(&rx);
        debug_assert!(
            cycle || forward.keys().all(|r| !backward.contains_key(r)),
            "without a cycle the forward and backward regions are disjoint"
        );
        let merged: Vec<(Handle, Entry)> = if cycle {
            forward
                .iter()
                .filter(|(r, _)| backward.contains_key(r))
                .map(|(&r, &e)| (r, e))
                .collect()
        } else {
            Vec::new()
        };
        let in_merge: HashSet<Handle> = merged.iter().map(|&(r, _)| r).collect();
        let mut pool: Vec<(u64, u64)> = forward
            .iter()
            .chain(backward.iter().filter(|(r, _)| !forward.contains_key(r)))
            .map(|(_, e)| (e.label, e.span))
            .collect();
        pool.sort_unstable();
        let by_label = |side: &BTreeMap<Handle, Entry>| {
            let mut v: Vec<(Handle, Entry)> = side
                .iter()
                .filter(|(r, _)| !in_merge.contains(r))
                .map(|(&r, &e)| (r, e))
                .collect();
            v.sort_unstable_by_key(|&(_, e)| e.label);
            v
        };
        let before = by_label(&backward);
        let after = by_label(&forward);
        let mut slot = pool.iter().copied();
        for &(r, e) in &before {
            let (label, span) = slot.next().expect("pool covers every component");
            self.relabel(r, e, label, span);
        }
        if cycle {
            let (label, span) = slot.next().expect("pool covers the merged component");
            self.merge(&merged, label, span)?;
        }
        let top = &pool[pool.len() - after.len()..];
        for (&(r, e), &(label, span)) in after.iter().zip(top) {
            self.relabel(r, e, label, span);
        }
        Ok(None)
    }

    fn relabel(&mut self, root: Handle, e: Entry, label: u64, span: u64) {
        if (e.label, e.span) != (label, span) {
            self.set(root, Entry::root(root, e.size, label, span));
            self.stats.relabelled_components += 1;
        }
    }

    /// Merges the components `merged` (roots with their entries) into one component with the
    /// given label interval: union by size, ties to the smallest handle.
    fn merge(&mut self, merged: &[(Handle, Entry)], label: u64, span: u64) -> Result<()> {
        let &(new_root, _) = merged
            .iter()
            .max_by_key(|&&(r, e)| (e.size, std::cmp::Reverse(r)))
            .expect("a cycle merges at least two components");
        let mut total = 0u32;
        for &(r, e) in merged {
            total = total
                .checked_add(e.size)
                .ok_or(Error::Overflow("component size"))?;
            self.nontrivial -= usize::from(e.size > 1);
            if r != new_root {
                self.set(r, Entry::member(new_root));
            }
        }
        self.set(new_root, Entry::root(new_root, total, label, span));
        self.count -= merged.len() - 1;
        self.nontrivial += 1;
        self.stats.merged_components += merged.len() as u64 - 1;
        Ok(())
    }
}

impl StrongComponents {
    /// Builds the index (mode `Build`) with the conservative policy. `RequiresDirected` for
    /// undirected graphs (use [`crate::Components`] there).
    pub fn build(snapshot: &Snapshot) -> Result<Self> {
        Self::build_with(snapshot, UpdatePolicy::default())
    }

    /// Builds the index (mode `Build`) with an explicit update policy.
    pub fn build_with(snapshot: &Snapshot, policy: UpdatePolicy) -> Result<Self> {
        if !snapshot.is_directed() {
            return Err(Error::RequiresDirected);
        }
        Ok(Self::full(
            snapshot,
            policy,
            StrongStats::new(UpdateMode::Build),
        ))
    }

    fn full(snapshot: &Snapshot, policy: UpdatePolicy, mut stats: StrongStats) -> Self {
        let state = snapshot.state();
        let mut marks = DenseMarks::new(state.bound);
        let roots = state.nodes.iter().map(|(h, _)| h as Handle);
        let comps = tarjan(
            state,
            roots,
            |_, _| true,
            &mut marks,
            &mut stats.scanned_edges,
        );
        let c = comps.len();
        let mut dense = vec![Entry::vacant(); state.bound];
        let mut nontrivial = 0;
        // Tarjan emits sinks first: the i-th component gets the (c - 1 - i)-th label.
        for (i, comp) in comps.iter().enumerate() {
            let root = *comp.iter().min().expect("components are nonempty");
            for &h in comp {
                dense[h as usize] = Entry::member(root);
            }
            let label = (c - 1 - i) as u64 * GAP;
            dense[root as usize] = Entry::root(root, comp.len() as u32, label, GAP);
            nontrivial += usize::from(comp.len() > 1);
        }
        StrongComponents {
            inner: Arc::new(StrongInner {
                snapshot: snapshot.clone(),
                policy,
                dsu: PVec::from_dense(&dense),
                count: c,
                nontrivial,
                self_loops: count_self_loops(snapshot),
                next_label: c as u64 * GAP,
                stats,
            }),
        }
    }

    fn rebuild(&self, target: &Snapshot, mut stats: StrongStats, reason: String) -> Self {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        Self::full(target, self.inner.policy, stats)
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`StrongComponents::at`] calls.
    /// `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        StrongComponents {
            inner: Arc::new(StrongInner {
                snapshot: inner.snapshot.clone(),
                policy,
                dsu: inner.dsu.clone(),
                count: inner.count,
                nontrivial: inner.nontrivial,
                self_loops: inner.self_loops,
                next_label: inner.next_label,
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
        let mut stats = StrongStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let mut ops = Ops::default();
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, false);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return Ok(self.rebuild(target, stats, reason));
                }
                ops.added_nodes = changes.added_nodes;
                ops.inserted_arcs = changes.arcs.keys().copied().collect();
            }
            UpdatePolicy::Dynamic => {
                let (nodes, edges) = compose(&path);
                stats.changed_edges = edges.len() as u64;
                for (h, change) in nodes {
                    match change {
                        (true, false) => ops.removed_nodes.push(h),
                        (false, true) => ops.added_nodes.push(h),
                        _ => {}
                    }
                }
                for (key, change) in edges {
                    match change {
                        (Some(_), None) => ops.removed_arcs.push(key),
                        (None, Some(_)) => ops.inserted_arcs.push(key),
                        _ => {}
                    }
                }
                ops.removed_nodes.sort_unstable();
                ops.added_nodes.sort_unstable();
                ops.removed_arcs.sort_unstable();
                ops.inserted_arcs.sort_unstable();
            }
        }
        let old = &*self.inner;
        let mut cx = Cx {
            old,
            state: target.state(),
            dsu: old.dsu.clone(),
            copies: CopyStats::default(),
            stats,
            count: old.count,
            nontrivial: old.nontrivial,
            self_loops: old.self_loops,
            next_label: old.next_label,
            pending: ops
                .inserted_arcs
                .iter()
                .copied()
                .filter(|&(x, y)| x != y)
                .collect(),
            search_budget: ((target.state().bound + target.state().edge_count) / 4).max(1024)
                as u64,
        };
        if let Some(reason) = cx.remove(&ops)? {
            return Ok(self.rebuild(target, cx.stats, reason));
        }
        for &h in &ops.added_nodes {
            if let Some(reason) = cx.add_node(h) {
                return Ok(self.rebuild(target, cx.stats, reason));
            }
        }
        for &(x, y) in &ops.inserted_arcs {
            if x == y {
                cx.self_loops += 1;
                continue;
            }
            cx.pending.remove(&(x, y));
            if let Some(reason) = cx.insert(x, y)? {
                return Ok(self.rebuild(target, cx.stats, reason));
            }
        }
        cx.stats.copied_blocks = cx.copies.copied + cx.copies.created;
        Ok(StrongComponents {
            inner: Arc::new(StrongInner {
                snapshot: target.clone(),
                policy: old.policy,
                dsu: cx.dsu,
                count: cx.count,
                nontrivial: cx.nontrivial,
                self_loops: cx.self_loops,
                next_label: cx.next_label,
                stats: cx.stats,
            }),
        })
    }

    /// Whether `u` and `v` lie in the same strongly connected component (a node is strongly
    /// connected to itself). `NodeNotFound` if either is not in this version.
    pub fn strongly_connected(&self, u: &str, v: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (hu, hv) = (snap.resolve(u)?, snap.resolve(v)?);
        let mut steps = 0;
        Ok(find(&self.inner.dsu, hu, &mut steps) == find(&self.inner.dsu, hv, &mut steps))
    }

    /// Number of nodes in `u`'s strongly connected component. `NodeNotFound` if missing.
    pub fn component_size(&self, u: &str) -> Result<usize> {
        let h = self.inner.snapshot.resolve(u)?;
        let root = find(&self.inner.dsu, h, &mut 0);
        Ok(root_entry(&self.inner.dsu, root).size as usize)
    }

    /// Whether a directed path leads from `u` to `v` (every node reaches itself). Answered from
    /// the components and their topological order: `O(log n)` when the order rules a path out,
    /// otherwise a search through the components ordered between the two. `NodeNotFound` if
    /// either is missing.
    pub fn reaches(&self, u: &str, v: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (hu, hv) = (snap.resolve(u)?, snap.resolve(v)?);
        let dsu = &self.inner.dsu;
        let mut steps = 0;
        let (ru, rv) = (find(dsu, hu, &mut steps), find(dsu, hv, &mut steps));
        if ru == rv {
            return Ok(true);
        }
        let (lu, lv) = (root_entry(dsu, ru).label, root_entry(dsu, rv).label);
        if lu > lv {
            return Ok(false);
        }
        let state = snap.state();
        let mut seen = HashSet::from([hu]);
        let mut stack = vec![hu];
        while let Some(z) = stack.pop() {
            for a in state.out(z) {
                let w = a.node;
                if !seen.insert(w) {
                    continue;
                }
                let rw = find(dsu, w, &mut steps);
                if rw == rv {
                    return Ok(true);
                }
                if root_entry(dsu, rw).label < lv {
                    stack.push(w);
                }
            }
        }
        Ok(false)
    }

    /// Whether the version has no directed cycle: every component is a single node and no node
    /// has a self-loop. `O(1)`.
    pub fn is_acyclic(&self) -> bool {
        self.inner.nontrivial == 0 && self.inner.self_loops == 0
    }

    /// Every strongly connected component as a sorted list of node IDs; components are ordered
    /// by their smallest ID (the format of [`crate::strongly_connected_components`]).
    /// `O(n log n)`.
    pub fn components(&self) -> Vec<Vec<Arc<str>>> {
        let names = self.inner.snapshot.names();
        let mut groups: HashMap<Handle, Vec<Arc<str>>> = HashMap::new();
        for (h, _) in self.inner.dsu.iter() {
            let root = find(&self.inner.dsu, h as Handle, &mut 0);
            groups.entry(root).or_default().push(names.arc(h as Handle));
        }
        let mut out: Vec<Vec<Arc<str>>> = groups
            .into_values()
            .map(|mut g| {
                g.sort_unstable();
                g
            })
            .collect();
        out.sort_unstable_by(|a, b| a[0].cmp(&b[0]));
        out
    }

    /// Number of strongly connected components.
    pub fn component_count(&self) -> usize {
        self.inner.count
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
    pub fn stats(&self) -> &StrongStats {
        &self.inner.stats
    }

    /// Checks the internal invariants against the indexed version (tests): labels order every
    /// arc between components, label intervals are nonempty and disjoint, sizes and counts match.
    #[cfg(test)]
    pub(crate) fn check_invariants(&self) -> std::result::Result<(), String> {
        let dsu = &self.inner.dsu;
        let state = self.inner.snapshot.state();
        let mut steps = 0;
        let mut intervals = Vec::new();
        let mut sizes: HashMap<Handle, u32> = HashMap::new();
        for (h, e) in dsu.iter() {
            let h = h as Handle;
            if !state.contains(h) {
                return Err(format!("handle {h} indexed but not in the version"));
            }
            if e.parent == h {
                if e.span == 0 {
                    return Err(format!("component {h} has an empty label interval"));
                }
                intervals.push((e.label, e.span));
            }
            let ru = find(dsu, h, &mut steps);
            *sizes.entry(ru).or_default() += 1;
            for a in state.out(h) {
                let rv = find(dsu, a.node, &mut steps);
                if ru != rv && root_entry(dsu, ru).label >= root_entry(dsu, rv).label {
                    return Err(format!("arc {h} -> {} violates the order", a.node));
                }
            }
        }
        if dsu.len() != state.node_count() {
            return Err("indexed node count differs from the version".into());
        }
        for (&r, &n) in &sizes {
            if root_entry(dsu, r).size != n {
                return Err(format!("component {r} records the wrong size"));
            }
        }
        if sizes.len() != self.inner.count {
            return Err("component count is stale".into());
        }
        intervals.sort_unstable();
        for w in intervals.windows(2) {
            if w[0].0.saturating_add(w[0].1) > w[1].0 {
                return Err(format!("label intervals {w:?} overlap"));
            }
        }
        Ok(())
    }
}

/// Builds a [`StrongComponents`] index with the conservative policy (same as
/// [`StrongComponents::build`]).
pub fn strong_components(snapshot: &Snapshot) -> Result<StrongComponents> {
    StrongComponents::build(snapshot)
}
