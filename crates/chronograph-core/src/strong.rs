//! Persistent strongly connected components of a directed graph, maintained across versions.
//!
//! The index is a persistent disjoint-set forest ([`crate::pvec`]) over node handles: union by
//! size and **no path compression** (queries never mutate shared state), so a find follows
//! `O(log n)` parent links. The root of every component also stores the member with the smallest
//! ID, which names the component ([`StrongComponents::representative`]), a *topological label* and
//! a label *span*: every arc between two different components goes from a smaller to a larger
//! label (the labels order the condensation topologically), and each component owns the label
//! interval `[label, label + span)`, disjoint from the interval of every other component.
//! Builds run Tarjan's algorithm and space labels `2^32` apart.
//!
//! Two more persistent structures, both kept per component with several nodes, make updates
//! local:
//!
//! * **Boundary lists**: the sorted members with an arc to another component, and those with an
//!   arc from one. A list may still hold members that lost such arcs since; a list that would
//!   exceed 4,096 members is dropped. Searches cross a component through its lists instead of
//!   walking its members.
//! * **Certificates**: for every member, its parent in an *out-tree* and in an *in-tree* rooted
//!   at one member (the tree root), with a level per tree. An out-parent `p` of `v` has an arc
//!   `p → v` and a lower out-level; an in-parent `q` of `v` has an arc `v → q` and a lower
//!   in-level. Following parents therefore always ends at the tree root: every member is
//!   reached from it and reaches it, so the component is strongly connected. Builds derive both
//!   trees from the Tarjan run that finds the component: out-parents are its depth-first tree
//!   arcs (levels: depth-first indices), in-parents the arcs behind the low links (levels: the
//!   low link, then the depth-first index reversed).
//!
//! **Arc insertions** (both policies) follow the ordered-search scheme of Pearce and Kelly and
//! of Haeupler et al. for incremental cycle detection and strong component maintenance. For a
//! new arc `x → y` between components `X` and `Y`:
//!
//! * `label(X) < label(Y)`: the order stays valid and no component changes (a path `Y ⇝ X`
//!   would contradict the order). `O(log n)`, plus the boundary lists of `X` and `Y`.
//! * otherwise, if `X` has no arc from another component (a source) or `Y` none to another
//!   component (a sink), no cycle can close through the arc. Every other arc out of `X` already
//!   leads above `X`, and every other arc into `Y` comes from below `Y`, so `X` moves into the
//!   lower half of `Y`'s label interval, or `Y` into the upper half of `X`'s, which keeps every
//!   arc ordered. The check reads adjacency until it meets another component: at most the
//!   arcs of the node, or of the listed members of a multi-node component.
//! * otherwise the index searches forward from `y` through components with labels at most
//!   `label(X)` (set `F`) and backward from `x` through components with labels at least
//!   `label(Y)` (set `B`). Every component on a path `Y ⇝ X` lies in that label range, so
//!   `X ∈ F` exactly when the arc closes a cycle; then `M = F ∩ B` (every component on such a
//!   path) merges into one component. The label/span pairs of `F ∪ B` are pooled and reassigned
//!   in order to `B \ M` (old relative order), `M`, then `F \ M` (old relative order). Members
//!   of `B` never move up and members of `F` never move down, which keeps every arc to or from
//!   the rest of the graph correctly ordered. Cost: the boundary arcs of the components of
//!   `F ∪ B` that have lists, and every arc of the others. A merged component has the combined
//!   boundary lists of its parts and no certificate. The searches of one update share a budget
//!   of `max(1024, (bound + m) / 4)` adjacency entries (`bound`: one past the largest node handle
//!   the target's history stored; `m`: its arcs), since a search step costs a few times a step
//!   of Tarjan's algorithm; past it, for insertions that close cycles through much of the graph,
//!   the index rebuilds with a recorded reason. Arcs whose label interval covers at least a
//!   quarter of the labels in use are processed first, and the searches of each may examine at
//!   most `max(1024, (bound + m) / 64)` entries: such an arc may close a cycle through a quarter
//!   of the graph, and an update whose cycles run through most of the graph has to rewrite the
//!   union-find entries of most nodes, which costs about as much as a rebuild, so it should
//!   rebuild after little work.
//!
//! **Removals** depend on the [`UpdatePolicy`]. `Conservative` (default) rebuilds on any node
//! or edge removal with a reason. `Dynamic` repairs them: an arc between two components never
//! changes the components (and keeps the order valid). For an arc `x → y` removed inside a
//! component `C` with a certificate, nothing is to be done when the arc is in neither tree;
//! when it is `y`'s out-tree arc, `y` takes another predecessor in `C` with a lower out-level
//! as its parent (and `x`, likewise, another successor with a lower in-level when the arc is
//! its in-tree arc). Only when no such neighbor exists, and for every removal inside a component
//! without a certificate, the index searches for another path `x ⇝ y` inside `C`
//! (bidirectional). Repairs and searches of one update share a second budget of the same size.
//! If every removed arc of `C` is covered this way, `C` stays strongly connected: by induction
//! over the levels, every member is still reached from the tree root and reaches it (a member
//! whose parent arc was bypassed is reached through the bypass from its old parent, whose level
//! is lower), or, without a certificate, any path through a removed arc can be rerouted. A
//! component that needed a search for a tree arc keeps no certificate.
//! Otherwise, and when a node of a multi-node component is removed, `C` is recomputed with
//! Tarjan's algorithm restricted to its members, which also gives every piece its certificate
//! and boundary lists; the pieces receive consecutive sub-intervals of `C`'s label interval in
//! topological order, so the order of the whole graph stays valid.
//! Recomputing components that hold more than half of the target's live nodes (not of its
//! handle bound), an exhausted label interval or work over budget rebuilds with a recorded
//! reason.
//!
//! Partitions are unique, so every incremental result equals a fresh build: the same
//! components, counts, acyclicity and reachability answers. Labels, lists and certificates are
//! internal.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, OnceLock};

use crate::diff::{ValueChange, compose};
use crate::dsu::{SetSlot, find, name_sets, renamed, smallest};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::symbols::{Handle, NO_HANDLE, NamesView};
use crate::version::{VersionId, descendant_path};

/// Label distance between consecutive components after a build (and the span of each).
const GAP: u64 = 1 << 32;

/// Longest boundary list a component keeps; a longer one is dropped, and searches then walk the
/// component node by node.
const BOUNDARY_CAP: usize = 4096;

/// Depth-first index of a node a scan has not reached.
const UNVISITED: u32 = u32::MAX;

/// Multiply-rotate hasher (the step of FxHash) for the sets and maps of handles that updates
/// build. Handles are dense integers that the lineage assigns in interning order, so no input
/// chooses colliding keys, and these collections only answer membership and lookups: their
/// iteration order never reaches a result or a counter.
#[derive(Default, Clone, Copy)]
struct HandleHasher(u64);

impl HandleHasher {
    #[inline]
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for HandleHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.add(u64::from(b));
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }
}

type Set<T> = HashSet<T, BuildHasherDefault<HandleHasher>>;
type Map<K, V> = HashMap<K, V, BuildHasherDefault<HandleHasher>>;

/// One node of the disjoint-set forest. `size`, `label` and `span` are meaningful for roots
/// only and `0` elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    /// The parent; at a root, the member with the smallest ID.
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

    /// The root of a component of `size` nodes, `smallest` the one with the smallest ID.
    fn root(smallest: Handle, size: u32, label: u64, span: u64) -> Self {
        Entry {
            parent: smallest,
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

impl SetSlot for Entry {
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

/// Certificate entry of a member of a multi-node component: its parents and levels in the
/// component's out-tree and in-tree (see the module documentation). The tree root has no
/// parents. A component has a certificate exactly when the slot of its union-find root is
/// occupied; the slots of members of other components are ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tree {
    /// Tail of the out-tree arc into this member.
    out_parent: Handle,
    /// Head of the in-tree arc out of this member.
    in_parent: Handle,
    out_level: u32,
    in_level: u64,
}

impl Tree {
    fn root(index: u32) -> Self {
        Tree {
            out_parent: NO_HANDLE,
            in_parent: NO_HANDLE,
            out_level: index,
            in_level: u64::from(index) << 32,
        }
    }
}

impl Slot for Tree {
    #[inline]
    fn vacant() -> Self {
        Tree {
            out_parent: NO_HANDLE,
            in_parent: NO_HANDLE,
            out_level: 0,
            in_level: u64::MAX,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.in_level == u64::MAX
    }
}

/// Sorted members of one component (a boundary list).
type List = Arc<[Handle]>;

fn empty_list() -> List {
    static EMPTY: OnceLock<List> = OnceLock::new();
    EMPTY.get_or_init(|| Arc::from(Vec::new())).clone()
}

/// A boundary list of `members`, or `None` past the cap.
fn list_of(mut members: Vec<Handle>) -> Option<List> {
    if members.len() > BOUNDARY_CAP {
        return None;
    }
    if members.is_empty() {
        return Some(empty_list());
    }
    members.sort_unstable();
    members.dedup();
    Some(members.into())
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
    /// Adjacency entries examined: Tarjan runs, ordered searches, certificate repairs,
    /// reconnection searches, boundary-list upkeep and membership walks.
    pub scanned_edges: u64,
    /// Nodes added as singleton components (incremental only).
    pub added_nodes: u64,
    /// Nodes removed (dynamic policy only).
    pub removed_nodes: u64,
    /// Inserted arcs that already respected the topological order (no search needed).
    pub ordered_insertions: u64,
    /// Inserted arcs against the topological order: reordered by the forward and backward
    /// searches, or, when one end's component is a source or a sink, by moving it next to the
    /// other end.
    pub searched_insertions: u64,
    /// Components absorbed into another component by cycle-closing insertions.
    pub merged_components: u64,
    /// Components whose topological label changed while reordering.
    pub relabelled_components: u64,
    /// Removed arcs inside a component shown to keep it strongly connected, by its certificate
    /// or by a bypass search (dynamic policy).
    pub verified_removals: u64,
    /// Certificate-tree arcs among those removals replaced by another arc of the component (one
    /// per tree that held the arc; dynamic policy).
    pub tree_repairs: u64,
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
            tree_repairs: 0,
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
    /// Certificates by member.
    trees: PVec<Tree>,
    /// Boundary lists by component root: members with an arc to another component (`exits`)
    /// and from one (`entries`). Absent for single nodes and dropped lists.
    exits: PVec<Option<List>>,
    entries: PVec<Option<List>>,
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

fn root_entry(dsu: &PVec<Entry>, root: Handle) -> Entry {
    *dsu.get(root as usize).expect("component root present")
}

/// Per-node state of [`scan`].
#[derive(Clone, Copy)]
struct Mark {
    index: u32,
    /// Low link so far and the out-neighbor it was found through.
    low: u32,
    next: Handle,
    /// Depth-first parent.
    parent: Handle,
    on_stack: bool,
    /// Whether an arc to (`exit`) or from (`entry`) another component was seen.
    exit: bool,
    entry: bool,
}

impl Mark {
    const UNVISITED: Mark = Mark {
        index: UNVISITED,
        low: 0,
        next: NO_HANDLE,
        parent: NO_HANDLE,
        on_stack: false,
        exit: false,
        entry: false,
    };

    fn new(index: u32, parent: Handle) -> Self {
        Mark {
            index,
            low: index,
            next: NO_HANDLE,
            parent,
            on_stack: true,
            exit: false,
            entry: false,
        }
    }

    fn offer(&mut self, low: u32, next: Handle) {
        if low < self.low {
            (self.low, self.next) = (low, next);
        }
    }

    /// Certificate entry of a member of a multi-node component; `first`: the member the scan
    /// entered the component by, which becomes the tree root. The in-level is the low link, then
    /// the depth-first index reversed: an in-parent is either a node still on the stack whose
    /// index is the low link (so its own low link is lower, or it is the tree root) or a tree
    /// child with the same low link and a larger index.
    fn tree(&self, first: bool) -> Tree {
        if first {
            return Tree::root(self.index);
        }
        Tree {
            out_parent: self.parent,
            in_parent: self.next,
            out_level: self.index,
            in_level: (u64::from(self.low) << 32) | u64::from(UNVISITED - self.index),
        }
    }
}

/// Storage of [`Mark`]s.
trait Marks {
    fn get(&self, h: Handle) -> Option<&Mark>;
    fn get_mut(&mut self, h: Handle) -> Option<&mut Mark>;
    fn insert(&mut self, h: Handle, mark: Mark);
}

/// Marks in a dense array (whole-graph scans).
struct DenseMarks(Vec<Mark>);

impl Marks for DenseMarks {
    #[inline]
    fn get(&self, h: Handle) -> Option<&Mark> {
        self.0.get(h as usize).filter(|m| m.index != UNVISITED)
    }
    #[inline]
    fn get_mut(&mut self, h: Handle) -> Option<&mut Mark> {
        self.0.get_mut(h as usize).filter(|m| m.index != UNVISITED)
    }
    #[inline]
    fn insert(&mut self, h: Handle, mark: Mark) {
        self.0[h as usize] = mark;
    }
}

/// Marks in a hash map (scans of one component).
#[derive(Default)]
struct SparseMarks(Map<Handle, Mark>);

impl Marks for SparseMarks {
    fn get(&self, h: Handle) -> Option<&Mark> {
        self.0.get(&h)
    }
    fn get_mut(&mut self, h: Handle) -> Option<&mut Mark> {
        self.0.get_mut(&h)
    }
    fn insert(&mut self, h: Handle, mark: Mark) {
        self.0.insert(h, mark);
    }
}

/// How [`scan`] treats an arc.
enum Step {
    /// An arc inside the scanned region.
    Follow,
    /// An arc to a node outside the region: its tail has an arc to another component.
    Exit,
    /// An arc the scan must not see (an insertion not processed yet).
    Hide,
}

/// Tarjan's algorithm (explicit stack, no recursion) over the nodes reachable from `roots`
/// through the arcs `step` follows. Returns the components in reverse topological order (a
/// component is emitted before every component with an arc into it); each ends with the member
/// the search entered it by. The marks then hold, per node, its depth-first parent and index
/// (out-tree parent and level), its low link and the out-neighbor it was found through (in-tree
/// parent and level), and whether it has an arc to or from another component. `scanned` counts
/// adjacency entries examined, `loops` self-loops seen.
fn scan<M: Marks>(
    state: &GraphState,
    roots: impl IntoIterator<Item = Handle>,
    mut step: impl FnMut(Handle, Handle) -> Step,
    marks: &mut M,
    scanned: &mut u64,
    loops: &mut usize,
) -> Vec<Vec<Handle>> {
    fn at<M: Marks>(marks: &mut M, h: Handle) -> &mut Mark {
        marks.get_mut(h).expect("node visited by the scan")
    }
    let mut stack: Vec<Handle> = Vec::new();
    let mut next_index = 0u32;
    let mut out = Vec::new();
    // Call frames: (node, position of the next neighbor to visit).
    let mut frames: Vec<(Handle, usize)> = Vec::new();
    for root in roots {
        if marks.get(root).is_some() {
            continue;
        }
        marks.insert(root, Mark::new(next_index, NO_HANDLE));
        next_index += 1;
        stack.push(root);
        frames.push((root, 0));
        while let Some(&mut (v, ref mut pos)) = frames.last_mut() {
            if let Some(a) = state.out(v).get(*pos) {
                *pos += 1;
                *scanned += 1;
                let w = a.node;
                if w == v {
                    *loops += 1;
                    continue;
                }
                match step(v, w) {
                    Step::Hide => continue,
                    Step::Exit => {
                        at(marks, v).exit = true;
                        continue;
                    }
                    Step::Follow => {}
                }
                match marks.get(w).map(|m| (m.index, m.on_stack)) {
                    None => {
                        marks.insert(w, Mark::new(next_index, v));
                        next_index += 1;
                        stack.push(w);
                        frames.push((w, 0));
                    }
                    // Still on the stack: in v's component.
                    Some((index, true)) => at(marks, v).offer(index, w),
                    // Its component is complete: another one.
                    Some((_, false)) => {
                        at(marks, v).exit = true;
                        at(marks, w).entry = true;
                    }
                }
                continue;
            }
            frames.pop();
            let m = *at(marks, v);
            let parent = frames.last().map(|&(p, _)| p);
            if m.low == m.index {
                if let Some(p) = parent {
                    at(marks, p).exit = true;
                    at(marks, v).entry = true;
                }
                let mut comp = Vec::new();
                loop {
                    let w = stack.pop().expect("Tarjan stack holds the component");
                    at(marks, w).on_stack = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                out.push(comp);
            } else if let Some(p) = parent {
                at(marks, p).offer(m.low, v);
            }
        }
    }
    out
}

/// Boundary lists (exits, entries) of a component found by [`scan`].
fn boundary(comp: &[Handle], marks: &impl Marks) -> (Option<List>, Option<List>) {
    let flagged = |f: fn(&Mark) -> bool| {
        list_of(
            comp.iter()
                .copied()
                .filter(|&h| marks.get(h).is_some_and(f))
                .collect(),
        )
    };
    (flagged(|m| m.exit), flagged(|m| m.entry))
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
    names: NamesView,
    dsu: PVec<Entry>,
    trees: PVec<Tree>,
    exits: PVec<Option<List>>,
    entries: PVec<Option<List>>,
    copies: CopyStats,
    stats: StrongStats,
    count: usize,
    nontrivial: usize,
    self_loops: usize,
    next_label: u64,
    /// Inserted arcs not processed yet: invisible to every search, so each step works on the
    /// graph "old version, minus removals, plus the insertions processed so far".
    pending: Set<(Handle, Handle)>,
    /// Adjacency entries the ordered searches of inserted arcs may still scan.
    search_budget: u64,
    /// What the searches of one *wide* inserted arc may scan (see [`Cx::insertion_order`]).
    wide_budget: u64,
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

    /// The handle with the smallest ID.
    fn first_by_id(&self, handles: impl Iterator<Item = Handle>) -> Handle {
        handles
            .min_by(|&a, &b| self.names.get(a).cmp(self.names.get(b)))
            .expect("components are nonempty")
    }

    fn tree(&self, h: Handle) -> Tree {
        self.trees
            .get(h as usize)
            .copied()
            .unwrap_or_else(Tree::vacant)
    }

    fn set_tree(&mut self, h: Handle, t: Tree) {
        self.trees.set(h as usize, t, &mut self.copies);
    }

    /// Boundary list of the component rooted at `root`: exits or entries.
    fn list(&self, root: Handle, exits: bool) -> Option<List> {
        let lists = if exits { &self.exits } else { &self.entries };
        lists.get(root as usize).cloned().flatten()
    }

    fn set_list(&mut self, root: Handle, exits: bool, list: Option<List>) {
        let lists = if exits {
            &mut self.exits
        } else {
            &mut self.entries
        };
        lists.set(root as usize, list, &mut self.copies);
    }

    /// Removals of the dynamic policy. Returns a rebuild reason when the repair would cost about
    /// as much as a rebuild.
    fn remove(&mut self, ops: &Ops) -> Result<Option<String>> {
        let removed: Set<Handle> = ops.removed_nodes.iter().copied().collect();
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
        let names = self.names.clone();
        let mut budget = ((self.state.bound + self.state.edge_count) / 4).max(1024) as u64;
        // Components whose certificate needed a bypass search.
        let mut bypassed = BTreeSet::new();
        for (x, y, root) in checks {
            if recompute.contains(&root) {
                continue;
            }
            if self.trees.get(root as usize).is_some() {
                match self.repair(x, y, root, &mut budget) {
                    Some(true) => {
                        self.stats.verified_removals += 1;
                        continue;
                    }
                    Some(false) => {
                        bypassed.insert(root);
                    }
                    None => {
                        return Ok(Some(format!(
                            "certificate repairs for the removal of ({:?}, {:?}) exceeded their \
                             budget",
                            names.get(x),
                            names.get(y)
                        )));
                    }
                }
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
        for root in bypassed {
            if !recompute.contains(&root) {
                self.set_tree(root, Tree::vacant());
            }
        }
        for r in singletons {
            self.set(r, Entry::vacant());
            self.set_tree(r, Tree::vacant());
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

    /// Covers the removal of `x → y` inside the old component `root` with its certificate:
    /// `Some(true)` when the arc was in neither tree, or each tree that held it found another
    /// parent; `Some(false)` when one did not; `None` once the budget is spent.
    fn repair(&mut self, x: Handle, y: Handle, root: Handle, budget: &mut u64) -> Option<bool> {
        let mut covered = true;
        let ty = self.tree(y);
        if ty.out_parent == x {
            match self.reparent(y, root, false, u64::from(ty.out_level), budget)? {
                Some(w) => {
                    self.set_tree(
                        y,
                        Tree {
                            out_parent: w,
                            ..ty
                        },
                    );
                    self.stats.tree_repairs += 1;
                }
                None => covered = false,
            }
        }
        let tx = self.tree(x);
        if tx.in_parent == y {
            match self.reparent(x, root, true, tx.in_level, budget)? {
                Some(w) => {
                    self.set_tree(x, Tree { in_parent: w, ..tx });
                    self.stats.tree_repairs += 1;
                }
                None => covered = false,
            }
        }
        Some(covered)
    }

    /// Another parent for `z`, a member of the old component `root`: a member with a level
    /// below `level` joined to `z` by an arc that is not pending, among `z`'s successors
    /// (in-tree) or predecessors (out-tree). Each entry examined costs one budget unit and
    /// counts as scanned; `None` once the budget is spent.
    fn reparent(
        &mut self,
        z: Handle,
        root: Handle,
        in_tree: bool,
        level: u64,
        budget: &mut u64,
    ) -> Option<Option<Handle>> {
        let state = self.state;
        let adj = if in_tree { state.out(z) } else { state.inc(z) };
        for a in adj {
            *budget = budget.checked_sub(1)?;
            self.stats.scanned_edges += 1;
            let w = a.node;
            let arc = if in_tree { (z, w) } else { (w, z) };
            if w == z || self.pending.contains(&arc) {
                continue;
            }
            let t = self.tree(w);
            let lw = if in_tree {
                t.in_level
            } else {
                u64::from(t.out_level)
            };
            if lw < level && self.find_old(w) == root {
                return Some(Some(w));
            }
        }
        Some(None)
    }

    /// Whether another path `x ⇝ y` exists inside the old component `root` of the graph without
    /// the removed arcs and without the pending insertions: bidirectional BFS growing the
    /// smaller frontier. Each adjacency entry examined costs one budget unit and counts as
    /// scanned; the search stops at the first entry meeting the other side, or when the budget
    /// is spent.
    fn reconnects(&mut self, x: Handle, y: Handle, root: Handle, budget: &mut u64) -> Reach {
        let mut seen: [Set<Handle>; 2] = [[x].into_iter().collect(), [y].into_iter().collect()];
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
    /// interval in topological order, each with its certificate and boundary lists.
    fn recompute(&mut self, root: Handle, removed: &Set<Handle>) -> Option<String> {
        let old_state = self.old.snapshot.state();
        let mut members = vec![root];
        let mut seen: Set<Handle> = [root].into_iter().collect();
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
        let live: Set<Handle> = members
            .iter()
            .copied()
            .filter(|h| !removed.contains(h))
            .collect();
        let pending = &self.pending;
        let mut marks = SparseMarks::default();
        let mut scanned = 0;
        let pieces = scan(
            self.state,
            members.iter().copied().filter(|h| live.contains(h)),
            |a, b| {
                if pending.contains(&(a, b)) {
                    Step::Hide
                } else if live.contains(&b) {
                    Step::Follow
                } else {
                    Step::Exit
                }
            },
            &mut marks,
            &mut scanned,
            &mut 0,
        );
        self.stats.scanned_edges += scanned;
        // Arcs from other components into the old component: its entry list, if it kept one.
        let entries = self.list(root, false);
        if let Some(list) = &entries {
            for &h in list.iter() {
                if let Some(m) = marks.get_mut(h) {
                    m.entry = true;
                }
            }
        }
        let k = pieces.len() as u64;
        let sub = old.span.checked_div(k).unwrap_or(0);
        if k > 0 && sub == 0 {
            return Some(format!(
                "topological label interval exhausted after {k} pieces of a split component"
            ));
        }
        self.set_list(root, true, None);
        self.set_list(root, false, None);
        for &h in &members {
            if removed.contains(&h) {
                self.set(h, Entry::vacant());
                self.set_tree(h, Tree::vacant());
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
            let first = self.first_by_id(piece.iter().copied());
            self.set(proot, Entry::root(first, piece.len() as u32, label, sub));
            if piece.len() > 1 {
                self.nontrivial += 1;
                let first = *piece.last().expect("components are nonempty");
                for &h in piece {
                    let t = marks.get(h).expect("scanned member").tree(h == first);
                    self.set_tree(h, t);
                }
                let (out, inc) = boundary(piece, &marks);
                self.set_list(proot, true, out);
                self.set_list(proot, false, inc.filter(|_| entries.is_some()));
            } else {
                self.set_tree(proot, Tree::vacant());
            }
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
    /// once the search budget is spent. A component with a boundary list is crossed once,
    /// through the list; the others node by node.
    fn region(
        &mut self,
        start: Handle,
        forward: bool,
        lo: u64,
        hi: u64,
    ) -> Option<BTreeMap<Handle, Entry>> {
        let state = self.state;
        let mut found = BTreeMap::new();
        let mut seen: Set<Handle> = [start].into_iter().collect();
        let mut stack = vec![start];
        let mut expand = Vec::new();
        while let Some(z) = stack.pop() {
            let root = self.find(z);
            let e = root_entry(&self.dsu, root);
            if e.label < lo || e.label > hi {
                continue;
            }
            let first = found.insert(root, e).is_none();
            expand.clear();
            match self.list(root, forward) {
                Some(list) if first => expand.extend(list.iter().copied()),
                Some(_) => continue,
                None => expand.push(z),
            }
            for &m in &expand {
                let adj = if forward { state.out(m) } else { state.inc(m) };
                // The whole list is reserved first: one the budget cannot cover is not counted.
                self.search_budget = self.search_budget.checked_sub(adj.len() as u64)?;
                self.stats.scanned_edges += adj.len() as u64;
                for a in adj {
                    let w = a.node;
                    let arc = if forward { (m, w) } else { (w, m) };
                    if !self.pending.contains(&arc) && seen.insert(w) {
                        stack.push(w);
                    }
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
            self.note_arc(x, rx, y, ry);
            return Ok(None);
        }
        self.stats.searched_insertions += 1;
        if self.move_end(rx, ex, ry, ey) {
            self.note_arc(x, rx, y, ry);
            return Ok(None);
        }
        let (lo, hi) = (ey.label, ex.label);
        // An arc across a wide label interval may close a cycle through much of the graph: its
        // searches get the smaller budget, so that such an update rebuilds after little work.
        let total = self.search_budget;
        let wide = self.is_wide(lo, hi) && self.wide_budget < total;
        if wide {
            self.search_budget = self.wide_budget;
        }
        let regions = self
            .region(y, true, lo, hi)
            .and_then(|f| Some((f, self.region(x, false, lo, hi)?)));
        let Some((forward, backward)) = regions else {
            return Ok(Some(if wide {
                "ordered searches for an inserted arc across at least a quarter of the \
                 topological order exceeded their budget (a sixty-fourth of the graph)"
                    .to_string()
            } else {
                "ordered searches for inserted arcs exceeded their budget (a quarter of the graph)"
                    .to_string()
            }));
        };
        if wide {
            self.search_budget = total - (self.wide_budget - self.search_budget);
        }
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
        let in_merge: Set<Handle> = merged.iter().map(|&(r, _)| r).collect();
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
        if !cycle {
            self.note_arc(x, rx, y, ry);
        }
        Ok(None)
    }

    /// Whether the component rooted at `root` has a neighbor outside itself along an arc that is
    /// not pending: a successor (`forward`) or a predecessor. Reads the adjacency of the node, or
    /// of the members on the matching boundary list, until it finds one, one budget unit per
    /// entry; `None` without that list or once the search budget is spent.
    fn has_outside(&mut self, root: Handle, forward: bool) -> Option<bool> {
        if root_entry(&self.dsu, root).size == 1 {
            return self.leaves(root, root, forward);
        }
        let list = self.list(root, forward)?;
        for &m in list.iter() {
            if self.leaves(m, root, forward)? {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Whether the member `m` of the component rooted at `root` has an arc (not pending) to
    /// (`forward`) or from another component.
    fn leaves(&mut self, m: Handle, root: Handle, forward: bool) -> Option<bool> {
        let state = self.state;
        let adj = if forward { state.out(m) } else { state.inc(m) };
        for a in adj {
            self.search_budget = self.search_budget.checked_sub(1)?;
            self.stats.scanned_edges += 1;
            let arc = if forward { (m, a.node) } else { (a.node, m) };
            if !self.pending.contains(&arc) && self.find(a.node) != root {
                return Some(true);
            }
        }
        Some(false)
    }

    /// Reorders the processed back arc `x → y` (components rooted at `rx` and `ry`, with root
    /// entries `ex` and `ey`) without a search when no cycle can close through it. Every other
    /// processed arc out of `X` leads above `label(X)`, and every other one into `Y` comes from
    /// below `label(Y)`. So if no arc enters `X` from another component (a source), `X` moves into
    /// the lower half of `Y`'s label interval, below all its successors; if none leaves `Y` (a
    /// sink), `Y` moves into the upper half of `X`'s interval, above all its predecessors. Both
    /// halves stay inside the split interval, so every other arc keeps its order. `false` when
    /// neither end qualifies, a needed boundary list is missing or the interval to split has one
    /// label.
    fn move_end(&mut self, rx: Handle, ex: Entry, ry: Handle, ey: Entry) -> bool {
        if ey.span >= 2 && self.has_outside(rx, false) == Some(false) {
            let half = ey.span / 2;
            self.relabel(rx, ex, ey.label, half);
            self.relabel(ry, ey, ey.label + half, ey.span - half);
            return true;
        }
        if ex.span >= 2 && self.has_outside(ry, true) == Some(false) {
            let half = ex.span / 2;
            self.relabel(rx, ex, ex.label, ex.span - half);
            self.relabel(ry, ey, ex.label + ex.span - half, half);
            return true;
        }
        false
    }

    /// Whether the label interval `[lo, hi]` of a searched arc covers at least a quarter of the
    /// labels in use (`[0, next_label)`): with components spread over the order, the arc may
    /// close a cycle through a quarter of the graph.
    fn is_wide(&self, lo: u64, hi: u64) -> bool {
        hi - lo >= self.next_label / 4
    }

    /// Processing order of the inserted arcs: those that need a search across a wide label
    /// interval in the current order come first, widest first (so that an update whose cycles
    /// run through much of the graph spends little before rebuilding), then the others in handle
    /// order.
    fn insertion_order(&mut self, arcs: &[(Handle, Handle)]) -> Vec<(Handle, Handle)> {
        let mut wide = Vec::new();
        let mut rest = Vec::with_capacity(arcs.len());
        for &(x, y) in arcs {
            if x != y {
                let (rx, ry) = (self.find(x), self.find(y));
                let (lx, ly) = (
                    root_entry(&self.dsu, rx).label,
                    root_entry(&self.dsu, ry).label,
                );
                if lx > ly && self.is_wide(ly, lx) {
                    wide.push((std::cmp::Reverse(lx - ly), x, y));
                    continue;
                }
            }
            rest.push((x, y));
        }
        wide.sort_unstable();
        wide.into_iter()
            .map(|(_, x, y)| (x, y))
            .chain(rest)
            .collect()
    }

    /// Records the processed arc `x → y`, between the components rooted at `rx` and `ry`, in
    /// their boundary lists.
    fn note_arc(&mut self, x: Handle, rx: Handle, y: Handle, ry: Handle) {
        self.add_to_list(rx, true, x);
        self.add_to_list(ry, false, y);
    }

    fn add_to_list(&mut self, root: Handle, exits: bool, h: Handle) {
        let Some(list) = self.list(root, exits) else {
            return;
        };
        let Err(at) = list.binary_search(&h) else {
            return;
        };
        let grown = (list.len() < BOUNDARY_CAP).then(|| {
            let mut v = Vec::with_capacity(list.len() + 1);
            v.extend_from_slice(&list[..at]);
            v.push(h);
            v.extend_from_slice(&list[at..]);
            List::from(v)
        });
        self.set_list(root, exits, grown);
    }

    fn relabel(&mut self, root: Handle, e: Entry, label: u64, span: u64) {
        if (e.label, e.span) != (label, span) {
            self.set(root, Entry { label, span, ..e });
            self.stats.relabelled_components += 1;
        }
    }

    /// Merges the components `merged` (roots with their entries) into one component with the
    /// given label interval: union by size, ties to the smallest handle. The merged component
    /// has no certificate and the combined boundary lists of its parts.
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
        let first = self.first_by_id(merged.iter().map(|(_, e)| e.parent));
        self.set(new_root, Entry::root(first, total, label, span));
        self.count -= merged.len() - 1;
        self.nontrivial += 1;
        self.stats.merged_components += merged.len() as u64 - 1;
        self.set_tree(new_root, Tree::vacant());
        let exits = self.merged_list(merged, new_root, true);
        let entries = self.merged_list(merged, new_root, false);
        for &(r, _) in merged {
            if r != new_root {
                self.set_list(r, true, None);
                self.set_list(r, false, None);
            }
        }
        self.set_list(new_root, true, exits);
        self.set_list(new_root, false, entries);
        Ok(())
    }

    /// Boundary list of the component just merged under `root` from `parts` (their old roots
    /// and entries): the listed members of the parts, and the parts that are single nodes, that
    /// still have an arc (not pending) leaving the merged component in the direction asked for.
    /// `None` when a part kept no list or the result exceeds the cap.
    fn merged_list(
        &mut self,
        parts: &[(Handle, Entry)],
        root: Handle,
        exits: bool,
    ) -> Option<List> {
        let mut candidates = Vec::new();
        for &(r, e) in parts {
            if e.size == 1 {
                candidates.push(r);
            } else {
                candidates.extend(self.list(r, exits)?.iter().copied());
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let state = self.state;
        let mut kept = Vec::new();
        for c in candidates {
            let adj = if exits { state.out(c) } else { state.inc(c) };
            for a in adj {
                self.stats.scanned_edges += 1;
                let w = a.node;
                let arc = if exits { (c, w) } else { (w, c) };
                if w != c && !self.pending.contains(&arc) && self.find(w) != root {
                    kept.push(c);
                    break;
                }
            }
        }
        list_of(kept)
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
        let mut marks = DenseMarks(vec![Mark::UNVISITED; state.bound]);
        let mut self_loops = 0;
        let roots = state.nodes.iter().map(|(h, _)| h as Handle);
        let comps = scan(
            state,
            roots,
            |_, _| Step::Follow,
            &mut marks,
            &mut stats.scanned_edges,
            &mut self_loops,
        );
        let c = comps.len();
        let mut dense = vec![Entry::vacant(); state.bound];
        let mut trees = vec![Tree::vacant(); state.bound];
        let (mut exits, mut entries) = (PVec::new(), PVec::new());
        let mut copies = CopyStats::default();
        let mut nontrivial = 0;
        // Tarjan emits sinks first: the i-th component gets the (c - 1 - i)-th label.
        for (i, comp) in comps.iter().enumerate() {
            let root = *comp.iter().min().expect("components are nonempty");
            for &h in comp {
                dense[h as usize] = Entry::member(root);
            }
            let label = (c - 1 - i) as u64 * GAP;
            // `name_sets` replaces the root by the member with the smallest ID.
            dense[root as usize] = Entry::root(root, comp.len() as u32, label, GAP);
            if comp.len() > 1 {
                nontrivial += 1;
                let first = *comp.last().expect("components are nonempty");
                for &h in comp {
                    trees[h as usize] = marks.0[h as usize].tree(h == first);
                }
                let (out, inc) = boundary(comp, &marks);
                exits.set(root as usize, out, &mut copies);
                entries.set(root as usize, inc, &mut copies);
            }
        }
        name_sets(&mut dense, snapshot);
        StrongComponents {
            inner: Arc::new(StrongInner {
                snapshot: snapshot.clone(),
                policy,
                dsu: PVec::from_dense(&dense),
                trees: PVec::from_dense(&trees),
                exits,
                entries,
                count: c,
                nontrivial,
                self_loops,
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
                trees: inner.trees.clone(),
                exits: inner.exits.clone(),
                entries: inner.entries.clone(),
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
            names: target.names(),
            dsu: old.dsu.clone(),
            trees: old.trees.clone(),
            exits: old.exits.clone(),
            entries: old.entries.clone(),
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
            wide_budget: ((target.state().bound + target.state().edge_count) / 64).max(1024) as u64,
        };
        if let Some(reason) = cx.remove(&ops)? {
            return Ok(self.rebuild(target, cx.stats, reason));
        }
        for &h in &ops.added_nodes {
            if let Some(reason) = cx.add_node(h) {
                return Ok(self.rebuild(target, cx.stats, reason));
            }
        }
        for (x, y) in cx.insertion_order(&ops.inserted_arcs) {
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
                trees: cx.trees,
                exits: cx.exits,
                entries: cx.entries,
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

    /// The smallest node ID in `u`'s component, which names it: two nodes are strongly connected
    /// exactly when they have the same representative. `NodeNotFound` if missing.
    pub fn representative(&self, u: &str) -> Result<Arc<str>> {
        let snap = &self.inner.snapshot;
        let root = find(&self.inner.dsu, snap.resolve(u)?, &mut 0);
        Ok(snap.names().arc(smallest(&self.inner.dsu, root)))
    }

    /// The nodes whose component has another name in `other`: `(node, old, new)`, by
    /// [`StrongComponents::representative`], for the nodes of both versions, sorted by ID. The
    /// contract and the cost are those of [`crate::Components::diff`]; changes of the topological
    /// order only are skipped.
    ///
    /// ```
    /// use chronograph_core::{Graph, StrongComponents};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["a", "b", "c"])?;
    /// g.add_edges([("a", "b", 1), ("b", "c", 1)])?;
    /// let chain = StrongComponents::build(&g.commit("chain"))?;
    /// g.add_edge("b", "a", 1)?;
    /// let cycle = chain.at(&g.commit("cycle"))?;
    /// assert_eq!(chain.diff(&cycle)?, [("b".into(), "b".into(), "a".into())]);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn diff(&self, other: &StrongComponents) -> Result<Vec<ValueChange<Arc<str>>>> {
        let (a, b) = (&self.inner, &other.inner);
        renamed((&a.snapshot, &a.dsu), (&b.snapshot, &b.dsu))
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

    /// Whether the component of `u` keeps a certificate (tests).
    #[cfg(test)]
    pub(crate) fn certified(&self, u: &str) -> bool {
        let h = self.inner.snapshot.resolve(u).expect("node in the version");
        let root = find(&self.inner.dsu, h, &mut 0);
        self.inner.trees.get(root as usize).is_some()
    }

    /// Checks the internal invariants against the indexed version (tests): labels order every
    /// arc between components, label intervals are nonempty and disjoint, sizes, smallest members
    /// and counts match, certificates are valid out- and in-trees, and boundary lists hold every
    /// member with an arc to or from another component.
    #[cfg(test)]
    pub(crate) fn check_invariants(&self) -> std::result::Result<(), String> {
        let inner = &*self.inner;
        let dsu = &inner.dsu;
        let state = inner.snapshot.state();
        let mut steps = 0;
        let mut intervals = Vec::new();
        let mut members: HashMap<Handle, Vec<Handle>> = HashMap::new();
        let arc = |u: Handle, v: Handle| state.out(u).iter().any(|a| a.node == v);
        for (h, e) in dsu.iter() {
            let h = h as Handle;
            if !state.contains(h) {
                return Err(format!("handle {h} indexed but not in the version"));
            }
            if e.size > 0 {
                if e.span == 0 {
                    return Err(format!("component {h} has an empty label interval"));
                }
                intervals.push((e.label, e.span));
            }
            let ru = find(dsu, h, &mut steps);
            members.entry(ru).or_default().push(h);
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
        let names = inner.snapshot.names();
        for (&r, list) in &members {
            if root_entry(dsu, r).size as usize != list.len() {
                return Err(format!("component {r} records the wrong size"));
            }
            if list
                .iter()
                .any(|&h| names.get(h) < names.get(smallest(dsu, r)))
            {
                return Err(format!("component {r} records the wrong smallest member"));
            }
        }
        if members.len() != inner.count {
            return Err("component count is stale".into());
        }
        intervals.sort_unstable();
        for w in intervals.windows(2) {
            if w[0].0.saturating_add(w[0].1) > w[1].0 {
                return Err(format!("label intervals {w:?} overlap"));
            }
        }
        for (&r, list) in &members {
            let inside = |h: Handle, steps: &mut u64| find(dsu, h, steps) == r;
            if list.len() > 1 && inner.trees.get(r as usize).is_some() {
                let mut tree_roots = 0;
                for &h in list {
                    let t = inner
                        .trees
                        .get(h as usize)
                        .ok_or(format!("member {h} of certified component {r} has no tree"))?;
                    if (t.out_parent, t.in_parent) == (NO_HANDLE, NO_HANDLE) {
                        tree_roots += 1;
                        continue;
                    }
                    let (p, q) = (t.out_parent, t.in_parent);
                    if p == NO_HANDLE || q == NO_HANDLE {
                        return Err(format!("member {h} of {r} lacks one tree parent"));
                    }
                    let (tp, tq) = (inner.trees.get(p as usize), inner.trees.get(q as usize));
                    if !inside(p, &mut steps)
                        || !arc(p, h)
                        || tp.is_none_or(|tp| tp.out_level >= t.out_level)
                    {
                        return Err(format!("out-tree arc {p} -> {h} of {r} is invalid"));
                    }
                    if !inside(q, &mut steps)
                        || !arc(h, q)
                        || tq.is_none_or(|tq| tq.in_level >= t.in_level)
                    {
                        return Err(format!("in-tree arc {h} -> {q} of {r} is invalid"));
                    }
                }
                if tree_roots != 1 {
                    return Err(format!("component {r} has {tree_roots} tree roots"));
                }
            }
            for (exits, lists) in [(true, &inner.exits), (false, &inner.entries)] {
                let Some(Some(l)) = lists.get(r as usize) else {
                    continue;
                };
                if list.len() < 2 || l.windows(2).any(|w| w[0] >= w[1]) {
                    return Err(format!("boundary list of {r} is misplaced or unsorted"));
                }
                for &h in list {
                    let crosses = if exits {
                        state.out(h).iter().any(|a| !inside(a.node, &mut steps))
                    } else {
                        state.inc(h).iter().any(|a| !inside(a.node, &mut steps))
                    };
                    if crosses && l.binary_search(&h).is_err() {
                        return Err(format!("boundary list of {r} misses {h} (exits: {exits})"));
                    }
                }
                if l.iter().any(|&h| !list.contains(&h)) {
                    return Err(format!("boundary list of {r} holds a non-member"));
                }
            }
        }
        for lists in [&inner.exits, &inner.entries] {
            for (h, _) in lists.iter() {
                let h = h as Handle;
                if !members.get(&h).is_some_and(|m| m.len() > 1) {
                    return Err(format!(
                        "boundary list at {h}, not a multi-node component root"
                    ));
                }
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
