//! Spanning trees and other choices among the edges of an undirected graph.

use std::cmp::Ordering;

use super::{Cost, NO_NODE, Neighbors, Total};
use crate::cancel::{self, Ticker};
use crate::error::{Error, Result};

/// The edges of an undirected graph `(u, v)` with `u <= v`, in the order of `u` and of its list, each with
/// its place among the entries of all lists. `O(n + m)`.
pub fn undirected_edges(g: Neighbors<'_>) -> Vec<(u32, u32, usize)> {
    let mut edges = Vec::with_capacity(g.entry_count().div_ceil(2));
    for u in 0..g.node_count() {
        let list = g.of(u).iter().zip(g.entries(u));
        edges.extend(
            list.filter(|&(&v, _)| v as usize >= u)
                .map(|(&v, k)| (u as u32, v, k)),
        );
    }
    edges
}

/// Sets of nodes that grow together.
struct Groups {
    parent: Vec<u32>,
    size: Vec<u32>,
}

impl Groups {
    fn new(nodes: usize) -> Groups {
        Groups {
            parent: (0..nodes as u32).collect(),
            size: vec![1; nodes],
        }
    }

    fn of(&mut self, mut v: u32) -> u32 {
        while self.parent[v as usize] != v {
            let above = self.parent[self.parent[v as usize] as usize];
            self.parent[v as usize] = above;
            v = above;
        }
        v
    }

    /// Makes one set of those of `u` and `v`; whether they were two.
    fn join(&mut self, u: u32, v: u32) -> bool {
        let (mut a, mut b) = (self.of(u), self.of(v));
        if a == b {
            return false;
        }
        if self.size[a as usize] < self.size[b as usize] {
            (a, b) = (b, a);
        }
        self.parent[b as usize] = a;
        self.size[a as usize] += self.size[b as usize];
        true
    }
}

/// The places among `edges`, pairs of nodes below `nodes`, of those that Kruskal's method chooses for a
/// spanning forest of the lowest cost (the highest one with `maximum`), in the order in which it does: by
/// cost, and by place among equal ones. `InvalidArgument` unless every edge has a cost and joins two nodes.
/// `O(m log m)`.
pub fn kruskal<C: Cost>(
    nodes: usize,
    edges: &[(u32, u32)],
    costs: &[C],
    maximum: bool,
) -> Result<Vec<usize>> {
    if edges.len() != costs.len() {
        return Err(Error::InvalidArgument(format!(
            "{} costs for {} edges",
            costs.len(),
            edges.len()
        )));
    }
    if nodes >= NO_NODE as usize {
        return Err(Error::CapacityExceeded);
    }
    if let Some(&(u, v)) = edges.iter().find(|&&(u, v)| u.max(v) as usize >= nodes) {
        return Err(Error::InvalidArgument(format!(
            "edge ({u}, {v}) of a graph with {nodes} nodes"
        )));
    }
    let mut order: Vec<(C::Sum, usize)> = costs.iter().map(|c| c.alone()).zip(0..).collect();
    cancel::stable_sort_by(&mut order, |a, b| {
        let order = a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal);
        if maximum { order.reverse() } else { order }
    });
    let ticker = Ticker::new();
    let mut groups = Groups::new(nodes);
    let mut chosen = Vec::new();
    for (_, i) in order {
        ticker.tick();
        if chosen.len() + 1 >= nodes {
            break;
        }
        let (u, v) = edges[i];
        if groups.join(u, v) {
            chosen.push(i);
        }
    }
    Ok(chosen)
}

/// A maximal matching of an undirected graph: every edge, in the order of [`undirected_edges`], whose ends
/// are still free. `O(n + m)`.
pub fn maximal_matching(g: Neighbors<'_>) -> Vec<(u32, u32)> {
    let mut taken = vec![false; g.node_count()];
    let mut matching = Vec::new();
    for (u, v, _) in undirected_edges(g) {
        if u != v && !taken[u as usize] && !taken[v as usize] {
            taken[u as usize] = true;
            taken[v as usize] = true;
            matching.push((u, v));
        }
    }
    matching
}

/// A side, 1 or 0, for every node such that each edge joins two sides, in the order in which a search finds
/// that out, or `None` if there are none. The search begins on side 1 with the first node of each
/// component that has neighbors, and goes on with the node that it has found last. Nodes without
/// neighbors are on side 0 and come last. A directed graph has its incoming lists in `inc`. `O(n + m)`.
pub fn two_sides(out: Neighbors<'_>, inc: Option<Neighbors<'_>>) -> Option<Vec<(u32, u8)>> {
    const NONE: u8 = 2;
    let ticker = Ticker::new();
    let mut side = vec![NONE; out.node_count()];
    let mut placed = Vec::with_capacity(out.node_count());
    let mut stack = Vec::new();
    for start in 0..out.node_count() {
        if side[start] != NONE || out.of(start).is_empty() {
            continue;
        }
        side[start] = 1;
        placed.push((start as u32, 1));
        stack.push(start as u32);
        while let Some(v) = stack.pop() {
            ticker.tick();
            let other = 1 - side[v as usize];
            for g in inc.into_iter().chain([out]) {
                for &w in g.of(v as usize) {
                    if side[w as usize] == NONE {
                        side[w as usize] = other;
                        placed.push((w, other));
                        stack.push(w);
                    } else if side[w as usize] != other {
                        return None;
                    }
                }
            }
        }
    }
    let alone = (0..out.node_count()).filter(|&v| side[v] == NONE);
    placed.extend(alone.map(|v| (v as u32, 0)));
    Some(placed)
}

/// Whether one of the costs is less than 0.
pub fn has_negative<C: Cost>(costs: &[C]) -> bool {
    costs.iter().any(|c| c.alone().into() < Total::default())
}
