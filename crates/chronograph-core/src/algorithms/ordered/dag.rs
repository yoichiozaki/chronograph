//! Directed acyclic graphs.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};

use super::{Cost, Neighbors, read};
use crate::cancel::Ticker;
use crate::error::{Error, Result};

/// Some nodes in groups or in a row, and whether that is all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sorted<T> {
    /// The groups or nodes.
    pub items: Vec<T>,
    /// Whether every node is there. Those that are not lie on a cycle or behind one.
    pub complete: bool,
}

/// The number of incoming entries of every node.
fn indegrees(out: Neighbors<'_>) -> Vec<u32> {
    let mut count = vec![0; out.node_count()];
    for v in 0..out.node_count() {
        for &w in out.of(v) {
            count[w as usize] += 1;
        }
    }
    count
}

/// The generations of a directed graph: first the nodes without incoming edges, then always those whose
/// incoming edges all come from generations before, in the order in which the last of them is removed.
/// `O(n + m)`.
pub fn topological_generations(out: Neighbors<'_>) -> Sorted<Vec<u32>> {
    let ticker = Ticker::new();
    let n = out.node_count();
    let mut left = indegrees(out);
    let mut generation: Vec<u32> = (0..n as u32).filter(|&v| left[v as usize] == 0).collect();
    let mut done = 0;
    let mut generations = Vec::new();
    while !generation.is_empty() {
        let mut next = Vec::new();
        for &v in &generation {
            let list = out.of(v as usize);
            read(&ticker, list.len());
            for &w in list {
                left[w as usize] -= 1;
                if left[w as usize] == 0 {
                    next.push(w);
                }
            }
        }
        done += generation.len();
        generations.push(std::mem::replace(&mut generation, next));
    }
    Sorted {
        items: generations,
        complete: done == n,
    }
}

/// The topological order that takes among the nodes that can come next always the one with the lowest
/// `rank`, and of several the first one. `InvalidArgument` unless there is a rank for every node.
/// `O(m + n log n)`.
pub fn ranked_topological_sort(out: Neighbors<'_>, rank: &[u32]) -> Result<Sorted<u32>> {
    let n = out.node_count();
    if rank.len() != n {
        return Err(Error::InvalidArgument(format!(
            "{} ranks for {n} nodes",
            rank.len()
        )));
    }
    let ticker = Ticker::new();
    let mut left = indegrees(out);
    let mut ready: BinaryHeap<Reverse<(u32, u32)>> = (0..n as u32)
        .filter(|&v| left[v as usize] == 0)
        .map(|v| Reverse((rank[v as usize], v)))
        .collect();
    let mut items = Vec::with_capacity(n);
    while let Some(Reverse((_, v))) = ready.pop() {
        items.push(v);
        let list = out.of(v as usize);
        read(&ticker, list.len());
        for &w in list {
            left[w as usize] -= 1;
            if left[w as usize] == 0 {
                ready.push(Reverse((rank[w as usize], w)));
            }
        }
    }
    let complete = items.len() == n;
    Ok(Sorted { items, complete })
}

/// The longest path of a directed acyclic graph by the sum of its costs: `inc` are the incoming lists
/// with their costs, `order` a topological order. A path that has a negative cost begins anew. Of several
/// longest ones it is the one whose last node comes first in `order`, and the same goes for the
/// neighbors in a list. `None` if `order` leaves out a node or is no topological order. `O(n + m)`.
pub fn longest_path<C: Cost>(
    inc: Neighbors<'_>,
    costs: &[C],
    order: &[u32],
) -> Result<Option<Vec<u32>>> {
    inc.check_costs(costs)?;
    inc.check(order.iter().map(|&v| v as usize))?;
    let ticker = Ticker::new();
    let n = inc.node_count();
    let zero = C::Sum::default();
    // For every node the length of the longest path that ends there and the node before it, or itself.
    let mut best: Vec<Option<(C::Sum, u32)>> = vec![None; n];
    let mut end: Option<(C::Sum, u32)> = None;
    let mut placed = 0;
    for &v in order {
        let entries = inc.entries(v as usize);
        read(&ticker, entries.len());
        let mut longest: Option<(C::Sum, u32)> = None;
        for (&u, &cost) in inc.of(v as usize).iter().zip(&costs[entries]) {
            let Some((before, _)) = best[u as usize] else {
                return Ok(None);
            };
            let length = cost.after(before);
            if longest.is_none_or(|(most, _)| length > most) {
                longest = Some((length, u));
            }
        }
        let own = longest
            .filter(|(length, _)| length.partial_cmp(&zero) != Some(Ordering::Less))
            .unwrap_or((zero, v));
        placed += usize::from(best[v as usize].replace(own).is_none());
        if end.is_none_or(|(most, _)| own.0 > most) {
            end = Some((own.0, v));
        }
    }
    if placed != n || order.len() != n {
        return Ok(None);
    }
    let Some((_, mut v)) = end else {
        return Ok(Some(Vec::new()));
    };
    let mut path = vec![v];
    while let Some((_, before)) = best[v as usize]
        && before != v
    {
        path.push(before);
        v = before;
    }
    path.reverse();
    Ok(Some(path))
}

/// The costs of the edges of a path, which are looked up in the lists `g`. `None` if one of them is
/// missing. `O(m)` for the lists of its nodes.
pub fn costs_along<C: Cost>(g: Neighbors<'_>, costs: &[C], path: &[u32]) -> Result<Option<Vec<C>>> {
    g.check_costs(costs)?;
    g.check(path.iter().map(|&v| v as usize))?;
    let ticker = Ticker::new();
    let cost = |pair: &[u32]| {
        let list = g.of(pair[0] as usize);
        read(&ticker, list.len());
        let place = list.iter().position(|&w| w == pair[1])?;
        Some(costs[g.entries(pair[0] as usize).start + place])
    };
    Ok(path.windows(2).map(cost).collect())
}

/// The greatest common divisor of the lengths of all cycles of a strongly connected directed graph, 0 if
/// there is none. `InvalidArgument` without nodes. `O(n + m)`.
pub fn period(out: Neighbors<'_>) -> Result<u32> {
    out.check([0])?;
    let mut level = vec![0u32; out.node_count()];
    for (u, v) in super::bfs_edges(out, 0, None)? {
        level[v as usize] = level[u as usize] + 1;
    }
    let ticker = Ticker::new();
    let mut divisor = 0;
    for u in 0..out.node_count() {
        let list = out.of(u);
        read(&ticker, list.len());
        for &v in list {
            let (mut a, mut b) = (divisor, (level[u] + 1).abs_diff(level[v as usize]));
            while b != 0 {
                (a, b) = (b, a % b);
            }
            divisor = a;
        }
    }
    Ok(divisor)
}

/// All topological orders of a directed graph, one at a time (Knuth and Szwarcfiter). There can be `n!` of them.
#[derive(Debug)]
pub struct TopologicalSorts {
    /// How many edges lead to each node from nodes that are not in the order.
    left: Vec<u32>,
    /// The nodes that can come next.
    open: VecDeque<u32>,
    order: Vec<u32>,
    /// The nodes with which the choice at each place of the order began.
    first: Vec<u32>,
    state: Sorting,
}

#[derive(Debug)]
enum Sorting {
    Forth,
    Back,
    Done,
}

impl TopologicalSorts {
    /// Before the first order of a graph.
    pub fn new(out: Neighbors<'_>) -> TopologicalSorts {
        let left = indegrees(out);
        TopologicalSorts {
            open: (0..left.len() as u32)
                .filter(|&v| left[v as usize] == 0)
                .collect(),
            left,
            order: Vec::new(),
            first: Vec::new(),
            state: Sorting::Forth,
        }
    }

    /// One more order of the same graph, None if there is none. It is not complete if the graph has a cycle, and
    /// then it is the last one.
    pub fn next(&mut self, out: Neighbors<'_>) -> Option<Sorted<u32>> {
        let ticker = Ticker::new();
        loop {
            match self.state {
                Sorting::Done => return None,
                Sorting::Forth if self.order.len() == out.node_count() => {
                    self.state = Sorting::Back;
                    return Some(Sorted {
                        items: self.order.clone(),
                        complete: true,
                    });
                }
                Sorting::Forth => {
                    let Some(v) = self.open.pop_back() else {
                        self.state = Sorting::Done;
                        return Some(Sorted {
                            items: self.order.clone(),
                            complete: false,
                        });
                    };
                    read(&ticker, out.of(v as usize).len());
                    for &w in out.of(v as usize) {
                        self.left[w as usize] -= 1;
                        if self.left[w as usize] == 0 {
                            self.open.push_back(w);
                        }
                    }
                    self.order.push(v);
                    if self.first.len() < self.order.len() {
                        self.first.push(v);
                    }
                }
                Sorting::Back => {
                    // Takes nodes back until another one can come at the place of one of them.
                    while let Some(v) = self.order.pop() {
                        read(&ticker, out.of(v as usize).len());
                        for &w in out.of(v as usize) {
                            self.left[w as usize] += 1;
                        }
                        while self.open.back().is_some_and(|&w| self.left[w as usize] > 0) {
                            self.open.pop_back();
                        }
                        self.open.push_front(v);
                        if self.open.back() != self.first.last() {
                            break;
                        }
                        self.first.pop();
                    }
                    self.state = if self.first.is_empty() {
                        Sorting::Done
                    } else {
                        Sorting::Forth
                    };
                }
            }
        }
    }
}
