//! Persistent connectivity: undirected components, or weakly connected components of a
//! directed graph when requested explicitly.
//!
//! The index is a persistent disjoint-set forest stored in a persistent trie
//! ([`crate::pvec`]): one `(parent, size)` entry per node, union by size, and **no path
//! compression** (queries never mutate shared state). A find follows at most `O(log n)` parent
//! links (union by size), each a persistent-trie read of `O(log_32 n)`, so a query costs
//! `O(log n · log_32 n)`. A union path-copies at most two trie paths (`O(log_32 n)` nodes of 32
//! entries), those of the two roots, which share their common blocks.
//! Builds label components by BFS so every initial tree has depth one, below the member with the
//! smallest ID. The root of a component always knows that member, which names the component
//! ([`Components::representative`]).
//!
//! Advancing to a descendant adds new nodes as singletons and unions inserted edges; weight
//! changes are ignored. Removals depend on the [`UpdatePolicy`]:
//!
//! * `Conservative` (default, the 0.1 contract): any node or edge removal rebuilds with a reason.
//! * `Dynamic`: for every removed edge the index searches the target version from both endpoints
//!   for another connection between them, choosing the side with the smaller projected total
//!   after its next node (first endpoint on ties), so even a hub's edge to a leaf is cheap;
//!   removed nodes must have been isolated (alone in their old component, read from the
//!   union-find; a self-loop does not count). If every removed edge's endpoints stay connected, the
//!   components of the target are exactly the old components merged by the inserted edges (any
//!   old path can be rerouted around each removed edge), so the update stays incremental.
//!   A removal that disconnects a component, a removed node with an edge to another node, or
//!   searches exceeding their budget rebuild with a reason. The searches of one update share
//!   `max(1024, (n + m) / 4)` adjacency entries, for the `n` nodes and `m` edges of the target.
//!
//! Changes are processed, and ties broken, in ID order (see [`crate::order`]).

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::diff::{ValueChange, compose};
use crate::dsu::{SetSlot, find, name_sets, renamed, smallest};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Neighbors, SharingReport, Snapshot};
use crate::order::{IdOrder, budget};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::slots::{Slots, with_slots};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::strong::Set;
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, descendant_path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DsuEntry {
    /// The parent; at a root, the member with the smallest ID.
    parent: Handle,
    /// Number of members at a root, `0` elsewhere.
    size: u32,
}

impl Slot for DsuEntry {
    #[inline]
    fn vacant() -> Self {
        DsuEntry {
            parent: NO_HANDLE,
            size: 0,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.parent == NO_HANDLE
    }
}

impl SetSlot for DsuEntry {
    #[inline]
    fn link(&self) -> Handle {
        self.parent
    }

    #[inline]
    fn set_link(&mut self, h: Handle) {
        self.parent = h;
    }

    #[inline]
    fn size(&self) -> u32 {
        self.size
    }
}

/// Options of a [`Components`] index. Every index derived with [`Components::at`] inherits them.
///
/// ```
/// use chronograph_core::{ConnectivityOptions, UpdatePolicy};
///
/// let opts = ConnectivityOptions::new().with_policy(UpdatePolicy::Dynamic).with_weak(true);
/// assert!(opts.weak);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ConnectivityOptions {
    /// Which removals are handled incrementally (see the module documentation).
    pub policy: UpdatePolicy,
    /// Weakly connected components: arc orientation is ignored. Required for directed graphs,
    /// which are otherwise rejected rather than guessing weak or strong connectivity.
    pub weak: bool,
}

impl ConnectivityOptions {
    /// Default options: conservative policy, undirected graphs only.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns these options with `policy`.
    pub fn with_policy(mut self, policy: UpdatePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Returns these options with weak connectivity enabled or disabled.
    pub fn with_weak(mut self, weak: bool) -> Self {
        self.weak = weak;
        self
    }
}

/// Counters describing how one [`Components`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConnectivityStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined: BFS labelling of builds and rebuilds, plus the reconnection
    /// searches of a dynamic update.
    pub scanned_edges: u64,
    /// Nodes added as singleton components (incremental only).
    pub added_nodes: u64,
    /// Isolated nodes removed together with their singleton component (dynamic policy only).
    pub removed_nodes: u64,
    /// Removed edges whose endpoints were verified to stay connected (dynamic policy only).
    pub verified_removals: u64,
    /// Unions that merged two different components.
    pub unions: u64,
    /// Parent links followed by finds during the update.
    pub find_steps: u64,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl ConnectivityStats {
    fn new(mode: UpdateMode) -> Self {
        ConnectivityStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            added_nodes: 0,
            removed_nodes: 0,
            verified_removals: 0,
            unions: 0,
            find_steps: 0,
            copied_blocks: 0,
        }
    }
}

struct ComponentsInner {
    snapshot: Snapshot,
    options: ConnectivityOptions,
    dsu: PVec<DsuEntry>,
    count: usize,
    stats: Arc<ConnectivityStats>,
}

/// Immutable connected-components index of one version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{Graph, UpdateMode, connectivity};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edge("a", "b", 1)?;
/// let c = connectivity(&g.commit("v1"))?;
/// g.add_edge("c", "b", 1)?;
/// let next = c.at(&g.commit("v2"))?;
/// assert_eq!((c.component_count(), next.component_count()), (2, 1));
/// assert!(next.connected("a", "c")? && !c.connected("a", "c")?);
/// assert_eq!(next.mode(), UpdateMode::Incremental);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct Components {
    inner: Arc<ComponentsInner>,
}

impl fmt::Debug for Components {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Components")
            .field("version_id", &self.version_id())
            .field("component_count", &self.inner.count)
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.options.policy)
            .field("weak", &self.inner.options.weak)
            .finish()
    }
}

/// Neighbors of `x` ignoring orientation (for directed graphs both adjacency directions).
fn for_each_neighbor(
    state: &GraphState,
    directed: bool,
    x: Handle,
    mut f: impl FnMut(Handle),
) -> u64 {
    let out = state.out(x);
    for a in out {
        f(a.node);
    }
    if directed {
        let inc = state.inc(x);
        for a in inc {
            f(a.node);
        }
        (out.len() + inc.len()) as u64
    } else {
        out.len() as u64
    }
}

/// Outcome of a bounded search from two ends.
pub(crate) enum Reach {
    Connected,
    Disconnected,
    OverBudget,
}

/// One side of [`meet_by`]: breadth-first from one end.
struct Side {
    seen: Set<Handle>,
    /// Nodes whose neighbors were not examined yet.
    queue: VecDeque<Handle>,
    /// Adjacency entries examined.
    read: u64,
}

/// Strong connectivity follows just one direction per side, already in ID order.
pub(crate) fn meet<'a>(
    ends: [Handle; 2],
    rows: impl Fn(usize, Handle) -> [Neighbors<'a>; 2],
    skips: impl Fn(usize, Handle, Handle) -> bool,
    enters: impl FnMut(Handle) -> bool,
    budget: &mut u64,
    scanned: &mut u64,
) -> Reach {
    meet_by(
        ends,
        rows,
        |rows| rows.into_iter().flatten().map(|entry| entry.node),
        skips,
        enters,
        budget,
        scanned,
    )
}

/// Merge lazily so a meeting or the budget can stop even a large row early.
/// Reciprocal arcs and the two entries of a loop each keep both budget charges.
fn weak_neighbors<'a>(
    [out, inc]: [Neighbors<'a>; 2],
    order: &'a IdOrder,
) -> impl Iterator<Item = Handle> + 'a {
    let mut out = out.into_iter().peekable();
    let mut inc = inc.into_iter().peekable();
    std::iter::from_fn(move || {
        match (out.peek(), inc.peek()) {
            (Some(a), Some(b)) if order.cmp(a.node, b.node).is_gt() => inc.next(),
            (Some(_), _) => out.next(),
            _ => inc.next(),
        }
        .map(|entry| entry.node)
    })
}

/// Whether the searches from the two nodes `ends` meet. The one from `ends[side]` follows the
/// lists `rows(side, x)` from a node `x`, except entries `y` for which `skips(side, x, y)` holds,
/// and goes on from the neighbors that `enters` accepts.
///
/// The next node is always one of the side that will have examined fewer entries after it, on a
/// tie one of the first. So neither side examines more entries than the other one has in reach.
/// Every entry examined costs one unit of `budget` and counts in `scanned`, successful or not; the
/// search stops at the first entry that meets the other side, and as soon as the budget is spent.
fn meet_by<'a, I: Iterator<Item = Handle>>(
    ends: [Handle; 2],
    rows: impl Fn(usize, Handle) -> [Neighbors<'a>; 2],
    entries: impl Fn([Neighbors<'a>; 2]) -> I,
    skips: impl Fn(usize, Handle, Handle) -> bool,
    mut enters: impl FnMut(Handle) -> bool,
    budget: &mut u64,
    scanned: &mut u64,
) -> Reach {
    let mut sides = ends.map(|end| Side {
        seen: Set::from_iter([end]),
        queue: VecDeque::from([end]),
        read: 0,
    });
    let ticker = Ticker::new();
    loop {
        ticker.tick();
        let mut after = [0; 2];
        for (i, side) in sides.iter().enumerate() {
            let Some(&x) = side.queue.front() else {
                return Reach::Disconnected;
            };
            let [a, b] = rows(i, x);
            after[i] = side.read + (a.len() + b.len()) as u64;
        }
        let next = usize::from(after[1] < after[0]);
        let [first, second] = &mut sides;
        let (side, other) = if next == 0 {
            (first, second)
        } else {
            (second, first)
        };
        let x = side.queue.pop_front().expect("a node is left");
        for y in entries(rows(next, x)) {
            if *budget == 0 {
                return Reach::OverBudget;
            }
            *budget -= 1;
            *scanned += 1;
            if skips(next, x, y) {
                continue;
            }
            if other.seen.contains(&y) {
                return Reach::Connected;
            }
            if !side.seen.contains(&y) && enters(y) {
                side.seen.insert(y);
                side.queue.push_back(y);
            }
        }
        side.read = after[next];
    }
}

impl Components {
    /// Builds the index (mode `Build`) with default options. Directed graphs are rejected with
    /// `RequiresUndirected` rather than guessing weak or strong connectivity (see
    /// [`Components::build_with`]).
    pub fn build(snapshot: &Snapshot) -> Result<Self> {
        Self::build_with(snapshot, ConnectivityOptions::default())
    }

    /// Builds the index (mode `Build`). Directed graphs require
    /// [`ConnectivityOptions::weak`].
    pub fn build_with(snapshot: &Snapshot, options: ConnectivityOptions) -> Result<Self> {
        if snapshot.is_directed() && !options.weak {
            return Err(Error::RequiresUndirected);
        }
        Ok(Self::full(
            snapshot,
            options,
            ConnectivityStats::new(UpdateMode::Build),
        ))
    }

    fn full(snapshot: &Snapshot, options: ConnectivityOptions, stats: ConnectivityStats) -> Self {
        with_slots!(snapshot.state(), slots => Self::full_in(slots, snapshot, options, stats))
    }

    fn full_in(
        slots: impl Slots,
        snapshot: &Snapshot,
        options: ConnectivityOptions,
        mut stats: ConnectivityStats,
    ) -> Self {
        let state = snapshot.state();
        let directed = snapshot.is_directed();
        let mut dense = slots.array(DsuEntry::vacant());
        let mut starts = Vec::new();
        let mut queue = VecDeque::new();
        let ticker = Ticker::new();
        for (h, _) in state.nodes.iter() {
            let root = h as Handle;
            if !dense[root].is_vacant() {
                continue;
            }
            starts.push(root);
            dense[root] = DsuEntry {
                parent: root,
                size: 1,
            };
            let mut size = 1u32;
            queue.push_back(root);
            while let Some(x) = queue.pop_front() {
                ticker.tick();
                stats.scanned_edges += for_each_neighbor(state, directed, x, |y| {
                    let slot = &mut dense[y];
                    if slot.is_vacant() {
                        *slot = DsuEntry {
                            parent: root,
                            size: 0,
                        };
                        size += 1;
                        queue.push_back(y);
                    }
                });
            }
            dense[root].size = size;
        }
        name_sets(&mut dense, snapshot);
        // The searches began at the smallest handles. Finds must not take other steps for that.
        for slot in 0..dense.values.len() {
            let e = dense.values[slot];
            if !e.is_vacant() && e.size == 0 {
                dense.values[slot].parent = dense[e.parent].parent;
            }
        }
        for &start in &starts {
            let size = std::mem::replace(&mut dense[start].size, 0);
            let first = dense[start].parent;
            dense[first].size = size;
        }
        Components {
            inner: Arc::new(ComponentsInner {
                snapshot: snapshot.clone(),
                options,
                dsu: dense.into_trie(),
                count: starts.len(),
                stats: Arc::new(stats),
            }),
        }
    }

    fn rebuild(&self, target: &Snapshot, mut stats: ConnectivityStats, reason: String) -> Self {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        Self::full(target, self.inner.options, stats)
    }

    /// Options this index was built with (inherited by [`Components::at`]).
    pub fn options(&self) -> ConnectivityOptions {
        self.inner.options
    }

    /// Update policy (see [`UpdatePolicy`]).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.options.policy
    }

    /// The same index with another update policy for future [`Components::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        Components {
            inner: Arc::new(ComponentsInner {
                snapshot: inner.snapshot.clone(),
                options: inner.options.with_policy(policy),
                dsu: inner.dsu.clone(),
                count: inner.count,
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
        let mut stats = ConnectivityStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        match self.policy() {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, false);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return Ok(self.rebuild(target, stats, reason));
                }
                let unions: Vec<_> = changes.arcs.keys().copied().collect();
                let order = IdOrder::new(target, unions.len());
                self.advance(target, &changes.added_nodes, &[], unions, order, stats)
            }
            UpdatePolicy::Dynamic => {
                let (nodes, edges) = compose(&path);
                stats.changed_edges = edges.len() as u64;
                let names = target.names();
                let directed = me.is_directed();
                // Which removal is checked first decides which one spends the budget or is named in
                // the reason.
                let order = IdOrder::new(target, edges.len());
                let (mut added, mut removed) = (Vec::new(), Vec::new());
                for (h, change) in nodes {
                    match change {
                        (false, true) => added.push(h),
                        (true, false) => removed.push(h),
                        _ => {}
                    }
                }
                order.sort(&mut removed);
                for &h in &removed {
                    // A node alone in its old component has no incident edge but a possible
                    // self-loop (which keeps it isolated); in a larger component it has one. The
                    // union-find answers without reading the adjacency.
                    let root = find(&self.inner.dsu, h, &mut stats.find_steps);
                    let size = self.inner.dsu.get(root as usize).map_or(1, |e| e.size);
                    if size > 1 {
                        let reason = format!("node {:?} with incident edges removed", names.get(h));
                        return Ok(self.rebuild(target, stats, reason));
                    }
                }
                let (mut unions, mut cut) = (Vec::new(), Vec::new());
                for ((u, v), change) in edges {
                    match change {
                        (None, Some(_)) => unions.push((u, v)),
                        (Some(_), None) if u != v => cut.push((u, v)),
                        _ => {}
                    }
                }
                order.sort_edges(&mut cut, directed);
                let state = target.state();
                let mut budget = budget((state.node_count() + state.edge_count) / 4, 1024);
                // Orientation does not matter: both sides follow the arcs in both directions.
                let rows = |_, x| {
                    let inc = if directed {
                        state.inc(x)
                    } else {
                        Neighbors::EMPTY
                    };
                    [state.out(x), inc]
                };
                let scanned = &mut stats.scanned_edges;
                for (u, v) in cut {
                    let ends = order.ends(u, v).into();
                    let (u, v) = (names.get(u), names.get(v));
                    match meet_by(
                        ends,
                        rows,
                        |rows| weak_neighbors(rows, &order),
                        |_, _, _| false,
                        |_| true,
                        &mut budget,
                        scanned,
                    ) {
                        Reach::Connected => stats.verified_removals += 1,
                        Reach::Disconnected => {
                            let reason =
                                format!("removing edge ({u:?}, {v:?}) disconnected its component");
                            return Ok(self.rebuild(target, stats, reason));
                        }
                        Reach::OverBudget => {
                            let reason = format!(
                                "reconnection search for edge ({u:?}, {v:?}) exceeded its budget"
                            );
                            return Ok(self.rebuild(target, stats, reason));
                        }
                    }
                }
                self.advance(target, &added, &removed, unions, order, stats)
            }
        }
    }

    fn advance(
        &self,
        target: &Snapshot,
        added: &[Handle],
        removed: &[Handle],
        mut unions: Vec<(Handle, Handle)>,
        order: IdOrder,
        mut stats: ConnectivityStats,
    ) -> Result<Self> {
        let mut dsu = self.inner.dsu.clone();
        let mut count = self.inner.count;
        let mut copies = CopyStats::default();
        let ticker = Ticker::new();
        for &h in removed {
            ticker.tick();
            // An isolated node is the root of its own singleton set; nothing points to it.
            dsu.set(h as usize, DsuEntry::vacant(), &mut copies);
            count -= 1;
            stats.removed_nodes += 1;
        }
        for &h in added {
            ticker.tick();
            dsu.set(h as usize, DsuEntry { parent: h, size: 1 }, &mut copies);
            count += 1;
            stats.added_nodes += 1;
        }
        order.sort_edges(&mut unions, target.is_directed());
        for (u, v) in unions {
            ticker.tick();
            let ru = find(&dsu, u, &mut stats.find_steps);
            let rv = find(&dsu, v, &mut stats.find_steps);
            if ru == rv {
                continue;
            }
            let (su, sv) = (
                dsu.get(ru as usize).unwrap().size,
                dsu.get(rv as usize).unwrap().size,
            );
            let (a, b) = (smallest(&dsu, ru), smallest(&dsu, rv));
            let by_id = order.cmp(a, b);
            let (big, small) = if sv.cmp(&su).then(by_id) == Ordering::Less {
                (ru, rv)
            } else {
                (rv, ru)
            };
            let merged = su
                .checked_add(sv)
                .ok_or(Error::Overflow("component size"))?;
            let first = if by_id == Ordering::Less { a } else { b };
            dsu.set(
                small as usize,
                DsuEntry {
                    parent: big,
                    size: 0,
                },
                &mut copies,
            );
            dsu.set(
                big as usize,
                DsuEntry {
                    parent: first,
                    size: merged,
                },
                &mut copies,
            );
            count -= 1;
            stats.unions += 1;
        }
        stats.copied_blocks = copies.copied + copies.created;
        Ok(Components {
            inner: Arc::new(ComponentsInner {
                snapshot: target.clone(),
                options: self.inner.options,
                dsu,
                count,
                stats: Arc::new(stats),
            }),
        })
    }

    /// Whether `u` and `v` are connected (a node is connected to itself). `NodeNotFound` if
    /// either is not in this version.
    pub fn connected(&self, u: &str, v: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (hu, hv) = (snap.resolve(u)?, snap.resolve(v)?);
        let mut steps = 0;
        Ok(find(&self.inner.dsu, hu, &mut steps) == find(&self.inner.dsu, hv, &mut steps))
    }

    /// Number of nodes in `u`'s component. `NodeNotFound` if `u` is not in this version.
    pub fn component_size(&self, u: &str) -> Result<usize> {
        let h = self.inner.snapshot.resolve(u)?;
        let root = find(&self.inner.dsu, h, &mut 0);
        Ok(self
            .inner
            .dsu
            .get(root as usize)
            .map_or(0, |e| e.size as usize))
    }

    /// The smallest node ID in `u`'s component, which names it: two nodes are connected exactly
    /// when they have the same representative. `NodeNotFound` if `u` is not in this version.
    pub fn representative(&self, u: &str) -> Result<Arc<str>> {
        let snap = &self.inner.snapshot;
        let root = find(&self.inner.dsu, snap.resolve(u)?, &mut 0);
        Ok(snap.names().arc(smallest(&self.inner.dsu, root)))
    }

    /// The nodes whose component has another name in `other`: `(node, old, new)`, by
    /// [`Components::representative`], for the nodes of both versions, sorted by ID. A component
    /// that takes in others or splits keeps its name for the nodes that stay with its smallest
    /// ID. The indexes may describe any two versions of one lineage (siblings included);
    /// `UnrelatedLineage` otherwise. Cost: the regions of the union-find that the indexes do not
    /// share (all of it when one was rebuilt), plus the smaller one of the two components of the
    /// changed nodes.
    ///
    /// ```
    /// use chronograph_core::{Graph, connectivity};
    ///
    /// let mut g = Graph::undirected();
    /// g.add_nodes(["a", "b", "c", "d"])?;
    /// g.add_edges([("a", "b", 1), ("c", "d", 1)])?;
    /// let before = connectivity(&g.commit("two components"))?;
    /// g.add_edge("b", "d", 1)?;
    /// let after = before.at(&g.commit("one component"))?;
    /// let change = |node: &str| (node.into(), "c".into(), "a".into());
    /// assert_eq!(before.diff(&after)?, [change("c"), change("d")]);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn diff(&self, other: &Components) -> Result<Vec<ValueChange<Arc<str>>>> {
        let (a, b) = (&self.inner, &other.inner);
        renamed((&a.snapshot, &a.dsu), (&b.snapshot, &b.dsu))
    }

    /// Every component as a sorted list of node IDs; components are ordered by their smallest
    /// ID. `O(n log n)`.
    pub fn components(&self) -> Vec<Vec<Arc<str>>> {
        let names = self.inner.snapshot.names();
        let state = self.inner.snapshot.state();
        let mut groups: std::collections::HashMap<Handle, Vec<Arc<str>>> =
            std::collections::HashMap::new();
        let ticker = Ticker::new();
        for (h, _) in self.inner.dsu.iter() {
            ticker.tick();
            let h = h as Handle;
            if state.contains(h) {
                let root = find(&self.inner.dsu, h, &mut 0);
                groups.entry(root).or_default().push(names.arc(h));
            }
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

    /// Number of connected components (isolated nodes count as components).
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
    pub fn stats(&self) -> &ConnectivityStats {
        &self.inner.stats
    }

    /// Diagnostic: union-find trie sharing with another index of the same lineage.
    pub fn storage_sharing(&self, other: &Components) -> SharingReport {
        let (leaves, shared_leaves) = self.inner.dsu.leaf_sharing(&other.inner.dsu);
        SharingReport {
            leaves,
            shared_leaves,
            buckets: 0,
            shared_buckets: 0,
            trie_nodes: self.inner.dsu.node_count(),
        }
    }
}

/// Builds a connectivity index with default options (alias of [`Components::build`]).
pub fn connectivity(snapshot: &Snapshot) -> Result<Components> {
    Components::build(snapshot)
}
