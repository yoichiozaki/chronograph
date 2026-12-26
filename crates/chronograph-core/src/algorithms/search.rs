//! Shared single- and multi-source searches: breadth-first hop counts or Dijkstra distances.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use super::frozen::{NONE, Rows};
use crate::cancel::{self, Ticker};

/// Distance of an unreached node.
pub(crate) const INF: u128 = u128::MAX;

/// Result of [`search`]: distances (`INF` = not reached) and predecessors (`NONE` for sources
/// and unreached nodes).
pub(crate) struct Tree {
    pub(crate) dist: Vec<u128>,
    pub(crate) pred: Vec<u32>,
}

impl Tree {
    /// Path from the nearest source to `t` as indexes (`t` must be reached).
    pub(crate) fn path(&self, t: usize) -> Vec<usize> {
        let mut path = vec![t];
        let mut cur = t;
        while self.pred[cur] != NONE {
            cur = self.pred[cur] as usize;
            path.push(cur);
        }
        path.reverse();
        path
    }
}

/// Breadth-first (`weighted == false`) or Dijkstra search from every node of `sources`,
/// following arcs backwards when `reverse` (directed graphs). Nodes beyond `cutoff` are not
/// reached; with `target` the search stops once that node is settled (other distances may then
/// be tentative). A label changes only on strict improvement and equal distances settle in
/// index order, so predecessors are deterministic.
pub(crate) fn search(
    g: &Rows,
    sources: &[usize],
    weighted: bool,
    reverse: bool,
    cutoff: Option<u128>,
    target: Option<usize>,
) -> Tree {
    let n = g.n();
    cancel::poll_by(n);
    let mut dist = vec![INF; n];
    let mut pred = vec![NONE; n];
    let mut starts: Vec<usize> = sources.to_vec();
    starts.sort_unstable();
    starts.dedup();
    let ticker = Ticker::new();
    if !weighted {
        let mut queue = VecDeque::new();
        for &s in &starts {
            dist[s] = 0;
            queue.push_back(s);
        }
        while let Some(x) = queue.pop_front() {
            ticker.tick();
            if target == Some(x) {
                break;
            }
            let dx = dist[x];
            if cutoff.is_some_and(|c| dx >= c) {
                continue;
            }
            for &y in g.adj(x, reverse).0 {
                let y = y as usize;
                if dist[y] == INF {
                    dist[y] = dx + 1;
                    pred[y] = x as u32;
                    queue.push_back(y);
                }
            }
        }
        return Tree { dist, pred };
    }
    let mut heap = BinaryHeap::new();
    for &s in &starts {
        dist[s] = 0;
        heap.push(Reverse((0u128, s as u32)));
    }
    while let Some(Reverse((d, x))) = heap.pop() {
        ticker.tick();
        let x = x as usize;
        if d > dist[x] {
            continue;
        }
        if target == Some(x) {
            break;
        }
        let (to, w) = g.adj(x, reverse);
        for (&y, &w) in to.iter().zip(w) {
            let nd = d + w as u128;
            if cutoff.is_some_and(|c| nd > c) {
                continue;
            }
            let y = y as usize;
            if nd < dist[y] {
                dist[y] = nd;
                pred[y] = x as u32;
                heap.push(Reverse((nd, y as u32)));
            }
        }
    }
    Tree { dist, pred }
}

/// Weight of one step: the edge weight, or 1 when unweighted.
#[inline]
pub(crate) fn step(weighted: bool, w: u64) -> u128 {
    if weighted { w as u128 } else { 1 }
}
