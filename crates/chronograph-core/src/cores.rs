//! Persistent core numbers (k-core decomposition) of an undirected graph, maintained across
//! versions.
//!
//! The core number of a node is the largest `k` such that the node belongs to a subgraph in
//! which every node has at least `k` neighbors. Self-loops are ignored and weights play no
//! role.
//!
//! Besides the core numbers the index keeps a *k-order* (Zhang, Yu, Zhang and Qin, "A fast
//! order-based approach for core maintenance", ICDE 2017): a total order of the nodes in which
//! every node with core number `k` (the level `O_k`) comes before every node with core number
//! `k + 1`, and every node has at most `core` neighbors after it. A persistent trie
//! ([`crate::pvec`]) stores, per node, the core number, the number of neighbors after the node
//! (`deg+` in the paper), a position label inside its level and its neighbors in the level's
//! doubly linked list; a second persistent trie, indexed by core number, holds each level's size
//! and endpoints, so an update path-copies only the records it changes and shares the others. A
//! node that moves inside its level leaves that record alone unless it was or becomes an endpoint.
//! Builds peel a node of minimum remaining degree at every step (smallest-last order, the paper's
//! "small `deg+` first" heuristic), at first the one with the smallest ID, which yields the core
//! numbers, a k-order and every `deg+` in `O(n + m)`.
//!
//! Advancing to a descendant processes the changed edges one at a time against the graph
//! "previous version, minus the removals processed so far, plus the insertions processed so
//! far", in ID order. For an edge `{u, v}` let `K` be the smaller of the two core numbers; only
//! nodes with core number `K` can change, by exactly one (Sarıyüce et al.; Li, Yu and Mao).
//!
//! * **Insertion** (OrderInsert): the endpoint that comes first in the k-order gains a neighbor
//!   after it. While it has at most `K` neighbors after it the order stays valid and no core
//!   number changes, which costs `O(1)` and is the common case. Otherwise the index walks `O_K`
//!   from that endpoint in order, jumping through a heap to the nodes that gained a candidate
//!   neighbor before them: a node becomes a candidate when its candidate neighbors before it
//!   plus its neighbors after it exceed `K`, and candidates whose support drops to `K` are
//!   evicted (RemoveCandidates). Surviving candidates move to the front of `O_{K+1}`; evicted
//!   ones are re-linked right after the node that evicted them. Only nodes reachable from the
//!   endpoint along increasing positions of `O_K` are visited.
//! * **Removal** (dynamic policy, OrderRemoval): an endpoint with core number `K` whose
//!   neighbors with core number at least `K` dropped below `K` moves to `K - 1`, and the drop
//!   propagates through neighbors with core number `K` using lazily computed neighbor counts.
//!   The dropped nodes move, in the order they dropped, to the end of `O_{K-1}`.
//!
//! Position labels are `u64` values with gaps; when the gap after a node runs out, the nodes
//! that follow it in its level are spread out again ([`CoreStats::relabeled_nodes`]).
//! `Conservative` (default) rebuilds on any node or edge removal with a reason. An update whose
//! work (adjacency entries scanned plus nodes relabeled) would exceed `max(4096, n + 2m)`
//! rebuilds with a reason instead. Core numbers are unique, so every incremental result equals a
//! fresh build; the k-order itself is an internal certificate and may differ from a fresh
//! build's, but no handle decides it (see [`crate::order`]).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use crate::cancel::Ticker;
use crate::diff::{ValueChange, changed_values, compose};
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::order::{IdOrder, budget};
use crate::pvec::{CopyStats, PVec};
use crate::slots::{PerNode, Slots, with_slots};
use crate::sssp::{UpdateMode, UpdatePolicy, classify};
use crate::symbols::Handle;
use crate::version::{VersionId, descendant_path};

/// Counters describing how one [`CoreNumbers`] version was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CoreStats {
    /// Build, incremental or rebuild.
    pub mode: UpdateMode,
    /// Why a rebuild was necessary (`None` otherwise).
    pub reason: Option<String>,
    /// Commits between the previous index version and the target (0 for a build).
    pub version_steps: u64,
    /// Distinct logical edges changed on those commits (any kind).
    pub changed_edges: u64,
    /// Adjacency entries examined.
    pub scanned_edges: u64,
    /// Inserted edges processed (incremental only; self-loops excluded).
    pub inserted_edges: u64,
    /// Removed edges processed (dynamic policy only; self-loops excluded).
    pub removed_edges: u64,
    /// Nodes that became candidates for a higher core number (incremental only).
    pub candidates: u64,
    /// Core numbers raised by one.
    pub promoted: u64,
    /// Core numbers lowered by one.
    pub demoted: u64,
    /// Nodes whose k-order position label was reassigned to make room (incremental only).
    pub relabeled_nodes: u64,
    /// Trie nodes newly allocated by the update, in the per-node trie and in the table of
    /// levels: copies of shared nodes and new nodes, a grown root included (incremental only;
    /// every other block is shared with the previous index).
    pub copied_blocks: u64,
}

impl CoreStats {
    fn new(mode: UpdateMode) -> Self {
        CoreStats {
            mode,
            reason: None,
            version_steps: 0,
            changed_edges: 0,
            scanned_edges: 0,
            inserted_edges: 0,
            removed_edges: 0,
            candidates: 0,
            promoted: 0,
            demoted: 0,
            relabeled_nodes: 0,
            copied_blocks: 0,
        }
    }
}

/// End of a level's list.
const NONE: Handle = Handle::MAX;
/// Label distance between consecutive nodes placed by a build or at either end of a level.
const GAP: u64 = 1 << 20;
/// Label of the first node of a level created by a build.
const START: u64 = 1 << 62;
/// Smallest average label distance of a stretch of a level that is spread out again.
const SPREAD: u64 = 1 << 12;

/// Per-node state: core number and position in the k-order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    core: u32,
    /// Neighbors after this node in the k-order (`deg+`); at most `core`.
    after: u32,
    /// Position inside the level; only compared between nodes with the same core number.
    label: u64,
    prev: Handle,
    next: Handle,
}

/// One level `O_k` of the k-order: the nodes with core number `k`, as a doubly linked list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Level {
    count: u64,
    head: Handle,
    tail: Handle,
}

/// Whether `a` comes before `b` in the k-order.
#[inline]
fn precedes(a: &Entry, b: &Entry) -> bool {
    (a.core, a.label) < (b.core, b.label)
}

struct CoreInner {
    snapshot: Snapshot,
    policy: UpdatePolicy,
    nodes: PVec<Option<Entry>>,
    /// Core number → level (vacant when no node has that core number).
    levels: PVec<Option<Level>>,
    /// The largest core number with a level (`0` without nodes).
    top: u32,
    stats: Arc<CoreStats>,
}

/// Immutable core-number index of one undirected version. Cloning is `O(1)`.
///
/// ```
/// use chronograph_core::{CoreNumbers, Graph, UpdateMode};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 1), ("b", "c", 1), ("c", "a", 1), ("c", "d", 1)])?;
/// let v1 = CoreNumbers::build(&g.commit("triangle with a tail"))?;
/// assert_eq!((v1.core_number("a")?, v1.core_number("d")?, v1.degeneracy()), (2, 1, 2));
/// g.add_edges([("d", "a", 1), ("d", "b", 1)])?;
/// let v2 = v1.at(&g.commit("complete graph"))?;
/// assert_eq!((v2.core_number("d")?, v2.degeneracy()), (3, 3));
/// assert_eq!(v2.mode(), UpdateMode::Incremental);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
#[derive(Clone)]
pub struct CoreNumbers {
    inner: Arc<CoreInner>,
}

impl fmt::Debug for CoreNumbers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreNumbers")
            .field("version_id", &self.version_id())
            .field("degeneracy", &self.degeneracy())
            .field("mode", &self.inner.stats.mode)
            .field("policy", &self.inner.policy)
            .finish()
    }
}

#[inline]
fn key(a: Handle, b: Handle) -> (Handle, Handle) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Why an update stopped early; the caller rebuilds with the reason.
#[derive(Clone, Copy, Debug)]
enum Abort {
    /// Adjacency entries scanned plus nodes relabeled exceeded the size of the graph.
    Budget,
    /// A level's label range has no room left at one of its ends.
    Labels,
}

impl Abort {
    fn reason(self) -> String {
        match self {
            Abort::Budget => "core maintenance work exceeded the size of the graph".to_string(),
            Abort::Labels => "k-order position labels ran out".to_string(),
        }
    }
}

type Step<T> = std::result::Result<T, Abort>;

/// Mutable state of one update: entries and levels overlaid on the previous index.
struct Cx<'a> {
    base: &'a PVec<Option<Entry>>,
    changed: HashMap<Handle, Option<Entry>>,
    /// The previous index's levels, path-copied where the update changes them.
    levels: PVec<Option<Level>>,
    /// Trie nodes allocated by the level updates.
    level_copies: CopyStats,
    /// The largest core number given a level by the update.
    raised: u32,
    stats: CoreStats,
    budget: u64,
    ticker: Ticker,
}

impl Cx<'_> {
    fn entry(&self, h: Handle) -> Entry {
        let e = match self.changed.get(&h) {
            Some(e) => *e,
            None => self.base.get(h as usize).copied().flatten(),
        };
        e.expect("every present node has a k-order entry")
    }

    fn put(&mut self, h: Handle, e: Entry) {
        self.changed.insert(h, Some(e));
    }

    /// The level of core number `k`, if some node has it.
    fn level(&self, k: u32) -> Option<Level> {
        self.levels.get(k as usize).copied().flatten()
    }

    /// Replaces the level of core number `k` (`None`: no node has it any more).
    fn set_level(&mut self, k: u32, lv: Option<Level>) {
        if self.level(k) == lv {
            return;
        }
        if lv.is_some() {
            self.raised = self.raised.max(k);
        }
        self.levels.set(k as usize, lv, &mut self.level_copies);
    }

    /// The largest core number with a level once the update is done, given the previous one.
    /// The scan is bounded by the update's work: an emptied top level `K >= 1` held at least
    /// `K + 1` nodes, each of which the update moved or removed, and every level above the
    /// previous top was created by a promotion.
    fn top(&self, previous: u32) -> u32 {
        let mut top = previous.max(self.raised);
        while top > 0 && self.level(top).is_none() {
            top -= 1;
        }
        top
    }

    fn core(&self, h: Handle) -> u32 {
        self.entry(h).core
    }

    /// Neighbors of `h` other than itself in `state` without the edges in `skip`. The whole list
    /// is reserved against the budget first: a list the budget cannot cover is neither read nor
    /// counted as scanned.
    fn neighbors(
        &mut self,
        state: &GraphState,
        skip: &HashSet<(Handle, Handle)>,
        h: Handle,
    ) -> Step<Vec<Handle>> {
        let adj = state.out(h);
        self.reserve(adj.len() as u64)?;
        self.stats.scanned_edges += adj.len() as u64;
        Ok(adj
            .iter()
            .map(|a| a.node)
            .filter(|&w| w != h && !skip.contains(&key(h, w)))
            .collect())
    }

    /// `Err` if `work` more units would exceed the budget.
    fn reserve(&self, work: u64) -> Step<()> {
        self.ticker.tick();
        if self.stats.scanned_edges + self.stats.relabeled_nodes + work > self.budget {
            Err(Abort::Budget)
        } else {
            Ok(())
        }
    }

    /// Neighbors of `h` with core number at least `k`.
    fn count_at_least(
        &mut self,
        state: &GraphState,
        skip: &HashSet<(Handle, Handle)>,
        h: Handle,
        k: u32,
    ) -> Step<u32> {
        let ns = self.neighbors(state, skip, h)?;
        Ok(ns.into_iter().filter(|&w| self.core(w) >= k).count() as u32)
    }

    /// Takes `h` out of the list of `level`; its own links become stale.
    fn unlink(&mut self, h: Handle, level: u32) {
        let e = self.entry(h);
        let mut lv = self.level(level).expect("a linked node's level exists");
        if e.prev == NONE {
            lv.head = e.next;
        } else {
            let mut p = self.entry(e.prev);
            p.next = e.next;
            self.put(e.prev, p);
        }
        if e.next == NONE {
            lv.tail = e.prev;
        } else {
            let mut n = self.entry(e.next);
            n.prev = e.prev;
            self.put(e.next, n);
        }
        lv.count -= 1;
        self.set_level(level, (lv.count > 0).then_some(lv));
    }

    /// Appends `h` to the end of `level`, giving it that core number.
    fn push_back(&mut self, h: Handle, level: u32) -> Step<()> {
        let mut e = self.entry(h);
        e.core = level;
        e.next = NONE;
        match self.level(level) {
            None => {
                e.prev = NONE;
                e.label = START;
                self.set_level(
                    level,
                    Some(Level {
                        count: 1,
                        head: h,
                        tail: h,
                    }),
                );
            }
            Some(mut lv) => {
                let mut t = self.entry(lv.tail);
                e.label = t.label.checked_add(GAP).ok_or(Abort::Labels)?;
                e.prev = lv.tail;
                t.next = h;
                self.put(lv.tail, t);
                lv.tail = h;
                lv.count += 1;
                self.set_level(level, Some(lv));
            }
        }
        self.put(h, e);
        Ok(())
    }

    /// Puts `hs` (in this order) at the front of `level`, giving them that core number.
    fn push_front(&mut self, hs: &[Handle], level: u32) -> Step<()> {
        let (Some(&first), Some(&last)) = (hs.first(), hs.last()) else {
            return Ok(());
        };
        let n = hs.len() as u64;
        let old = self.level(level);
        let base = match old {
            None => START,
            Some(lv) => self
                .entry(lv.head)
                .label
                .checked_sub(GAP * n)
                .ok_or(Abort::Labels)?,
        };
        for (i, &h) in hs.iter().enumerate() {
            let mut e = self.entry(h);
            e.core = level;
            e.label = base + GAP * i as u64;
            e.prev = if i == 0 { NONE } else { hs[i - 1] };
            e.next = match hs.get(i + 1) {
                Some(&x) => x,
                None => old.map_or(NONE, |lv| lv.head),
            };
            self.put(h, e);
        }
        let lv = match old {
            None => Level {
                count: n,
                head: first,
                tail: last,
            },
            Some(lv) => {
                let mut h = self.entry(lv.head);
                h.prev = last;
                self.put(lv.head, h);
                Level {
                    count: lv.count + n,
                    head: first,
                    tail: lv.tail,
                }
            }
        };
        self.set_level(level, Some(lv));
        Ok(())
    }

    /// Links `hs` (in this order) right after `anchor` in `level`. When the labels between the
    /// anchor and its successor run out, the nodes after the anchor are spread out again, as
    /// far as needed for the stretch to average at least [`SPREAD`] per node (or to the end of
    /// the level, after which labels are free).
    fn insert_after(&mut self, anchor: Handle, hs: &[Handle], level: u32) -> Step<()> {
        let (Some(&first), Some(&last)) = (hs.first(), hs.last()) else {
            return Ok(());
        };
        let a = self.entry(anchor);
        let n = hs.len() as u64;
        let mut moved = Vec::new();
        let mut cursor = a.next;
        let hi = loop {
            let slots = u128::from(n + moved.len() as u64 + 1);
            if cursor == NONE {
                let hi = u128::from(a.label) + slots * u128::from(GAP);
                break u64::try_from(hi).map_err(|_| Abort::Labels)?;
            }
            let c = self.entry(cursor);
            let room = u128::from(c.label - a.label);
            let spread = if moved.is_empty() {
                1
            } else {
                u128::from(SPREAD)
            };
            if room >= slots * spread {
                break c.label;
            }
            self.reserve(1)?;
            moved.push(cursor);
            self.stats.relabeled_nodes += 1;
            cursor = c.next;
        };
        let step = (hi - a.label) / (n + moved.len() as u64 + 1);
        let succ = a.next;
        for (i, &h) in hs.iter().enumerate() {
            let mut e = self.entry(h);
            e.core = level;
            e.label = a.label + step * (i as u64 + 1);
            e.prev = if i == 0 { anchor } else { hs[i - 1] };
            e.next = match hs.get(i + 1) {
                Some(&x) => x,
                None => succ,
            };
            self.put(h, e);
        }
        let mut an = self.entry(anchor);
        an.next = first;
        self.put(anchor, an);
        let mut lv = self.level(level).expect("the anchor's level exists");
        lv.count += n;
        if succ == NONE {
            lv.tail = last;
        } else {
            let mut s = self.entry(succ);
            s.prev = last;
            self.put(succ, s);
        }
        self.set_level(level, Some(lv));
        for (j, &m) in moved.iter().enumerate() {
            let mut e = self.entry(m);
            e.label = a.label + step * (n + j as u64 + 1);
            self.put(m, e);
        }
        Ok(())
    }

    /// OrderInsert: edge `{u, v}` was inserted into the current graph (`state` without
    /// `skip`).
    fn insert(
        &mut self,
        state: &GraphState,
        skip: &HashSet<(Handle, Handle)>,
        u: Handle,
        v: Handle,
    ) -> Step<()> {
        let (eu, ev) = (self.entry(u), self.entry(v));
        let (root, mut er) = if precedes(&eu, &ev) { (u, eu) } else { (v, ev) };
        let k = er.core;
        er.after += 1;
        self.put(root, er);
        if er.after <= k {
            return Ok(());
        }
        // Visit O_K from the root in order. `star` counts, per node, the candidates before it
        // that are its neighbors (`deg*`).
        let mut heap = BinaryHeap::from([Reverse((er.label, root))]);
        let mut star: HashMap<Handle, u32> = HashMap::new();
        let mut visited = HashSet::new();
        let mut entered = Vec::new();
        let mut member = HashSet::new();
        let mut evictions: Vec<(Handle, Vec<Handle>)> = Vec::new();
        while let Some(Reverse((label, x))) = heap.pop() {
            if !visited.insert(x) {
                continue;
            }
            let before = star.remove(&x).unwrap_or(0);
            let mut ex = self.entry(x);
            if before + ex.after > k {
                // A candidate: its later neighbors in O_K gain a candidate before them.
                self.stats.candidates += 1;
                entered.push(x);
                member.insert(x);
                if before > 0 {
                    star.insert(x, before);
                }
                for y in self.neighbors(state, skip, x)? {
                    let ey = self.entry(y);
                    if ey.core == k && ey.label > label {
                        *star.entry(y).or_insert(0) += 1;
                        heap.push(Reverse((ey.label, y)));
                    }
                }
            } else if before > 0 {
                // Not a candidate: the candidates before it end up after it (in O_{K+1}) or
                // right after it (when evicted).
                ex.after += before;
                self.put(x, ex);
                let evicted =
                    self.remove_candidates(state, skip, x, label, k, &mut star, &mut member)?;
                if !evicted.is_empty() {
                    evictions.push((x, evicted));
                }
            }
            // Otherwise no candidate precedes it: its position and counts stay valid.
        }
        for &c in &entered {
            self.unlink(c, k);
        }
        for (anchor, evicted) in &evictions {
            self.insert_after(*anchor, evicted, k)?;
        }
        let promoted: Vec<Handle> = entered.into_iter().filter(|c| member.contains(c)).collect();
        self.stats.promoted += promoted.len() as u64;
        self.push_front(&promoted, k + 1)
    }

    /// RemoveCandidates: `x` (at `x_label`) is not a candidate, so the candidates adjacent to it
    /// lose it as a possible neighbor in the new core. Evicts every candidate whose support
    /// (candidate neighbors before it plus remaining neighbors after it) drops to `k` or less,
    /// in eviction order.
    #[allow(clippy::too_many_arguments)]
    fn remove_candidates(
        &mut self,
        state: &GraphState,
        skip: &HashSet<(Handle, Handle)>,
        x: Handle,
        x_label: u64,
        k: u32,
        star: &mut HashMap<Handle, u32>,
        member: &mut HashSet<Handle>,
    ) -> Step<Vec<Handle>> {
        let mut queue = VecDeque::new();
        let mut queued = HashSet::new();
        for w in self.neighbors(state, skip, x)? {
            if member.contains(&w) {
                let mut e = self.entry(w);
                e.after -= 1;
                self.put(w, e);
                if e.after + star.get(&w).copied().unwrap_or(0) <= k && queued.insert(w) {
                    queue.push_back(w);
                }
            }
        }
        let mut evicted = Vec::new();
        while let Some(w) = queue.pop_front() {
            let mut e = self.entry(w);
            e.after += star.remove(&w).unwrap_or(0);
            self.put(w, e);
            member.remove(&w);
            evicted.push(w);
            for y in self.neighbors(state, skip, w)? {
                let mut ey = self.entry(y);
                if ey.core != k {
                    continue;
                }
                if ey.label > x_label {
                    // Not visited yet: `w` was one of the candidates before it.
                    let s = star
                        .get_mut(&y)
                        .expect("a later neighbor of a candidate counts it");
                    *s -= 1;
                    if *s == 0 {
                        star.remove(&y);
                    }
                } else if member.contains(&y) {
                    if ey.label > e.label {
                        // A later candidate: `w` was one of the candidates before it.
                        let s = star
                            .get_mut(&y)
                            .expect("a later candidate counts the candidates before it");
                        *s -= 1;
                    } else {
                        // An earlier candidate: it counted `w` among its neighbors after it.
                        ey.after -= 1;
                        self.put(y, ey);
                    }
                    let support = self.entry(y).after + star.get(&y).copied().unwrap_or(0);
                    if support <= k && queued.insert(y) {
                        queue.push_back(y);
                    }
                }
            }
        }
        Ok(evicted)
    }

    /// Edge `{u, v}` was removed from the current graph (`state` without `skip`, where `skip`
    /// already contains the edge).
    fn remove(
        &mut self,
        state: &GraphState,
        skip: &HashSet<(Handle, Handle)>,
        u: Handle,
        v: Handle,
    ) -> Step<()> {
        let (eu, ev) = (self.entry(u), self.entry(v));
        // The endpoint first in the k-order loses a neighbor after it.
        let (first, mut ef) = if precedes(&eu, &ev) { (u, eu) } else { (v, ev) };
        ef.after -= 1;
        self.put(first, ef);
        let k = eu.core.min(ev.core);
        debug_assert!(
            k >= 1,
            "an edge gives both endpoints core number at least 1"
        );
        // Lazily computed counts of neighbors with core number >= k (current values). A node
        // queued to drop keeps core k until it is processed, so every count stays consistent.
        let mut count: HashMap<Handle, u32> = HashMap::new();
        let mut queued = HashSet::new();
        let mut stack = Vec::new();
        for r in [u, v] {
            if self.core(r) == k && !queued.contains(&r) {
                let c = self.count_at_least(state, skip, r, k)?;
                count.insert(r, c);
                if c < k {
                    queued.insert(r);
                    stack.push(r);
                }
            }
        }
        let mut dropped = Vec::new();
        while let Some(w) = stack.pop() {
            let mut ew = self.entry(w);
            ew.core = k - 1;
            self.put(w, ew);
            dropped.push(w);
            self.stats.demoted += 1;
            for x in self.neighbors(state, skip, w)? {
                if self.core(x) != k || queued.contains(&x) {
                    continue;
                }
                let c = match count.get_mut(&x) {
                    Some(c) => {
                        *c -= 1;
                        *c
                    }
                    None => {
                        let c = self.count_at_least(state, skip, x, k)?;
                        count.insert(x, c);
                        c
                    }
                };
                if c < k {
                    queued.insert(x);
                    stack.push(x);
                }
            }
        }
        // OrderRemoval: in drop order, each dropped node moves to the end of O_{k-1}; the nodes
        // still to move follow it there and every node left with core number >= k follows it.
        let mut pending: HashSet<Handle> = dropped.iter().copied().collect();
        for &w in &dropped {
            pending.remove(&w);
            let label = self.entry(w).label;
            let mut after = 0;
            for y in self.neighbors(state, skip, w)? {
                let mut ey = self.entry(y);
                if ey.core == k && ey.label < label {
                    ey.after -= 1;
                    self.put(y, ey);
                }
                if ey.core >= k || pending.contains(&y) {
                    after += 1;
                }
            }
            self.unlink(w, k);
            let mut ew = self.entry(w);
            ew.after = after;
            self.put(w, ew);
            self.push_back(w, k - 1)?;
        }
        Ok(())
    }

    /// Processes removals (against `old`), node removals and additions, then insertions
    /// (against `new`).
    fn apply(
        &mut self,
        old: &GraphState,
        new: &GraphState,
        removed: &[(Handle, Handle)],
        removed_nodes: &[Handle],
        added_nodes: &[Handle],
        inserted: &[(Handle, Handle)],
    ) -> Step<()> {
        // Removals against the previous version minus the removals already processed.
        let mut gone = HashSet::new();
        for &(u, v) in removed {
            if u == v {
                continue;
            }
            gone.insert(key(u, v));
            self.stats.removed_edges += 1;
            self.remove(old, &gone, u, v)?;
        }
        for &h in removed_nodes {
            let c = self.core(h);
            debug_assert_eq!(c, 0, "removed nodes lost every edge first");
            self.unlink(h, c);
            self.changed.insert(h, None);
        }
        for &h in added_nodes {
            let fresh = Entry {
                core: 0,
                after: 0,
                label: 0,
                prev: NONE,
                next: NONE,
            };
            self.changed.insert(h, Some(fresh));
            self.push_back(h, 0)?;
        }
        // Insertions against the target minus the insertions not processed yet.
        let proper = inserted.iter().filter(|(u, v)| u != v);
        let mut pending: HashSet<_> = proper.map(|&(u, v)| key(u, v)).collect();
        for &(u, v) in inserted {
            if u == v {
                continue;
            }
            pending.remove(&key(u, v));
            self.stats.inserted_edges += 1;
            self.insert(new, &pending, u, v)?;
        }
        Ok(())
    }
}

/// The levels by core number.
type Levels = Vec<Option<Level>>;

/// Smallest-last peeling (Matula and Beck) over the present nodes, ignoring self-loops: removes
/// a node of minimum remaining degree at every step. The running maximum of those degrees is
/// the core number, the removal order is a k-order and each node's remaining degree when it is
/// removed is its number of neighbors after it. Returns the entries and the levels indexed by
/// core number (the last one is the largest core number). `O(n + m)` with a bucket queue, plus
/// ordering the nodes by ID.
fn decompose<S: Slots>(
    slots: S,
    snapshot: &Snapshot,
    scanned: &mut u64,
) -> (PerNode<S, Vec<Option<Entry>>>, Levels) {
    let state = snapshot.state();
    let mut degree = slots.array(0u32);
    let present = snapshot.nodes_by_id();
    let ticker = Ticker::new();
    for &h in &present {
        ticker.tick();
        let adj = state.out(h);
        *scanned += adj.len() as u64;
        degree[h] = adj.iter().filter(|a| a.node != h).count() as u32;
    }
    let max = present.iter().map(|&h| degree[h]).max().unwrap_or(0) as usize;
    // Buckets hold stale entries too: a node is valid in the bucket of its current degree.
    let mut buckets: Vec<Vec<Handle>> = vec![Vec::new(); max + 1];
    for &h in present.iter().rev() {
        buckets[degree[h] as usize].push(h);
    }
    let mut done = slots.array(false);
    let mut entries = slots.array(None::<Entry>);
    let mut levels = Levels::new();
    let (mut k, mut d) = (0u32, 0usize);
    for _ in 0..present.len() {
        ticker.tick();
        let h = loop {
            match buckets[d].pop() {
                Some(h) if !done[h] && degree[h] as usize == d => break h,
                Some(_) => {}
                None => d += 1,
            }
        };
        done[h] = true;
        k = k.max(d as u32);
        if levels.len() <= k as usize {
            levels.resize(k as usize + 1, None);
        }
        let lv = levels[k as usize].get_or_insert(Level {
            count: 0,
            head: NONE,
            tail: NONE,
        });
        if lv.tail == NONE {
            lv.head = h;
        } else if let Some(t) = entries[lv.tail].as_mut() {
            t.next = h;
        }
        entries[h] = Some(Entry {
            core: k,
            after: degree[h],
            label: START + GAP * lv.count,
            prev: lv.tail,
            next: NONE,
        });
        lv.tail = h;
        lv.count += 1;
        let adj = state.out(h);
        *scanned += adj.len() as u64;
        for a in adj {
            let w = a.node;
            if w == h || done[w] {
                continue;
            }
            let dw = &mut degree[w];
            *dw -= 1;
            buckets[*dw as usize].push(w);
            d = d.min(*dw as usize);
        }
    }
    (entries, levels)
}

impl CoreNumbers {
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
        Ok(Self::full(
            snapshot,
            policy,
            CoreStats::new(UpdateMode::Build),
        ))
    }

    fn full(snapshot: &Snapshot, policy: UpdatePolicy, mut stats: CoreStats) -> Self {
        let (nodes, levels) = with_slots!(snapshot.state(), slots => {
            let (entries, levels) = decompose(slots, snapshot, &mut stats.scanned_edges);
            (entries.into_trie(), levels)
        });
        CoreNumbers {
            inner: Arc::new(CoreInner {
                snapshot: snapshot.clone(),
                policy,
                nodes,
                top: levels.len().saturating_sub(1) as u32,
                levels: PVec::from_dense(&levels),
                stats: Arc::new(stats),
            }),
        }
    }

    fn rebuild(&self, target: &Snapshot, mut stats: CoreStats, reason: String) -> Self {
        stats.mode = UpdateMode::Rebuild;
        stats.reason = Some(reason);
        Self::full(target, self.inner.policy, stats)
    }

    /// Update policy (see [`UpdatePolicy`] and the module documentation).
    pub fn policy(&self) -> UpdatePolicy {
        self.inner.policy
    }

    /// The same index with another update policy for future [`CoreNumbers::at`] calls. `O(1)`:
    /// the new index shares all its data with this one.
    pub fn with_policy(&self, policy: UpdatePolicy) -> Self {
        let inner = &self.inner;
        CoreNumbers {
            inner: Arc::new(CoreInner {
                snapshot: inner.snapshot.clone(),
                policy,
                nodes: inner.nodes.clone(),
                levels: inner.levels.clone(),
                top: inner.top,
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
        let mut stats = CoreStats::new(UpdateMode::Incremental);
        stats.version_steps = path.len() as u64;
        let (mut removed_nodes, mut added_nodes) = (Vec::new(), Vec::new());
        let (mut removed, mut inserted) = (Vec::new(), Vec::new());
        match self.inner.policy {
            UpdatePolicy::Conservative => {
                let changes = classify(&path, target, false);
                stats.changed_edges = changes.changed_edges;
                if let Some(reason) = changes.reason {
                    return Ok(self.rebuild(target, stats, reason));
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
        let changes = removed.len() + inserted.len() + removed_nodes.len() + added_nodes.len();
        let order = IdOrder::new(target, changes);
        order.sort_edges(&mut removed, false);
        order.sort_edges(&mut inserted, false);
        order.sort(&mut removed_nodes);
        order.sort(&mut added_nodes);
        let state = target.state();
        let mut cx = Cx {
            base: &self.inner.nodes,
            changed: HashMap::new(),
            levels: self.inner.levels.clone(),
            level_copies: CopyStats::default(),
            raised: 0,
            stats,
            budget: budget(state.node_count() + 2 * state.edge_count, 4096),
            ticker: Ticker::new(),
        };
        if let Err(abort) = cx.apply(
            me.state(),
            state,
            &removed,
            &removed_nodes,
            &added_nodes,
            &inserted,
        ) {
            return Ok(self.rebuild(target, cx.stats, abort.reason()));
        }
        let top = cx.top(self.inner.top);
        let Cx {
            changed,
            levels,
            level_copies,
            mut stats,
            ..
        } = cx;
        let mut nodes = self.inner.nodes.clone();
        let mut copies = level_copies;
        let mut changed: Vec<(Handle, Option<Entry>)> = changed.into_iter().collect();
        changed.sort_unstable_by_key(|&(h, _)| h);
        for (h, e) in changed {
            if nodes.get(h as usize).copied().flatten() != e {
                nodes.set(h as usize, e, &mut copies);
            }
        }
        stats.copied_blocks = copies.copied + copies.created;
        Ok(CoreNumbers {
            inner: Arc::new(CoreInner {
                snapshot: target.clone(),
                policy: self.inner.policy,
                nodes,
                levels,
                top,
                stats: Arc::new(stats),
            }),
        })
    }

    /// Core number of `node`. `NodeNotFound` if missing.
    pub fn core_number(&self, node: &str) -> Result<u32> {
        let h = self.inner.snapshot.resolve(node)?;
        Ok(self
            .inner
            .nodes
            .get(h as usize)
            .copied()
            .flatten()
            .map_or(0, |e| e.core))
    }

    /// The largest core number (the degeneracy of the graph); `0` without edges. `O(1)`.
    pub fn degeneracy(&self) -> u32 {
        self.inner.top
    }

    /// Nodes of the `k`-core (core number at least `k`), sorted by ID. `O(n log n)`.
    pub fn k_core(&self, k: u32) -> Vec<Arc<str>> {
        let names = self.inner.snapshot.names();
        let mut out: Vec<Arc<str>> = self
            .inner
            .nodes
            .iter()
            .filter(|(_, e)| e.is_some_and(|e| e.core >= k))
            .map(|(h, _)| names.arc(h as Handle))
            .collect();
        out.sort_unstable();
        out
    }

    /// Number of nodes in the `k`-core. At most `d + 1` lookups for the degeneracy `d`.
    pub fn k_core_size(&self, k: u32) -> usize {
        let levels = &self.inner.levels;
        (k..=self.inner.top)
            .filter_map(|level| levels.get(level as usize).copied().flatten())
            .map(|lv| lv.count as usize)
            .sum()
    }

    /// Core number of every node, sorted by ID. `O(n log n)`.
    pub fn core_numbers(&self) -> Vec<(Arc<str>, u32)> {
        let names = self.inner.snapshot.names();
        let mut out: Vec<(Arc<str>, u32)> = self
            .inner
            .nodes
            .iter()
            .filter_map(|(h, e)| e.map(|e| (names.arc(h as Handle), e.core)))
            .collect();
        out.sort_unstable();
        out
    }

    /// The nodes whose core number differs from `self` to `other`: `(node, old, new)` for the
    /// nodes of both versions, sorted by ID. The indexes may describe any two versions of one
    /// lineage (siblings included); `UnrelatedLineage` otherwise. Cost: the regions of the
    /// per-node trie that the indexes do not share (all of it when one was rebuilt).
    pub fn diff(&self, other: &CoreNumbers) -> Result<Vec<ValueChange<u32>>> {
        let (a, b) = (&self.inner, &other.inner);
        changed_values((&a.snapshot, &a.nodes), (&b.snapshot, &b.nodes), |e| {
            e.copied().flatten().map_or(0, |e| e.core)
        })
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
    pub fn stats(&self) -> &CoreStats {
        &self.inner.stats
    }
}

#[cfg(test)]
impl CoreNumbers {
    /// Checks the k-order (levels, links, labels, `after` counts) against the snapshot and the
    /// core numbers against a fresh decomposition.
    pub(crate) fn check_invariants(&self) -> std::result::Result<(), String> {
        let inner = &self.inner;
        let state = inner.snapshot.state();
        let (fresh, _) = decompose(crate::slots::All(state.bound), &inner.snapshot, &mut 0);
        let entries: Vec<Option<Entry>> = (0..state.bound)
            .map(|h| inner.nodes.get(h).copied().flatten())
            .collect();
        if inner.nodes.len() != entries.iter().flatten().count() {
            return Err("entries beyond the handle bound".into());
        }
        for (h, (e, f)) in entries.iter().zip(&fresh.values).enumerate() {
            match (e, f) {
                (Some(e), Some(f)) if e.core == f.core => {}
                (None, None) => {}
                _ => return Err(format!("node {h}: entry {e:?}, fresh {f:?}")),
            }
        }
        let mut seen = 0u64;
        let mut top = 0;
        for (level, lv) in inner.levels.iter() {
            let Some(lv) = *lv else { continue };
            let level = level as u32;
            top = level;
            let (mut prev, mut cur, mut count, mut last) = (NONE, lv.head, 0u64, None);
            while cur != NONE {
                let e = entries
                    .get(cur as usize)
                    .copied()
                    .flatten()
                    .ok_or_else(|| format!("level {level} links absent node {cur}"))?;
                if e.core != level || e.prev != prev || last.is_some_and(|l| e.label <= l) {
                    return Err(format!("level {level} at node {cur}: {e:?} after {prev}"));
                }
                count += 1;
                if count > lv.count {
                    return Err(format!("level {level} holds more than {} nodes", lv.count));
                }
                (prev, last, cur) = (cur, Some(e.label), e.next);
            }
            if prev != lv.tail || count != lv.count {
                return Err(format!("level {level}: {lv:?}, walked {count} to {prev}"));
            }
            seen += count;
        }
        let present = entries.iter().flatten().count() as u64;
        if seen != present {
            return Err(format!("levels hold {seen} of {present} nodes"));
        }
        if inner.top != top {
            return Err(format!(
                "top level {} but the largest level is {top}",
                inner.top
            ));
        }
        for (h, e) in entries.iter().enumerate() {
            let Some(e) = e else { continue };
            let after = state
                .out(h as Handle)
                .iter()
                .filter(|a| a.node != h as Handle)
                .filter(|a| entries[a.node as usize].is_some_and(|o| precedes(e, &o)))
                .count() as u32;
            if after != e.after || e.after > e.core {
                return Err(format!("node {h}: {e:?} but {after} neighbors follow it"));
            }
        }
        Ok(())
    }

    /// Whether both indexes hold the very same table of levels (one shared allocation).
    pub(crate) fn shares_levels_with(&self, other: &CoreNumbers) -> bool {
        self.inner.levels.ptr_eq(&other.inner.levels)
    }

    /// Leaves of this index's table of levels, and how many are shared with `other`'s.
    pub(crate) fn level_sharing(&self, other: &CoreNumbers) -> (u64, u64) {
        self.inner.levels.leaf_sharing(&other.inner.levels)
    }
}

/// Builds a [`CoreNumbers`] index with the conservative policy (same as
/// [`CoreNumbers::build`]).
pub fn core_numbers(snapshot: &Snapshot) -> Result<CoreNumbers> {
    CoreNumbers::build(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A context over one level `0` holding handles `0..n` with the given labels.
    fn level_with(labels: &[u64]) -> (PVec<Option<Entry>>, PVec<Option<Level>>) {
        let n = labels.len() as Handle;
        let dense: Vec<Option<Entry>> = labels
            .iter()
            .enumerate()
            .map(|(i, &label)| {
                let i = i as Handle;
                Some(Entry {
                    core: 0,
                    after: 0,
                    label,
                    prev: if i == 0 { NONE } else { i - 1 },
                    next: if i + 1 == n { NONE } else { i + 1 },
                })
            })
            .chain((0..3).map(|_| {
                Some(Entry {
                    core: 1,
                    after: 0,
                    label: 0,
                    prev: NONE,
                    next: NONE,
                })
            }))
            .collect();
        let levels = [Some(Level {
            count: n as u64,
            head: 0,
            tail: n - 1,
        })];
        (PVec::from_dense(&dense), PVec::from_dense(&levels))
    }

    fn context(base: &PVec<Option<Entry>>, levels: PVec<Option<Level>>, budget: u64) -> Cx<'_> {
        Cx {
            base,
            changed: HashMap::new(),
            levels,
            level_copies: CopyStats::default(),
            raised: 0,
            stats: CoreStats::new(UpdateMode::Incremental),
            budget,
            ticker: Ticker::new(),
        }
    }

    fn walk(cx: &Cx<'_>) -> Vec<(Handle, u64)> {
        let mut out = Vec::new();
        let mut cur = cx.level(0).unwrap().head;
        while cur != NONE {
            let e = cx.entry(cur);
            out.push((cur, e.label));
            cur = e.next;
        }
        out
    }

    #[test]
    fn inserting_into_a_full_gap_spreads_the_following_nodes() {
        // Labels 100..110 leave no room after node 3; nodes 10..12 (not linked yet) go there
        // and the walk spreads nodes 4.. out until the stretch is sparse (the level's end).
        let labels: Vec<u64> = (100..110).collect();
        let (base, levels) = level_with(&labels);
        let mut cx = context(&base, levels, 1_000);
        cx.insert_after(3, &[10, 11, 12], 0).unwrap();
        let order = walk(&cx);
        let handles: Vec<Handle> = order.iter().map(|&(h, _)| h).collect();
        assert_eq!(handles, [0, 1, 2, 3, 10, 11, 12, 4, 5, 6, 7, 8, 9]);
        assert!(order.windows(2).all(|p| p[0].1 < p[1].1), "{order:?}");
        assert_eq!(cx.stats.relabeled_nodes, 6);
        assert_eq!(cx.level(0).unwrap().count, 13);
        assert_eq!(cx.level(0).unwrap().tail, 9);
        // A gap that fits the new nodes is used without relabeling anything.
        let (base, levels) = level_with(&[100, 200, 300]);
        let mut cx = context(&base, levels, 1_000);
        cx.insert_after(0, &[3, 4], 0).unwrap();
        assert_eq!(
            walk(&cx),
            [(0, 100), (3, 133), (4, 166), (1, 200), (2, 300)]
        );
        assert_eq!(cx.stats.relabeled_nodes, 0);
    }

    #[test]
    fn label_exhaustion_and_budget_abort_the_update() {
        let (base, levels) = level_with(&[u64::MAX - 5, u64::MAX]);
        let mut cx = context(&base, levels, 1_000);
        assert!(matches!(cx.push_back(2, 0), Err(Abort::Labels)));
        assert!(matches!(cx.insert_after(1, &[2], 0), Err(Abort::Labels)));
        let (base, levels) = level_with(&[0, 1, 2, 3, 4, 5]);
        let mut cx = context(&base, levels, 2);
        assert!(matches!(cx.insert_after(0, &[6], 0), Err(Abort::Budget)));
        assert!(matches!(cx.push_front(&[7], 0), Err(Abort::Labels)));
    }
}
