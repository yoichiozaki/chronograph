//! Persistent dominator trees of a flow graph with a fixed root, maintained across versions.
//!
//! A node `d` dominates `v` when every path from the root to `v` passes through `d`; the
//! immediate dominators of the nodes reachable from the root form the dominator tree. The index
//! stores, for every reachable node, its immediate dominator, its depth in the tree (the root
//! has depth 0) and one jump pointer to an ancestor, in a persistent vector shared between
//! versions (path copying: an update copies only the trie paths to the nodes it rewrites). The
//! jump pointers follow Myers' skew-binary scheme: the depth of a node's jump target depends
//! only on the node's depth, so the ancestor at a given depth, the nearest common ancestor of
//! two nodes and a dominance test take `O(log d)` steps for depth `d`. A numbering of the whole
//! tree (pre- and postorder intervals) would answer dominance in `O(1)`, but every subtree that
//! moves would shift the numbers of much of the tree; jump pointers change only inside the
//! moved subtrees, whose depths change anyway. Builds run Lengauer–Tarjan (simple version with
//! path compression, iterative).
//!
//! **Insertions** (both policies) use the depth-based search (DBS) of Georgiadis, Italiano,
//! Laura and Santaroni (arXiv:1604.02711), built on the characterization of Sreedhar, Gao and
//! Lee and of Alstrup and Lauridsen. For an arc `x → y` with both ends reachable let
//! `c = nca(x, y)` in the tree. A node `w` is *affected* (its immediate dominator changes)
//! exactly when `depth(w) > depth(c) + 1` and some path from `y` to `w` uses only nodes of depth
//! at least `depth(w)`; the new immediate dominator of every affected node is `c`. The search
//! takes affected nodes from a priority queue in decreasing depth, starting with `y`; from each
//! it scans the nodes deeper than it (not affected, but they may lead to affected ones) and
//! queues the reached nodes that are not deeper (affected), of one depth in the order in which it
//! finds them. Scanned nodes are exactly the
//! subtrees of the affected nodes, so an insertion costs the moved subtrees and their outgoing
//! arcs; their depths and jump pointers are rewritten in the same pass, parents first.
//!
//! An arc from a reachable `x` to an unreachable `y` makes the nodes reachable from `y` through
//! unreachable nodes (set `N`) reachable. Every path from the root into `N` then enters through
//! `x → y`, so `y`'s immediate dominator is `x` and the rest of `N` gets the dominators of the
//! subgraph induced by `N` from `y` (Lengauer–Tarjan on `N` alone); the arcs from `N` into the
//! previously reachable part are then inserted one head at a time (each acts like an arc from
//! `x`). Arcs from unreachable tails change nothing. The arcs of one update are processed one
//! at a time in ID order, and arcs not processed yet are invisible to every search, so each
//! step works on "previous version plus the arcs processed so far", for which its tree is exact.
//!
//! **Removals** depend on the [`UpdatePolicy`]. `Conservative` (default) rebuilds on any node
//! or edge removal with a reason. `Dynamic` repairs them before the insertions of the same
//! update. A removed arc `x → y` matters only when `x` was reachable and `y` does not dominate
//! `x` (a simple path never takes an arc into a dominator of its tail); a removed reachable node
//! counts like a removed arc into it. Every change is then confined to the subtree of the
//! immediate dominator `s` of each such head: arcs that enter a subtree other than at its root
//! come from inside it, so the subtree's dominators follow from Lengauer–Tarjan on the subgraph
//! it induces, rooted at `s`. Nodes of a subtree that become unreachable take their arcs with
//! them, so the heads of their arcs leaving the subtree are treated like heads of removed arcs,
//! and the subtrees grow until no such arc is left; nested subtrees are recomputed once,
//! disjoint ones separately. Subtrees are enumerated by searching the previous version from `s`
//! through nodes deeper than `s` (every descendant is reachable that way). When they hold more
//! than half of the previous version's reachable nodes, the index rebuilds with a reason.
//!
//! One update rebuilds with a reason when its work (adjacency entries examined plus nodes
//! whose entry it writes, unchanged ones not included) would exceed `max(4096, ⌊(n + 2m) / 4⌋)`: a unit of incremental work over persistent
//! structures costs about three times a step of a fresh build, which examines about `n + 2m`
//! entries, so past a quarter of them the update would gain little. Dominator trees are unique,
//! so every incremental result equals a fresh build on the target version.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use crate::adjacency::NeighborIter;
use crate::cancel::Ticker;
use crate::diff::{ValueChange, changed_values, compose};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Neighbors, Snapshot};
use crate::order::{IdOrder, budget};
use crate::pvec::{CopyStats, PVec, Slot};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::symbols::{Handle, NO_HANDLE};
use crate::version::{VersionId, descendant_path};

/// One reachable node of the dominator tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Node {
    /// Immediate dominator; the root points to itself.
    idom: Handle,
    /// Depth in the tree (the root has depth 0); `u32::MAX` marks a vacant slot.
    depth: u32,
    /// An ancestor chosen by [`jump_target`]; the root points to itself.
    jump: Handle,
}

impl Slot for Node {
    #[inline]
    fn vacant() -> Self {
        Node {
            idom: NO_HANDLE,
            depth: u32::MAX,
            jump: NO_HANDLE,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.depth == u32::MAX
    }
}

/// The entry of a node known to be reachable.
#[inline]
fn entry(nodes: &PVec<Node>, h: Handle) -> Node {
    *nodes
        .get(h as usize)
        .expect("reachable node present in the tree")
}

/// Jump pointer of a child of `parent` (Myers' skew-binary rule): the parent's jump's jump when
/// the parent's two jumps span equal depths, otherwise the parent itself.
fn jump_target(nodes: &PVec<Node>, parent: Handle) -> Handle {
    let p = entry(nodes, parent);
    let j = entry(nodes, p.jump);
    let jj = entry(nodes, j.jump);
    if p.depth - j.depth == j.depth - jj.depth {
        j.jump
    } else {
        parent
    }
}

/// The ancestor of `v` at depth `d` (at most `v`'s depth). `O(log depth)` steps.
fn ancestor_at(nodes: &PVec<Node>, mut v: Handle, d: u32) -> Handle {
    let mut n = entry(nodes, v);
    while n.depth > d {
        let j = entry(nodes, n.jump);
        if j.depth >= d {
            v = n.jump;
            n = j;
        } else {
            v = n.idom;
            n = entry(nodes, v);
        }
    }
    v
}

/// Nearest common ancestor of two reachable nodes. `O(log depth)` steps.
fn nca(nodes: &PVec<Node>, a: Handle, b: Handle) -> Handle {
    let (da, db) = (entry(nodes, a).depth, entry(nodes, b).depth);
    let (mut a, mut b) = if da > db {
        (ancestor_at(nodes, a, db), b)
    } else {
        (a, ancestor_at(nodes, b, da))
    };
    // Both are at the same depth, so their jumps land at the same depth too.
    while a != b {
        let (na, nb) = (entry(nodes, a), entry(nodes, b));
        if na.jump == nb.jump {
            (a, b) = (na.idom, nb.idom);
        } else {
            (a, b) = (na.jump, nb.jump);
        }
    }
    a
}

/// Whether reachable `a` is `b` or an ancestor of reachable `b`, that is, dominates it.
fn is_ancestor(nodes: &PVec<Node>, a: Handle, b: Handle) -> bool {
    let (na, nb) = (entry(nodes, a), entry(nodes, b));
    na.depth <= nb.depth && ancestor_at(nodes, b, na.depth) == a
}

/// A node in the scope of a Lengauer–Tarjan run that the run has not reached (yet).
const UNSEEN: u32 = u32::MAX;

/// Scope and preorder numbers of one Lengauer–Tarjan run: 0 for nodes outside the scope,
/// [`UNSEEN`] for nodes inside it not reached, the preorder number of reached nodes. A dense
/// array unless the scope is tiny compared with the handle space (allocating the array costs
/// about as much as a thousand hash lookups).
enum Numbers {
    Dense(Vec<u32>),
    Sparse(HashMap<Handle, u32>),
}

impl Numbers {
    /// Every node of a version with handles below `bound` in scope.
    fn all(bound: usize) -> Self {
        Numbers::Dense(vec![UNSEEN; bound])
    }

    /// Only `members` in scope.
    fn only(bound: usize, members: &[Handle]) -> Self {
        if members.len().saturating_mul(1024) >= bound {
            let mut v = vec![0; bound];
            for &h in members {
                v[h as usize] = UNSEEN;
            }
            Numbers::Dense(v)
        } else {
            Numbers::Sparse(members.iter().map(|&h| (h, UNSEEN)).collect())
        }
    }

    #[inline]
    fn get(&self, h: Handle) -> u32 {
        match self {
            Numbers::Dense(v) => v[h as usize],
            Numbers::Sparse(m) => m.get(&h).copied().unwrap_or(0),
        }
    }

    #[inline]
    fn set(&mut self, h: Handle, n: u32) {
        match self {
            Numbers::Dense(v) => v[h as usize] = n,
            Numbers::Sparse(m) => {
                m.insert(h, n);
            }
        }
    }

    /// Whether `h` is in scope (reached or not).
    #[inline]
    fn contains(&self, h: Handle) -> bool {
        self.get(h) != 0
    }

    /// Whether `h` is in scope and was reached.
    #[inline]
    fn reached(&self, h: Handle) -> bool {
        !matches!(self.get(h), 0 | UNSEEN)
    }
}

/// Arcs of one version: they leave a node through `out` and enter it through `inc` (both are
/// the incident edges of an undirected graph).
#[derive(Clone, Copy)]
struct Flow<'a> {
    state: &'a GraphState,
    directed: bool,
}

impl<'a> Flow<'a> {
    fn new(snapshot: &'a Snapshot) -> Self {
        Flow {
            state: snapshot.state(),
            directed: snapshot.is_directed(),
        }
    }

    #[inline]
    fn out(&self, h: Handle) -> Neighbors<'a> {
        self.state.out(h)
    }

    #[inline]
    fn inc(&self, h: Handle) -> Neighbors<'a> {
        if self.directed {
            self.state.inc(h)
        } else {
            self.state.out(h)
        }
    }
}

/// Path compression of Lengauer–Tarjan's `eval` (iterative): the node of minimum
/// semidominator on the forest path from `v` up to (excluding) its forest root.
fn eval(v: u32, ancestor: &mut [u32], label: &mut [u32], semi: &[u32], path: &mut Vec<u32>) -> u32 {
    if ancestor[v as usize] == 0 {
        return v;
    }
    path.clear();
    let mut x = v;
    while ancestor[ancestor[x as usize] as usize] != 0 {
        path.push(x);
        x = ancestor[x as usize];
    }
    for &y in path.iter().rev() {
        let a = ancestor[y as usize];
        if semi[label[a as usize] as usize] < semi[label[y as usize] as usize] {
            label[y as usize] = label[a as usize];
        }
        ancestor[y as usize] = ancestor[a as usize];
    }
    label[v as usize]
}

/// Lengauer–Tarjan over the nodes `numbers` has in scope (the root among them) and the arcs
/// between them that `allow` accepts. Returns the nodes reached in depth-first preorder and, for
/// each preorder position, the position of its immediate dominator (the root maps to itself);
/// `numbers` keeps the preorder numbers. `scanned` counts the adjacency entries examined; the
/// run gives up (`None`) rather than examine more than `limit`. `O(m log n)` for the part explored.
fn lengauer_tarjan(
    flow: Flow<'_>,
    root: Handle,
    allow: impl Fn(Handle, Handle) -> bool,
    numbers: &mut Numbers,
    scanned: &mut u64,
    limit: u64,
) -> Option<(Vec<Handle>, Vec<u32>)> {
    // Positions start at 1; 0 means "none" in `parent`, `ancestor` and the bucket lists.
    let mut vertex: Vec<Handle> = vec![NO_HANDLE, root];
    let mut parent: Vec<u32> = vec![0, 0];
    numbers.set(root, 1);
    let mut frames: Vec<(Handle, u32, NeighborIter<'_>)> = vec![(root, 1, flow.out(root).iter())];
    let ticker = Ticker::new();
    while let Some(&mut (v, nv, ref mut neighbors)) = frames.last_mut() {
        ticker.tick();
        if let Some(a) = neighbors.next() {
            if *scanned >= limit {
                return None;
            }
            *scanned += 1;
            let w = a.node;
            if numbers.get(w) == UNSEEN && allow(v, w) {
                let nw = vertex.len() as u32;
                numbers.set(w, nw);
                vertex.push(w);
                parent.push(nv);
                frames.push((w, nw, flow.out(w).iter()));
            }
            continue;
        }
        frames.pop();
    }
    let n = vertex.len() - 1;
    let mut semi: Vec<u32> = (0..=n as u32).collect();
    let mut label = semi.clone();
    let mut ancestor = vec![0u32; n + 1];
    let mut idom = vec![0u32; n + 1];
    // Buckets as intrusive lists: `head[s]` starts the nodes whose semidominator is `s`.
    let mut head = vec![0u32; n + 1];
    let mut next = vec![0u32; n + 1];
    let mut path = Vec::new();
    for w in (2..=n).rev() {
        ticker.tick();
        let h = vertex[w];
        let inc = flow.inc(h);
        if inc.len() as u64 > limit - *scanned {
            return None;
        }
        *scanned += inc.len() as u64;
        for a in inc {
            let v = numbers.get(a.node);
            if v == 0 || v == UNSEEN || !allow(a.node, h) {
                continue;
            }
            let u = eval(v, &mut ancestor, &mut label, &semi, &mut path);
            if semi[u as usize] < semi[w] {
                semi[w] = semi[u as usize];
            }
        }
        let s = semi[w] as usize;
        next[w] = head[s];
        head[s] = w as u32;
        let p = parent[w];
        ancestor[w] = p;
        let mut v = std::mem::take(&mut head[p as usize]);
        while v != 0 {
            let u = eval(v, &mut ancestor, &mut label, &semi, &mut path);
            idom[v as usize] = if semi[u as usize] < semi[v as usize] {
                u
            } else {
                p
            };
            v = next[v as usize];
        }
    }
    for w in 2..=n {
        if idom[w] != semi[w] {
            idom[w] = idom[idom[w] as usize];
        }
    }
    let order = vertex.split_off(1);
    let mut dom = Vec::with_capacity(n);
    dom.push(0);
    dom.extend((2..=n).map(|w| idom[w] - 1));
    Some((order, dom))
}

/// Counters describing how one [`Dominators`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DominatorStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined: Lengauer–Tarjan runs (builds, newly reachable parts and
    /// recomputed subtrees), depth-based searches, searches for newly reachable nodes, and the
    /// enumeration and exit checks of recomputed subtrees.
    pub scanned_edges: u64,
    /// Inserted arcs (or heads of arcs leaving newly reachable nodes) that needed a depth-based
    /// search.
    pub searched_insertions: u64,
    /// Nodes whose immediate dominator a depth-based search changed (counted per search).
    pub affected_nodes: u64,
    /// Nodes whose depth a depth-based search changed: the subtrees of the affected nodes
    /// (counted per search).
    pub moved_nodes: u64,
    /// Nodes that became reachable from the root.
    pub reached_nodes: u64,
    /// Subtrees recomputed after removals (dynamic policy), those included that a larger subtree
    /// replaced or whose update then rebuilt.
    pub recomputed_regions: u64,
    /// Nodes in those subtrees.
    pub recomputed_nodes: u64,
    /// Nodes that became unreachable from the root (dynamic policy).
    pub lost_nodes: u64,
    /// Trie nodes newly allocated by the update: copies of shared nodes and new nodes, a grown
    /// root included (incremental only; every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl DominatorStats {
    fn new(mode: UpdateMode) -> Self {
        DominatorStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            searched_insertions: 0,
            affected_nodes: 0,
            moved_nodes: 0,
            reached_nodes: 0,
            recomputed_regions: 0,
            recomputed_nodes: 0,
            lost_nodes: 0,
            copied_blocks: 0,
        }
    }
}

struct DomInner {
    snapshot: Snapshot,
    root: Handle,
    policy: UpdatePolicy,
    nodes: PVec<Node>,
    stats: Arc<DominatorStats>,
}

/// Immutable dominator-tree index of one version from one root. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{Dominators, Graph, UpdateMode};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["entry", "loop", "body", "exit"])?;
/// g.add_edges([("entry", "loop", 1), ("loop", "body", 1), ("body", "loop", 1), ("body", "exit", 1)])?;
/// let v1 = Dominators::build(&g.commit("cfg"), "entry")?;
/// assert_eq!(v1.idom("exit")?.as_deref(), Some("body"));
/// assert!(v1.dominates("loop", "exit")?);
/// g.add_edge("loop", "exit", 1)?; // an early exit
/// let v2 = v1.at(&g.commit("break"))?;
/// assert_eq!((v2.mode(), v2.idom("exit")?.as_deref()), (UpdateMode::Incremental, Some("loop")));
/// assert!(!v2.dominates("body", "exit")?);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct Dominators {
    inner: Arc<DomInner>,
}

impl fmt::Debug for Dominators {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dominators")
            .field("root", &self.root())
            .field("version_id", &self.version_id())
            .field("reachable_count", &self.reachable_count())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

/// The work an update may spend before it gives up (adjacency entries examined plus nodes
/// written): `max(4096, ⌊(n + 2m) / 4⌋)`, a quarter of the entries a fresh build examines.
fn work_budget(state: &GraphState) -> u64 {
    budget((state.node_count() + 2 * state.edge_count) / 4, 4096)
}

/// An update's work exceeded its budget.
struct OverBudget;

/// Inserted arcs not processed yet, hidden from every search.
#[derive(Default)]
struct Pending {
    arcs: HashSet<(Handle, Handle)>,
    /// Number of hidden arcs per tail, so that most scans skip the arc lookups.
    tails: HashMap<Handle, u32>,
}

impl Pending {
    fn insert(&mut self, arc: (Handle, Handle)) {
        if self.arcs.insert(arc) {
            *self.tails.entry(arc.0).or_default() += 1;
        }
    }

    fn remove(&mut self, arc: (Handle, Handle)) {
        if self.arcs.remove(&arc) {
            match self.tails.get_mut(&arc.0) {
                Some(count) if *count > 1 => *count -= 1,
                _ => {
                    self.tails.remove(&arc.0);
                }
            }
        }
    }

    #[inline]
    fn hides_from(&self, u: Handle) -> bool {
        !self.tails.is_empty() && self.tails.contains_key(&u)
    }

    #[inline]
    fn contains(&self, u: Handle, v: Handle) -> bool {
        self.arcs.contains(&(u, v))
    }

    /// Whether arc `u → v` is visible; `hidden` is `hides_from(u)`.
    #[inline]
    fn visible(&self, hidden: bool, u: Handle, v: Handle) -> bool {
        !(hidden && self.contains(u, v))
    }
}

/// A subtree of the previous version's tree whose dominators are recomputed after removals.
struct Region {
    root: Handle,
    members: Vec<Handle>,
}

/// One Lengauer–Tarjan run: reached nodes in preorder, dominator positions, numbering.
type Run = (Vec<Handle>, Vec<u32>, Numbers);

/// Mutable state of one update.
struct Update<'a> {
    old: &'a DomInner,
    flow: Flow<'a>,
    order: IdOrder,
    bound: usize,
    nodes: PVec<Node>,
    copies: CopyStats,
    stats: DominatorStats,
    pending: Pending,
    work: u64,
    budget: u64,
    /// Whether the half-of-the-tree rule for removals applies (tests lift it, and the budget,
    /// to exercise the incremental paths on small graphs).
    limited: bool,
    ticker: Ticker,
}

impl Update<'_> {
    /// Reserves `units` of work. What does not fit in the budget is not done, so not charged.
    fn charge(&mut self, units: u64) -> std::result::Result<(), OverBudget> {
        self.ticker.tick();
        if units > self.budget - self.work {
            return Err(OverBudget);
        }
        self.work += units;
        Ok(())
    }

    /// Charges adjacency entries and counts them as examined.
    fn scan(&mut self, entries: usize) -> std::result::Result<(), OverBudget> {
        self.scan_and_write(entries, 0)
    }

    /// Charges adjacency entries together with the node writes that follow from them. Only the
    /// entries count as examined, and none of them if the writes do not fit in the budget.
    fn scan_and_write(
        &mut self,
        entries: usize,
        writes: u64,
    ) -> std::result::Result<(), OverBudget> {
        self.charge(entries as u64 + writes)?;
        self.stats.scanned_edges += entries as u64;
        Ok(())
    }

    #[inline]
    fn node(&self, h: Handle) -> Node {
        entry(&self.nodes, h)
    }

    /// Whether the entry of `h` is not `node`.
    fn differs(&self, h: Handle, node: Node) -> bool {
        self.nodes
            .get(h as usize)
            .copied()
            .unwrap_or_else(Node::vacant)
            != node
    }

    /// Writes `node` for `h` unless it is already there.
    fn write(&mut self, h: Handle, node: Node) {
        if self.differs(h, node) {
            self.nodes.set(h as usize, node, &mut self.copies);
        }
    }

    /// The entry of a node whose new immediate dominator is `parent` (already up to date).
    fn child_of(&self, parent: Handle) -> Node {
        Node {
            idom: parent,
            depth: self.node(parent).depth + 1,
            jump: jump_target(&self.nodes, parent),
        }
    }

    /// Processes the inserted arc `x → y` (already visible).
    fn insert(&mut self, x: Handle, y: Handle) -> std::result::Result<(), OverBudget> {
        if self.nodes.get(x as usize).is_none() {
            return Ok(());
        }
        if self.nodes.get(y as usize).is_none() {
            return self.reach(x, y);
        }
        self.search(x, y).map(|_| ())
    }

    /// Depth-based search for the arc `x → y` between reachable nodes: moves every affected
    /// node under `nca(x, y)` and rewrites the depths and jump pointers of the moved subtrees.
    /// Returns the affected nodes, sorted.
    fn search(&mut self, x: Handle, y: Handle) -> std::result::Result<Vec<Handle>, OverBudget> {
        let c = nca(&self.nodes, x, y);
        let top = self.node(y);
        if c == y || top.idom == c {
            return Ok(Vec::new());
        }
        self.stats.searched_insertions += 1;
        // Nodes this shallow keep their immediate dominator and lie on no qualifying path.
        let floor = self.node(c).depth + 1;
        let mut visited = HashSet::from([y]);
        // The deepest node first, of several the one that was found first.
        let mut queue = BinaryHeap::from([(top.depth, Reverse(0), y)]);
        let mut found = 0u32;
        let mut affected = Vec::new();
        let mut moved: Vec<(u32, Handle)> = Vec::new();
        let mut stack = Vec::new();
        while let Some((level, _, v)) = queue.pop() {
            affected.push(v);
            stack.push((level, v));
            while let Some((depth, u)) = stack.pop() {
                moved.push((depth, u));
                let out = self.flow.out(u);
                self.scan_and_write(out.len(), 1)?;
                let hidden = self.pending.hides_from(u);
                for a in out {
                    let z = a.node;
                    if !self.pending.visible(hidden, u, z) {
                        continue;
                    }
                    // The tree is exact for the visible arcs, so their heads are reachable.
                    let n = self.node(z);
                    if n.depth <= floor || !visited.insert(z) {
                        continue;
                    }
                    if n.depth > level {
                        stack.push((n.depth, z));
                    } else {
                        found += 1;
                        queue.push((n.depth, Reverse(found), z));
                    }
                }
            }
        }
        // Old depths order parents before children: an affected node moves under `c`, every
        // other moved node keeps its immediate dominator, which moved before it.
        moved.sort_unstable();
        affected.sort_unstable();
        for &(_, v) in &moved {
            let parent = if affected.binary_search(&v).is_ok() {
                c
            } else {
                self.node(v).idom
            };
            let node = self.child_of(parent);
            self.write(v, node);
        }
        self.stats.affected_nodes += affected.len() as u64;
        self.stats.moved_nodes += moved.len() as u64;
        Ok(affected)
    }

    /// The arc `x → y` from a reachable node to an unreachable one: hangs the dominator tree of
    /// the newly reachable part under `x`, then inserts the arcs leaving it.
    fn reach(&mut self, x: Handle, y: Handle) -> std::result::Result<(), OverBudget> {
        let mut found = vec![y];
        let mut seen = HashSet::from([y]);
        let mut i = 0;
        while i < found.len() {
            let u = found[i];
            i += 1;
            let out = self.flow.out(u);
            self.scan(out.len())?;
            let hidden = self.pending.hides_from(u);
            for a in out {
                let z = a.node;
                if self.pending.visible(hidden, u, z)
                    && self.nodes.get(z as usize).is_none()
                    && seen.insert(z)
                {
                    found.push(z);
                }
            }
        }
        drop(seen);
        let mut numbers = Numbers::only(self.bound, &found);
        let mut scanned = 0;
        let pending = &self.pending;
        let run = lengauer_tarjan(
            self.flow,
            y,
            |u, v| pending.visible(pending.hides_from(u), u, v),
            &mut numbers,
            &mut scanned,
            self.budget - self.work,
        );
        self.scan(scanned as usize)?;
        let (order, dom) = run.ok_or(OverBudget)?;
        debug_assert_eq!(
            order.len(),
            found.len(),
            "every new node is reachable from y"
        );
        self.charge(order.len() as u64)?;
        let node = self.child_of(x);
        self.write(y, node);
        for (i, &v) in order.iter().enumerate().skip(1) {
            let node = self.child_of(order[dom[i] as usize]);
            self.write(v, node);
        }
        self.stats.reached_nodes += order.len() as u64;
        // Arcs from the new part into the old one, grouped by head: every arc into one head acts
        // like the same arc from `x`, so one search per head covers them all.
        let mut heads: BTreeMap<Handle, Vec<Handle>> = BTreeMap::new();
        for &u in &order {
            let out = self.flow.out(u);
            self.scan(out.len())?;
            let hidden = self.pending.hides_from(u);
            for a in out {
                let z = a.node;
                if z != self.old.root && !numbers.contains(z) && self.pending.visible(hidden, u, z)
                {
                    heads.entry(z).or_default().push(u);
                }
            }
        }
        for (&z, tails) in &heads {
            for &u in tails {
                self.pending.insert((u, z));
            }
        }
        let mut ordered: Vec<(Handle, Vec<Handle>)> = heads.into_iter().collect();
        ordered.sort_unstable_by(|a, b| self.order.cmp(a.0, b.0));
        for (z, tails) in ordered {
            for &u in &tails {
                self.pending.remove((u, z));
            }
            self.search(tails[0], z)?;
        }
        Ok(())
    }

    /// Removals of the dynamic policy (`removed` nodes, `deleted` arcs, before any insertion).
    /// Returns a rebuild reason when the recomputed subtrees would hold more than half of the
    /// reachable nodes.
    fn remove(
        &mut self,
        removed: &[Handle],
        deleted: &[(Handle, Handle)],
    ) -> std::result::Result<Option<String>, OverBudget> {
        let old: &DomInner = self.old;
        let tree = &old.nodes;
        let mut hits = BTreeSet::new();
        for &u in removed {
            if tree.get(u as usize).is_some() {
                hits.insert(u);
            }
        }
        for &(a, b) in deleted {
            if a == b || b == old.root || tree.get(a as usize).is_none() {
                continue;
            }
            if !is_ancestor(tree, b, a) {
                hits.insert(b);
            }
        }
        if hits.is_empty() {
            return Ok(None);
        }
        loop {
            let Some(regions) = self.regions(&hits)? else {
                return Ok(Some(format!(
                    "removals affect dominator subtrees holding more than half of the {} \
                     reachable nodes",
                    tree.len()
                )));
            };
            let mut runs = Vec::with_capacity(regions.len());
            let mut exits = BTreeSet::new();
            for region in &regions {
                let run = self.recompute(region)?;
                let numbers = &run.2;
                for &t in &region.members {
                    if numbers.reached(t) {
                        continue;
                    }
                    let out = self.flow.out(t);
                    self.scan(out.len())?;
                    let hidden = self.pending.hides_from(t);
                    for a in out {
                        let w = a.node;
                        if w != old.root
                            && !numbers.contains(w)
                            && !hits.contains(&w)
                            && self.pending.visible(hidden, t, w)
                            && tree.get(w as usize).is_some()
                            && !is_ancestor(tree, w, t)
                        {
                            exits.insert(w);
                        }
                    }
                }
                runs.push(run);
            }
            if exits.is_empty() {
                for (region, run) in regions.iter().zip(runs) {
                    self.apply(region, &run)?;
                }
                return Ok(None);
            }
            // Nodes that became unreachable lose their arcs too: their heads outside the region
            // are hit as well, and the regions grow.
            hits.extend(exits);
        }
    }

    /// The disjoint subtrees of the previous tree rooted at the immediate dominators of `hits`
    /// (nested ones merged), or `None` once they hold more than half of the reachable nodes.
    fn regions(
        &mut self,
        hits: &BTreeSet<Handle>,
    ) -> std::result::Result<Option<Vec<Region>>, OverBudget> {
        let old: &DomInner = self.old;
        let tree = &old.nodes;
        let flow = Flow::new(&old.snapshot);
        let limit = if self.limited {
            tree.len() / 2
        } else {
            usize::MAX
        };
        let mut roots: Vec<(u32, Handle)> = hits
            .iter()
            .map(|&h| {
                let s = entry(tree, h).idom;
                (entry(tree, s).depth, s)
            })
            .collect();
        roots.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| self.order.cmp(a.1, b.1)));
        roots.dedup();
        // The root's subtree holds every reachable node: no need to enumerate it.
        if roots[0].1 == old.root && tree.len() > limit {
            return Ok(None);
        }
        // Shallower roots first: a later root inside an earlier subtree is covered by it, and no
        // later subtree can contain an earlier root.
        let mut covered = HashSet::new();
        let mut regions = Vec::new();
        let mut total = 0;
        for (depth, s) in roots {
            if !covered.insert(s) {
                continue;
            }
            // Every descendant of `s` is reachable from `s` through descendants, and an arc from
            // a descendant enters a descendant exactly when its head lies deeper than `s`.
            let mut members = vec![s];
            let mut i = 0;
            while i < members.len() {
                let u = members[i];
                i += 1;
                let out = flow.out(u);
                self.scan(out.len())?;
                for a in out {
                    if tree.get(a.node as usize).is_some_and(|n| n.depth > depth)
                        && covered.insert(a.node)
                    {
                        members.push(a.node);
                    }
                }
                if total + members.len() > limit {
                    return Ok(None);
                }
            }
            total += members.len();
            regions.push(Region { root: s, members });
        }
        Ok(Some(regions))
    }

    /// Lengauer–Tarjan on the target version restricted to `region`, from its root: the reached
    /// nodes in preorder, their dominators' positions, and the numbering.
    fn recompute(&mut self, region: &Region) -> std::result::Result<Run, OverBudget> {
        let mut numbers = Numbers::only(self.bound, &region.members);
        let mut scanned = 0;
        let pending = &self.pending;
        let run = lengauer_tarjan(
            self.flow,
            region.root,
            |u, v| pending.visible(pending.hides_from(u), u, v),
            &mut numbers,
            &mut scanned,
            self.budget - self.work,
        );
        self.scan(scanned as usize)?;
        let (order, dom) = run.ok_or(OverBudget)?;
        self.stats.recomputed_regions += 1;
        self.stats.recomputed_nodes += region.members.len() as u64;
        Ok((order, dom, numbers))
    }

    /// Writes the recomputed dominators of `region`: parents first, then the members that
    /// became unreachable. Only entries that change are written and charged.
    fn apply(&mut self, region: &Region, run: &Run) -> std::result::Result<(), OverBudget> {
        let (order, dom, numbers) = run;
        for (i, &v) in order.iter().enumerate().skip(1) {
            let node = self.child_of(order[dom[i] as usize]);
            if self.differs(v, node) {
                self.charge(1)?;
                self.nodes.set(v as usize, node, &mut self.copies);
            }
        }
        for &t in &region.members {
            if !numbers.reached(t) {
                self.charge(1)?;
                self.nodes.set(t as usize, Node::vacant(), &mut self.copies);
                // Removed nodes are gone rather than unreachable.
                self.stats.lost_nodes += u64::from(self.flow.state.contains(t));
            }
        }
        Ok(())
    }
}

/// Arcs of the stored edge keys: both orientations of undirected edges, no self-loops.
fn arcs(keys: Vec<(Handle, Handle)>, directed: bool) -> Vec<(Handle, Handle)> {
    let mut out = Vec::with_capacity(keys.len() * 2);
    for (u, v) in keys {
        if u == v {
            continue;
        }
        out.push((u, v));
        if !directed {
            out.push((v, u));
        }
    }
    out
}

impl Dominators {
    /// Builds the index (mode `Build`) with the conservative policy. `NodeNotFound` if `root`
    /// is not in the version. Arcs are followed in their direction; on an undirected graph every
    /// edge is usable both ways.
    pub fn build(snapshot: &Snapshot, root: &str) -> Result<Self> {
        Self::build_with(snapshot, root, UpdatePolicy::default())
    }

    /// Builds the index (mode `Build`) with an explicit update policy.
    pub fn build_with(snapshot: &Snapshot, root: &str, policy: UpdatePolicy) -> Result<Self> {
        let r = snapshot.resolve(root)?;
        Ok(Self::full(
            snapshot,
            r,
            policy,
            DominatorStats::new(UpdateMode::Build),
        ))
    }

    fn full(
        snapshot: &Snapshot,
        root: Handle,
        policy: UpdatePolicy,
        mut stats: DominatorStats,
    ) -> Self {
        let state = snapshot.state();
        let mut numbers = Numbers::all(state.bound);
        let (order, dom) = lengauer_tarjan(
            Flow::new(snapshot),
            root,
            |_, _| true,
            &mut numbers,
            &mut stats.scanned_edges,
            u64::MAX,
        )
        .expect("builds run without a limit");
        // Depths and jump pointers by preorder position: dominators come first.
        let mut depth = vec![0u32; order.len()];
        let mut jump = vec![0usize; order.len()];
        let mut dense = vec![Node::vacant(); state.bound];
        for (i, &h) in order.iter().enumerate() {
            if i > 0 {
                let p = dom[i] as usize;
                let j = jump[p];
                depth[i] = depth[p] + 1;
                jump[i] = if depth[p] - depth[j] == depth[j] - depth[jump[j]] {
                    jump[j]
                } else {
                    p
                };
            }
            dense[h as usize] = Node {
                idom: order[dom[i] as usize],
                depth: depth[i],
                jump: order[jump[i]],
            };
        }
        Dominators {
            inner: Arc::new(DomInner {
                snapshot: snapshot.clone(),
                root,
                policy,
                nodes: PVec::from_dense(&dense),
                stats: Arc::new(stats),
            }),
        }
    }

    fn rebuild(&self, target: &Snapshot, mut stats: DominatorStats, reason: String) -> Self {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        stats.copied_blocks = 0;
        Self::full(target, self.inner.root, self.inner.policy, stats)
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`Dominators::at`] calls. `O(1)`.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        Dominators {
            inner: Arc::new(DomInner {
                snapshot: inner.snapshot.clone(),
                root: inner.root,
                policy,
                nodes: inner.nodes.clone(),
                stats: inner.stats.clone(),
            }),
        }
    }

    /// Index for `target` (same version or a strict descendant). Same error contract as
    /// [`crate::ShortestPaths::at`], with `SourceMissing` if the root was removed. Insertions are
    /// incremental under both policies; removals as described by the index's [`UpdatePolicy`].
    pub fn at(&self, target: &Snapshot) -> Result<Self> {
        self.advance(target, true)
    }

    /// [`Dominators::at`]; `limited = false` lifts the work budget and the half-of-the-tree rule
    /// (tests, so that small graphs exercise the incremental paths; results are identical).
    pub(crate) fn advance(&self, target: &Snapshot, limited: bool) -> Result<Self> {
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
        if !target.state().contains(self.inner.root) {
            return Err(Error::SourceMissing(self.root().to_string()));
        }
        let mut stats = DominatorStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let directed = target.is_directed();
        let mut removed = Vec::new();
        let mut deleted = Vec::new();
        let mut inserted = Vec::new();
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, false);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return Ok(self.rebuild(target, stats, reason));
                }
                inserted = changes.arcs.keys().copied().collect();
            }
            UpdatePolicy::Dynamic => {
                let (nodes, edges) = compose(&path);
                stats.changed_edges = edges.len() as u64;
                removed = nodes
                    .into_iter()
                    .filter(|&(_, (before, after))| before && !after)
                    .map(|(h, _)| h)
                    .collect();
                for (key, change) in edges {
                    match change {
                        (Some(_), None) => deleted.push(key),
                        (None, Some(_)) => inserted.push(key),
                        _ => {}
                    }
                }
            }
        }
        let deleted = arcs(deleted, directed);
        let mut inserted = arcs(inserted, directed);
        let order = IdOrder::new(target, inserted.len());
        order.sort_arcs(&mut inserted);
        let old = &*self.inner;
        let state = target.state();
        let mut cx = Update {
            old,
            flow: Flow::new(target),
            order,
            bound: state.bound,
            nodes: old.nodes.clone(),
            copies: CopyStats::default(),
            stats,
            pending: Pending::default(),
            work: 0,
            budget: if limited {
                work_budget(state)
            } else {
                u64::MAX
            },
            limited,
            ticker: Ticker::new(),
        };
        for &arc in &inserted {
            cx.pending.insert(arc);
        }
        let over_budget = |budget: u64| {
            format!(
                "the update exceeded its work budget of {budget} adjacency entries and node writes"
            )
        };
        if !removed.is_empty() || !deleted.is_empty() {
            match cx.remove(&removed, &deleted) {
                Ok(None) => {}
                Ok(Some(reason)) => return Ok(self.rebuild(target, cx.stats, reason)),
                Err(OverBudget) => {
                    return Ok(self.rebuild(target, cx.stats, over_budget(cx.budget)));
                }
            }
        }
        for &(x, y) in &inserted {
            cx.pending.remove((x, y));
            if cx.insert(x, y).is_err() {
                return Ok(self.rebuild(target, cx.stats, over_budget(cx.budget)));
            }
        }
        cx.stats.copied_blocks = cx.copies.copied + cx.copies.created;
        Ok(Dominators {
            inner: Arc::new(DomInner {
                snapshot: target.clone(),
                root: old.root,
                policy: old.policy,
                nodes: cx.nodes,
                stats: Arc::new(cx.stats),
            }),
        })
    }

    /// Root node ID.
    pub fn root(&self) -> Arc<str> {
        self.inner.snapshot.names().arc(self.inner.root)
    }

    /// Immediate dominator of `node`: `None` for the root and for nodes unreachable from it.
    /// `NodeNotFound` if `node` is not in this version. `O(log n)`.
    pub fn idom(&self, node: &str) -> Result<Option<Arc<str>>> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self
            .inner
            .nodes
            .get(h as usize)
            .filter(|n| n.depth > 0)
            .map(|n| self.inner.snapshot.names().arc(n.idom)))
    }

    /// Whether `a` dominates `b`: both are reachable from the root and every path from the root
    /// to `b` passes through `a` (a reachable node dominates itself). `false` if either is
    /// unreachable; `NodeNotFound` if either is not in this version. `O(log d)` steps through
    /// jump pointers for `b` at depth `d` in the tree.
    pub fn dominates(&self, a: &str, b: &str) -> Result<bool> {
        let snap = &self.inner.snapshot;
        let (ha, hb) = (snap.resolve(a)?, snap.resolve(b)?);
        let nodes = &self.inner.nodes;
        Ok(match (nodes.get(ha as usize), nodes.get(hb as usize)) {
            (Some(na), Some(nb)) => na.depth <= nb.depth && ancestor_at(nodes, hb, na.depth) == ha,
            _ => false,
        })
    }

    /// Whether `node` is reachable from the root (the root is). `NodeNotFound` if missing.
    pub fn is_reachable(&self, node: &str) -> Result<bool> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self.inner.nodes.get(h as usize).is_some())
    }

    /// Number of nodes reachable from the root, the root included. `O(1)`.
    pub fn reachable_count(&self) -> usize {
        self.inner.nodes.len()
    }

    /// The dominator tree as `(node, immediate dominator)` pairs for every reachable node except
    /// the root, sorted by node ID: the output of [`crate::dominator_tree`]. `O(r log r)` for `r`
    /// reachable nodes.
    pub fn tree(&self) -> Vec<(Arc<str>, Arc<str>)> {
        let names = self.inner.snapshot.names();
        let mut out = Vec::with_capacity(self.inner.nodes.len().saturating_sub(1));
        self.inner.nodes.for_each(|h, n| {
            if n.depth > 0 {
                out.push((names.arc(h as Handle), names.arc(n.idom)));
            }
        });
        out.sort_unstable();
        out
    }

    /// The nodes whose immediate dominator differs from `self` to `other`: `(node, old, new)`
    /// with the answers of [`Dominators::idom`] (`None` for a node that is unreachable), for the
    /// nodes of both versions, sorted by ID. Changes of a node's depth only are skipped. The
    /// indexes may describe any two versions of one lineage (siblings included;
    /// `UnrelatedLineage` otherwise) and must have the same root (`SourceMismatch`). Cost: the
    /// regions of the tree's trie that the indexes do not share (all of it when one was rebuilt).
    ///
    /// ```
    /// use chronograph_core::{Dominators, Graph};
    ///
    /// let mut g = Graph::directed();
    /// g.add_nodes(["r", "a", "b", "c"])?;
    /// g.add_edges([("r", "a", 1), ("a", "b", 1), ("b", "c", 1)])?;
    /// let before = Dominators::build(&g.commit("chain"), "r")?;
    /// g.add_edge("r", "b", 1)?;
    /// let after = before.at(&g.commit("shortcut"))?;
    /// assert_eq!(before.diff(&after)?, [("b".into(), Some("a".into()), Some("r".into()))]);
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn diff(&self, other: &Dominators) -> Result<Vec<ValueChange<Option<Arc<str>>>>> {
        let (a, b) = (&self.inner, &other.inner);
        if !a.snapshot.same_lineage(&b.snapshot) {
            return Err(Error::UnrelatedLineage);
        }
        if a.root != b.root {
            return Err(Error::SourceMismatch {
                left: self.root().to_string(),
                right: other.root().to_string(),
            });
        }
        let names = a.snapshot.names();
        let name = |h: Option<Handle>| h.map(|h| names.arc(h));
        let changes = changed_values((&a.snapshot, &a.nodes), (&b.snapshot, &b.nodes), |n| {
            n.filter(|n| n.depth > 0).map(|n| n.idom)
        })?;
        let named = |(node, x, y)| (node, name(x), name(y));
        Ok(changes.into_iter().map(named).collect())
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
    pub fn stats(&self) -> &DominatorStats {
        &self.inner.stats
    }

    /// `(leaves, leaves shared with other)` of the node trie (tests).
    #[cfg(test)]
    pub(crate) fn leaf_sharing(&self, other: &Dominators) -> (u64, u64) {
        self.inner.nodes.leaf_sharing(&other.inner.nodes)
    }

    /// Checks the stored tree against the indexed version (tests): every entry belongs to a
    /// node of the version, depths and jump pointers are consistent, and the pairs equal the
    /// static Lengauer–Tarjan implementation's.
    #[cfg(test)]
    pub(crate) fn check_invariants(&self) -> std::result::Result<(), String> {
        let nodes = &self.inner.nodes;
        let state = self.inner.snapshot.state();
        let root = self.inner.root;
        match nodes.get(root as usize) {
            Some(n) if n.depth == 0 && n.idom == root && n.jump == root => {}
            other => return Err(format!("root entry {other:?}")),
        }
        let mut problem = None;
        nodes.for_each(|h, n| {
            let h = h as Handle;
            if problem.is_some() || h == root {
                return;
            }
            if !state.contains(h) {
                problem = Some(format!("handle {h} indexed but not in the version"));
            } else if nodes.get(n.idom as usize).map(|p| p.depth + 1) != Some(n.depth) {
                problem = Some(format!(
                    "depth of {h} differs from its dominator's plus one"
                ));
            } else if n.jump != jump_target(nodes, n.idom) {
                problem = Some(format!("jump pointer of {h} is stale"));
            }
        });
        if let Some(p) = problem {
            return Err(p);
        }
        let expected = crate::structure::dominator_tree(&self.inner.snapshot, &self.root())
            .map_err(|e| e.to_string())?;
        if self.tree() != expected {
            return Err("tree differs from a fresh Lengauer–Tarjan run".into());
        }
        Ok(())
    }
}

/// Builds a [`Dominators`] index with the conservative policy (same as
/// [`Dominators::build`]).
pub fn dominators(snapshot: &Snapshot, root: &str) -> Result<Dominators> {
    Dominators::build(snapshot, root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Graph;

    /// SplitMix64, as in the integration tests.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn name(i: u64) -> String {
        format!("n{i:02}")
    }

    /// Affected nodes by Lemma 2.5 of Georgiadis et al., checked by brute force: `w` qualifies
    /// when `depth(w) > depth(c) + 1` and a breadth-first search from `y` through nodes of depth
    /// at least `depth(w)` reaches it.
    fn affected_by_definition(index: &Dominators, x: Handle, y: Handle) -> Vec<Handle> {
        let nodes = &index.inner.nodes;
        let state = index.inner.snapshot.state();
        let c = nca(nodes, x, y);
        let floor = entry(nodes, c).depth + 1;
        let mut out = Vec::new();
        nodes.for_each(|w, n| {
            if n.depth <= floor || entry(nodes, y).depth < n.depth {
                return;
            }
            let mut seen = HashSet::from([y]);
            let mut stack = vec![y];
            while let Some(u) = stack.pop() {
                for a in state.out(u) {
                    if nodes
                        .get(a.node as usize)
                        .is_some_and(|m| m.depth >= n.depth)
                        && seen.insert(a.node)
                    {
                        stack.push(a.node);
                    }
                }
            }
            if seen.contains(&(w as Handle)) {
                out.push(w as Handle);
            }
        });
        out
    }

    #[test]
    fn jump_pointers_find_ancestors_and_common_ancestors() {
        // A path of 40 nodes with a branch: ancestors at every depth and every pairwise nca.
        let mut g = Graph::directed();
        let names: Vec<String> = (0..40).map(name).collect();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        for w in names.windows(2) {
            g.add_edge(&w[0], &w[1], 1).unwrap();
        }
        g.add_nodes(["b1", "b2"]).unwrap();
        g.add_edges([("n10", "b1", 1), ("b1", "b2", 1)]).unwrap();
        let index = Dominators::build(&g.commit(""), "n00").unwrap();
        index.check_invariants().unwrap();
        let snap = index.snapshot();
        let nodes = &index.inner.nodes;
        let h = |s: &str| snap.resolve(s).unwrap();
        for i in 0..40u32 {
            for d in 0..=i {
                assert_eq!(
                    ancestor_at(nodes, h(&name(i.into())), d),
                    h(&name(d.into()))
                );
            }
            let expected = name(u64::from(i.min(10)));
            assert_eq!(nca(nodes, h(&name(i.into())), h("b2")), h(&expected), "{i}");
        }
        assert!(is_ancestor(nodes, h("n10"), h("b2")) && !is_ancestor(nodes, h("n11"), h("b2")));
    }

    #[test]
    fn the_search_finds_exactly_the_affected_nodes() {
        let mut searched = 0;
        for seed in 0..1_000u64 {
            let mut rng = Rng(0xD0B5 + seed);
            let n = 4 + rng.below(14);
            let mut g = Graph::directed();
            g.add_nodes((0..n).map(name)).unwrap();
            for _ in 0..rng.below(3 * n) {
                let (u, v) = (name(rng.below(n)), name(rng.below(n)));
                if !g.has_edge(&u, &v) {
                    g.add_edge(&u, &v, 1).unwrap();
                }
            }
            let base = g.commit("base");
            let index = Dominators::build(&base, "n00").unwrap();
            let (u, v) = (name(rng.below(n)), name(rng.below(n)));
            if u == v
                || base.has_edge(&u, &v)
                || !index.is_reachable(&u).unwrap()
                || !index.is_reachable(&v).unwrap()
            {
                continue;
            }
            g.add_edge(&u, &v, 1).unwrap();
            let target = g.commit("arc");
            let (x, y) = (base.resolve(&u).unwrap(), base.resolve(&v).unwrap());
            let expected = affected_by_definition(&index, x, y);
            // Independently: the nodes whose immediate dominator differs in a fresh build.
            let fresh = Dominators::build(&target, "n00").unwrap();
            let mut changed: Vec<Handle> = Vec::new();
            index.inner.nodes.for_each(|h, n| {
                let now = fresh
                    .inner
                    .nodes
                    .get(h)
                    .expect("insertions keep nodes reachable");
                if now.idom != n.idom {
                    changed.push(h as Handle);
                }
            });
            assert_eq!(
                expected, changed,
                "seed {seed}: Lemma 2.5 against fresh builds"
            );
            let mut cx = Update {
                old: &index.inner,
                flow: Flow::new(&target),
                order: IdOrder::new(&target, 0),
                bound: target.state().bound,
                nodes: index.inner.nodes.clone(),
                copies: CopyStats::default(),
                stats: DominatorStats::new(UpdateMode::Incremental),
                pending: Pending::default(),
                work: 0,
                budget: u64::MAX,
                limited: false,
                ticker: Ticker::new(),
            };
            let found = cx.search(x, y).unwrap_or_else(|_| unreachable!());
            assert_eq!(found, expected, "seed {seed}: arc {u} -> {v}");
            if !found.is_empty() {
                searched += 1;
            }
            let moved = Dominators {
                inner: Arc::new(DomInner {
                    snapshot: target.clone(),
                    root: index.inner.root,
                    policy: index.inner.policy,
                    nodes: cx.nodes,
                    stats: Arc::new(cx.stats),
                }),
            };
            moved.check_invariants().unwrap();
        }
        assert!(searched > 60, "{searched}");
    }

    #[test]
    fn random_histories_keep_the_invariants() {
        let mut totals = [0u64; 5];
        for seed in 0..60u64 {
            let mut rng = Rng(0xD0D0 + seed);
            let directed = seed % 3 != 2;
            let mut g = Graph::new(directed);
            let mut alive: Vec<String> = (0..12).map(name).collect();
            g.add_nodes(alive.iter().map(String::as_str)).unwrap();
            let mut edges: BTreeSet<(String, String)> = BTreeSet::new();
            let key = |u: &str, v: &str| {
                if directed || u <= v {
                    (u.to_string(), v.to_string())
                } else {
                    (v.to_string(), u.to_string())
                }
            };
            // A chain gives the tree some depth.
            for w in alive.windows(2) {
                edges.insert(key(&w[0], &w[1]));
                g.add_edge(&w[0], &w[1], 1).unwrap();
            }
            let mut next = 12;
            let base = g.commit("base");
            let policy = if seed % 2 == 0 {
                UpdatePolicy::Dynamic
            } else {
                UpdatePolicy::Conservative
            };
            let mut index = Dominators::build_with(&base, "n00", policy).unwrap();
            // The same history without the work budget and the half-of-the-tree rule.
            let mut free = index.clone();
            for step in 0..30 {
                for _ in 0..1 + rng.below(4) {
                    match rng.below(8) {
                        0 => {
                            let id = name(next);
                            next += 1;
                            g.add_node(&id).unwrap();
                            alive.push(id);
                        }
                        // The root (alive[0]) is never removed.
                        1 if alive.len() > 2 => {
                            let i = 1 + rng.below(alive.len() as u64 - 1) as usize;
                            let id = alive.swap_remove(i);
                            g.remove_node(&id).unwrap();
                            edges.retain(|(u, v)| *u != id && *v != id);
                        }
                        2 | 3 if !edges.is_empty() => {
                            let all: Vec<(String, String)> = edges.iter().cloned().collect();
                            let (u, v) = all[rng.below(all.len() as u64) as usize].clone();
                            g.remove_edge(&u, &v).unwrap();
                            edges.remove(&(u, v));
                        }
                        _ => {
                            let u = alive[rng.below(alive.len() as u64) as usize].clone();
                            let v = alive[rng.below(alive.len() as u64) as usize].clone();
                            if edges.insert(key(&u, &v)) {
                                g.add_edge(&u, &v, 1).unwrap();
                            }
                        }
                    }
                }
                let snap = g.commit(&format!("step {step}"));
                index = index.at(&snap).unwrap();
                free = free.advance(&snap, false).unwrap();
                for (kind, x) in [("bounded", &index), ("unbounded", &free)] {
                    x.check_invariants()
                        .unwrap_or_else(|e| panic!("seed {seed} step {step} {kind}: {e}"));
                }
                let s = free.stats();
                totals[0] += u64::from(s.mode == UpdateMode::Incremental);
                totals[1] += s.affected_nodes;
                totals[2] += s.reached_nodes;
                totals[3] += s.recomputed_regions;
                totals[4] += s.lost_nodes;
            }
        }
        // The incremental paths ran, not only rebuilds.
        assert!(totals.iter().all(|&t| t > 50), "{totals:?}");
    }

    #[test]
    fn updates_share_untouched_blocks() {
        // 2,000 chained nodes: an arc that moves one node near the end copies one leaf path.
        let mut g = Graph::directed();
        let names: Vec<String> = (0..2_000).map(|i| format!("c{i:04}")).collect();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        for w in names.windows(2) {
            g.add_edge(&w[0], &w[1], 1).unwrap();
        }
        let base = Dominators::build(&g.commit(""), "c0000").unwrap();
        g.add_edge("c1995", "c1997", 1).unwrap();
        let next = base.at(&g.commit("")).unwrap();
        next.check_invariants().unwrap();
        assert_eq!(next.mode(), UpdateMode::Incremental);
        assert_eq!(next.idom("c1997").unwrap().as_deref(), Some("c1995"));
        let (leaves, shared) = next.leaf_sharing(&base);
        assert!(leaves - shared <= 2, "{leaves} leaves, {shared} shared");
        assert!(next.stats().copied_blocks <= 8, "{:?}", next.stats());
    }
}
