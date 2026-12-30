//! Static algorithms on one snapshot: BFS, iterative DFS and Dijkstra.
//!
//! Determinism policy (shared by every algorithm in this crate):
//! * neighbors are visited in UTF-8 byte order of their external IDs (bucket order);
//! * priority-queue ties on equal distance are broken by external ID;
//! * a label changes only on strict improvement.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::ops::IndexMut;
use std::sync::Arc;

use crate::adjacency::NeighborIter;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::pvec::Slot;
use crate::slots::{NodeRanks, PerNode, Slots, with_slots};
use crate::symbols::{Handle, NO_HANDLE, NamesView};

/// Breadth-first visit order from `source` (source first). Nodes are marked when enqueued.
pub fn bfs(snapshot: &Snapshot, source: &str) -> Result<Vec<Arc<str>>> {
    let s = snapshot.resolve(source)?;
    let names = snapshot.names();
    Ok(bfs_handles(snapshot.state(), s)
        .into_iter()
        .map(|h| names.arc(h))
        .collect())
}

pub(crate) fn bfs_handles(state: &GraphState, s: Handle) -> Vec<Handle> {
    with_slots!(state, slots => bfs_in(slots, state, s))
}

fn bfs_in(slots: impl Slots, state: &GraphState, s: Handle) -> Vec<Handle> {
    let mut seen = slots.array(false);
    let mut order = Vec::new();
    let mut queue = VecDeque::new();
    seen[s] = true;
    queue.push_back(s);
    let ticker = Ticker::new();
    while let Some(x) = queue.pop_front() {
        ticker.tick();
        order.push(x);
        for a in state.out(x) {
            let seen = &mut seen[a.node];
            if !*seen {
                *seen = true;
                queue.push_back(a.node);
            }
        }
    }
    order
}

/// Depth-first preorder from `source`, identical to a recursive DFS that visits neighbors in
/// sorted order, implemented with an explicit stack (no recursion per vertex).
pub fn dfs(snapshot: &Snapshot, source: &str) -> Result<Vec<Arc<str>>> {
    let s = snapshot.resolve(source)?;
    let names = snapshot.names();
    Ok(dfs_handles(snapshot.state(), s)
        .into_iter()
        .map(|h| names.arc(h))
        .collect())
}

pub(crate) fn dfs_handles(state: &GraphState, s: Handle) -> Vec<Handle> {
    with_slots!(state, slots => dfs_in(slots, state, s))
}

fn dfs_in(slots: impl Slots, state: &GraphState, s: Handle) -> Vec<Handle> {
    let mut seen = slots.array(false);
    let mut order = vec![s];
    seen[s] = true;
    // Frames: the neighbors still to examine of each vertex on the path.
    let mut stack: Vec<NeighborIter<'_>> = vec![state.out(s).iter()];
    let ticker = Ticker::new();
    while let Some(neighbors) = stack.last_mut() {
        ticker.tick();
        if let Some(a) = neighbors.next() {
            let y = a.node;
            let seen = &mut seen[y];
            if !*seen {
                *seen = true;
                order.push(y);
                stack.push(state.out(y).iter());
            }
        } else {
            stack.pop();
        }
    }
    order
}

/// Distance label: distance (< 2^96, packed) and predecessor handle. Vacant = unreachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Label {
    lo: u64,
    hi: u32,
    pub(crate) pred: Handle,
}

impl Slot for Label {
    #[inline]
    fn vacant() -> Self {
        Label {
            lo: 0,
            hi: u32::MAX,
            pred: NO_HANDLE,
        }
    }

    #[inline]
    fn is_vacant(&self) -> bool {
        self.hi == u32::MAX
    }
}

impl Label {
    /// Distances are bounded by `(n - 1) * (2^64 - 1) < 2^96` for `n < 2^32` nodes, so the
    /// packed form never truncates; the check guards the invariant anyway.
    #[inline]
    pub(crate) fn new(dist: u128, pred: Handle) -> Result<Self> {
        let hi = dist >> 64;
        if hi >= u32::MAX as u128 {
            return Err(Error::Overflow("distance"));
        }
        Ok(Label {
            lo: dist as u64,
            hi: hi as u32,
            pred,
        })
    }

    #[inline]
    pub(crate) fn dist(&self) -> u128 {
        ((self.hi as u128) << 64) | self.lo as u128
    }
}

/// Work counters shared by full and incremental shortest-path computations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Work {
    pub(crate) scanned_edges: u64,
    pub(crate) successful_relaxations: u64,
    pub(crate) heap_pushes: u64,
    pub(crate) heap_pops: u64,
}

/// How the priority queue orders entries of equal distance: by external ID in UTF-8 byte
/// order. Both implementations induce exactly the same order, so results never depend on
/// which one a computation uses.
pub(crate) trait TieOrder {
    type Key: Ord + Copy;
    fn key(&self, h: Handle) -> Self::Key;
}

/// Ties through the lineage's cached ID ranks (one array read per push).
pub(crate) struct ByRank<'a>(pub(crate) &'a [u32]);

/// Ties through string comparison (used when no rank table covers the version).
pub(crate) struct ByName<'a>(pub(crate) &'a NamesView);

impl TieOrder for ByRank<'_> {
    type Key = u32;
    #[inline]
    fn key(&self, h: Handle) -> u32 {
        self.0[h as usize]
    }
}

impl<S: Slots> TieOrder for NodeRanks<S> {
    type Key = u32;
    #[inline]
    fn key(&self, h: Handle) -> u32 {
        self[h]
    }
}

impl<'a> TieOrder for ByName<'a> {
    type Key = &'a str;
    #[inline]
    fn key(&self, h: Handle) -> &'a str {
        self.0.get(h)
    }
}

/// Distance arithmetic. `u64` is used only when `GraphState::distances_fit_u64` proves that
/// no tentative distance can exceed it; `u128` otherwise. Labels always store the exact value.
pub(crate) trait Dist: Copy + Ord {
    fn narrow(d: u128) -> Self;
    fn plus(self, w: u64) -> Option<Self>;
    fn wide(self) -> u128;
}

impl Dist for u64 {
    #[inline]
    fn narrow(d: u128) -> u64 {
        debug_assert!(d <= u64::MAX as u128, "distance bound violated");
        d as u64
    }
    #[inline]
    fn plus(self, w: u64) -> Option<u64> {
        self.checked_add(w)
    }
    #[inline]
    fn wide(self) -> u128 {
        self as u128
    }
}

impl Dist for u128 {
    #[inline]
    fn narrow(d: u128) -> u128 {
        d
    }
    #[inline]
    fn plus(self, w: u64) -> Option<u128> {
        self.checked_add(w as u128)
    }
    #[inline]
    fn wide(self) -> u128 {
        self
    }
}

pub(crate) type Heap<D, K> = BinaryHeap<Reverse<(D, K, Handle)>>;

/// Full Dijkstra over scratch arrays ([`crate::slots`]). Stops early once `stop_at` is settled. With
/// `compute_ranks` ties are broken by ranks, computed when missing (`Snapshot::node_ranks`);
/// otherwise by string comparison when no table of the lineage covers the version. With
/// `reverse` a directed graph is searched against arc direction (distances *to* `source`).
pub(crate) fn dijkstra_dense<S: Slots>(
    slots: S,
    snapshot: &Snapshot,
    source: Handle,
    stop_at: Option<Handle>,
    compute_ranks: bool,
    reverse: bool,
    work: &mut Work,
) -> Result<PerNode<S, Vec<Label>>> {
    let state = snapshot.state();
    let incoming = reverse && snapshot.is_directed();
    let narrow = state.distances_fit_u64();
    let ranks = if compute_ranks {
        Some(snapshot.node_ranks(slots))
    } else {
        snapshot.known_ranks(slots, false)
    };
    match ranks {
        Some(ranks) => {
            if narrow {
                dijkstra_with::<u64, _, _>(slots, state, incoming, &ranks, source, stop_at, work)
            } else {
                dijkstra_with::<u128, _, _>(slots, state, incoming, &ranks, source, stop_at, work)
            }
        }
        None => {
            let names = snapshot.names();
            let tie = ByName(&names);
            if narrow {
                dijkstra_with::<u64, _, _>(slots, state, incoming, &tie, source, stop_at, work)
            } else {
                dijkstra_with::<u128, _, _>(slots, state, incoming, &tie, source, stop_at, work)
            }
        }
    }
}

/// Dijkstra worker. `incoming` relaxes incoming instead of outgoing adjacency (reverse search
/// on a directed graph).
pub(crate) fn dijkstra_with<D: Dist, T: TieOrder, S: Slots>(
    slots: S,
    state: &GraphState,
    incoming: bool,
    tie: &T,
    source: Handle,
    stop_at: Option<Handle>,
    work: &mut Work,
) -> Result<PerNode<S, Vec<Label>>> {
    let mut labels = slots.array(Label::vacant());
    labels[source] = Label::new(0, NO_HANDLE)?;
    let mut heap: Heap<D, T::Key> = BinaryHeap::new();
    heap.push(Reverse((D::narrow(0), tie.key(source), source)));
    work.heap_pushes += 1;
    settle(state, incoming, tie, &mut labels, &mut heap, stop_at, work)?;
    Ok(labels)
}

/// The Dijkstra loop shared by fresh builds and the dense phase of incremental updates: pops
/// the smallest entry of `heap`, skips stale entries (the label improved after the push), stops
/// once `stop_at` is settled, and relaxes every arc of a settled vertex (incoming arcs with
/// `incoming`), writing a label only on strict improvement. `labels` has a slot for every node of
/// the version (vacant = not reached yet).
pub(crate) fn settle<D: Dist, T: TieOrder>(
    state: &GraphState,
    incoming: bool,
    tie: &T,
    labels: &mut impl IndexMut<Handle, Output = Label>,
    heap: &mut Heap<D, T::Key>,
    stop_at: Option<Handle>,
    work: &mut Work,
) -> Result<()> {
    let ticker = Ticker::new();
    while let Some(Reverse((d, _, x))) = heap.pop() {
        ticker.tick();
        work.heap_pops += 1;
        if labels[x].dist() != d.wide() {
            continue; // stale entry: the label improved after this push
        }
        if stop_at == Some(x) {
            break;
        }
        let out = if incoming { state.inc(x) } else { state.out(x) };
        work.scanned_edges += out.len() as u64;
        for a in out {
            let nd = d.plus(a.weight()).ok_or(Error::Overflow("distance"))?;
            let slot = &mut labels[a.node];
            if slot.is_vacant() || nd.wide() < slot.dist() {
                *slot = Label::new(nd.wide(), x)?;
                work.successful_relaxations += 1;
                heap.push(Reverse((nd, tie.key(a.node), a.node)));
                work.heap_pushes += 1;
            }
        }
    }
    Ok(())
}

/// One minimum-cost path `source → target` as a list of IDs: `[source]` if equal, `None` if
/// `target` exists but is unreachable. Uses the same tie policy as [`crate::ShortestPaths`].
pub fn shortest_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
) -> Result<Option<Vec<Arc<str>>>> {
    let s = snapshot.resolve(source)?;
    let t = snapshot.resolve(target)?;
    with_slots!(snapshot.state(), slots => shortest_path_in(slots, snapshot, s, t))
}

fn shortest_path_in(
    slots: impl Slots,
    snapshot: &Snapshot,
    s: Handle,
    t: Handle,
) -> Result<Option<Vec<Arc<str>>>> {
    let names = snapshot.names();
    // A single-pair query may settle only a few nodes: never pay for a rank table here.
    let labels = dijkstra_dense(
        slots,
        snapshot,
        s,
        Some(t),
        false,
        false,
        &mut Work::default(),
    )?;
    if labels[t].is_vacant() {
        return Ok(None);
    }
    let mut path = vec![t];
    let mut cur = t;
    while cur != s {
        cur = labels[cur].pred;
        path.push(cur);
    }
    path.reverse();
    Ok(Some(path.into_iter().map(|h| names.arc(h)).collect()))
}
