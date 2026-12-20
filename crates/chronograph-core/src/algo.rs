//! Static algorithms on one snapshot: BFS, iterative DFS and Dijkstra.
//!
//! Determinism policy (shared by every algorithm in this crate):
//! * neighbors are visited in UTF-8 byte order of their external IDs (bucket order);
//! * priority-queue ties on equal distance are broken by external ID;
//! * a label changes only on strict improvement.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::{GraphState, Snapshot};
use crate::pvec::Slot;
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
    let mut seen = vec![false; state.bound];
    let mut order = Vec::new();
    let mut queue = VecDeque::new();
    seen[s as usize] = true;
    queue.push_back(s);
    while let Some(x) = queue.pop_front() {
        order.push(x);
        for a in state.out(x) {
            let y = a.node as usize;
            if !seen[y] {
                seen[y] = true;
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
    let mut seen = vec![false; state.bound];
    let mut order = vec![s];
    seen[s as usize] = true;
    // Frame: (vertex, index of the next neighbor to examine).
    let mut stack: Vec<(Handle, usize)> = vec![(s, 0)];
    while let Some(frame) = stack.last_mut() {
        let out = state.out(frame.0);
        if frame.1 < out.len() {
            let y = out[frame.1].node;
            frame.1 += 1;
            if !seen[y as usize] {
                seen[y as usize] = true;
                order.push(y);
                stack.push((y, 0));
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

pub(crate) type Heap<'n> = BinaryHeap<Reverse<(u128, &'n str, Handle)>>;

/// Full Dijkstra over dense arrays. Stops early once `stop_at` is settled.
pub(crate) fn dijkstra_dense(
    state: &GraphState,
    names: &NamesView,
    source: Handle,
    stop_at: Option<Handle>,
    work: &mut Work,
) -> Result<Vec<Label>> {
    let mut labels = vec![Label::vacant(); state.bound];
    labels[source as usize] = Label::new(0, NO_HANDLE)?;
    let mut heap: Heap<'_> = BinaryHeap::new();
    heap.push(Reverse((0, names.get(source), source)));
    work.heap_pushes += 1;
    while let Some(Reverse((d, _, x))) = heap.pop() {
        work.heap_pops += 1;
        if labels[x as usize].dist() != d {
            continue; // stale entry: the label improved after this push
        }
        if stop_at == Some(x) {
            break;
        }
        let out = state.out(x);
        work.scanned_edges += out.len() as u64;
        for a in out {
            let nd = d
                .checked_add(a.weight() as u128)
                .ok_or(Error::Overflow("distance"))?;
            let slot = &mut labels[a.node as usize];
            if slot.is_vacant() || nd < slot.dist() {
                *slot = Label::new(nd, x)?;
                work.successful_relaxations += 1;
                heap.push(Reverse((nd, names.get(a.node), a.node)));
                work.heap_pushes += 1;
            }
        }
    }
    Ok(labels)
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
    let names = snapshot.names();
    let labels = dijkstra_dense(snapshot.state(), &names, s, Some(t), &mut Work::default())?;
    if labels[t as usize].is_vacant() {
        return Ok(None);
    }
    let mut path = vec![t];
    let mut cur = t;
    while cur != s {
        cur = labels[cur as usize].pred;
        path.push(cur);
    }
    path.reverse();
    Ok(Some(path.into_iter().map(|h| names.arc(h)).collect()))
}
