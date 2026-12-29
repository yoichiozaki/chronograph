//! Cycles.

use std::collections::{BTreeSet, HashSet};
use std::mem;

use super::{
    NO_NODE, NeighborLists, Neighbors, biconnected_component_edges, read,
    strongly_connected_components,
};
use crate::cancel::Ticker;
use crate::error::Result;

/// Cycles from which every cycle of an undirected graph follows by symmetric differences (Paton): for each
/// component from `root`, or from its last node, those that the edges beside a spanning tree close. A
/// self-loop is a cycle of its own.
pub fn cycle_basis(g: Neighbors<'_>, root: Option<usize>) -> Result<Vec<Vec<u32>>> {
    g.check(root)?;
    let ticker = Ticker::new();
    let n = g.node_count();
    let mut cycles = Vec::new();
    let mut found = vec![false; n];
    let mut parent = vec![NO_NODE; n];
    // The pairs `(v, u)` whose edge the search has come along from `u`.
    let mut used: HashSet<(u32, u32)> = HashSet::new();
    let mut stack = Vec::new();
    for root in root.into_iter().chain((0..n).rev()) {
        if mem::replace(&mut found[root], true) {
            continue;
        }
        parent[root] = root as u32;
        stack.push(root as u32);
        while let Some(v) = stack.pop() {
            read(&ticker, g.of(v as usize).len());
            for &w in g.of(v as usize) {
                if !mem::replace(&mut found[w as usize], true) {
                    parent[w as usize] = v;
                    stack.push(w);
                    used.insert((w, v));
                } else if w == v {
                    cycles.push(vec![v]);
                } else if !used.contains(&(v, w)) {
                    let mut cycle = vec![w, v];
                    let mut p = parent[v as usize];
                    while !used.contains(&(w, p)) {
                        ticker.tick();
                        cycle.push(p);
                        p = parent[p as usize];
                    }
                    cycle.push(p);
                    cycles.push(cycle);
                    used.insert((w, v));
                }
            }
        }
    }
    Ok(cycles)
}

/// The simple cycles of a graph with at least three nodes, or two if it is directed. There can be exponentially
/// many, and each is found when it is asked for.
///
/// NetworkX finds them in the order of Python's sets, which is none, and which node of a cycle comes first is
/// not defined either. Here both follow from the graph.
#[derive(Debug)]
pub struct SimpleCycles {
    directed: bool,
    limit: Option<usize>,
    /// Parts of the graph that no cycle leaves.
    parts: Vec<Part>,
    search: Option<Circuits>,
}

/// Some nodes and the edges between them that are left. In the lists, a node is its place among them.
#[derive(Debug)]
struct Part {
    nodes: Vec<u32>,
    lists: NeighborLists,
}

impl SimpleCycles {
    /// The cycles with at most `limit` nodes.
    pub fn new(g: Neighbors<'_>, directed: bool, limit: Option<usize>) -> Result<SimpleCycles> {
        let least = if directed { 2 } else { 3 };
        let mut cycles = SimpleCycles {
            directed,
            limit,
            parts: Vec::new(),
            search: None,
        };
        if limit.is_none_or(|limit| limit >= least) {
            let nodes: Vec<u32> = (0..g.node_count() as u32).collect();
            cycles.split(&nodes, g, |_, _| true)?;
        }
        Ok(cycles)
    }

    /// Adds the parts of a graph that have cycles: its strongly connected components, or its biconnected ones.
    /// Edges that are not `kept` and self-loops are left out.
    fn split(
        &mut self,
        nodes: &[u32],
        g: Neighbors<'_>,
        kept: impl Fn(u32, u32) -> bool,
    ) -> Result<()> {
        let ticker = Ticker::new();
        let n = g.node_count();
        let rest = lists((0..n).map(|v| {
            read(&ticker, g.of(v).len());
            let own = g.of(v).iter().copied();
            own.filter(move |&w| w as usize != v)
                .filter(|&w| kept(v as u32, w))
                .collect()
        }))?;
        let rest = rest.view();
        let mut place = vec![NO_NODE; n];
        if self.directed {
            for part in strongly_connected_components(rest) {
                if part.len() < 2 {
                    continue;
                }
                for (i, &v) in part.iter().enumerate() {
                    place[v as usize] = i as u32;
                }
                let own = lists(part.iter().map(|&v| {
                    let own = rest.of(v as usize).iter().map(|&w| place[w as usize]);
                    own.filter(|&w| w != NO_NODE).collect()
                }))?;
                part.iter().for_each(|&v| place[v as usize] = NO_NODE);
                self.add(nodes, &part, own);
            }
            return Ok(());
        }
        for edges in biconnected_component_edges(rest) {
            if edges.len() < 3 {
                continue;
            }
            let mut part = Vec::new();
            let mut own: Vec<Vec<u32>> = Vec::new();
            for &(u, v) in &edges {
                for w in [u, v] {
                    if place[w as usize] == NO_NODE {
                        place[w as usize] = part.len() as u32;
                        part.push(w);
                        own.push(Vec::new());
                    }
                }
                let (u, v) = (place[u as usize], place[v as usize]);
                own[u as usize].push(v);
                own[v as usize].push(u);
            }
            part.iter().for_each(|&v| place[v as usize] = NO_NODE);
            self.add(nodes, &part, lists(own.into_iter())?);
        }
        Ok(())
    }

    fn add(&mut self, nodes: &[u32], part: &[u32], lists: NeighborLists) {
        let nodes = part.iter().map(|&v| nodes[v as usize]).collect();
        self.parts.push(Part { nodes, lists });
    }
}

impl Iterator for SimpleCycles {
    type Item = Result<Vec<u32>>;

    fn next(&mut self) -> Option<Result<Vec<u32>>> {
        loop {
            if let Some(search) = &mut self.search {
                if let Some(found) = search.next() {
                    return Some(Ok(found));
                }
                self.search = None;
            }
            // Next, all cycles of a part through its first node or, in an undirected graph, through its first
            // edge. Without that, the part falls apart.
            let Part { nodes, lists } = self.parts.pop()?;
            let g = lists.view();
            let (path, split) = if self.directed {
                (vec![0], self.split(&nodes, g, |u, v| u != 0 && v != 0))
            } else {
                let next = g.of(0)[0];
                let kept = |u, v| (u, v) != (0, next) && (u, v) != (next, 0);
                (vec![0, next], self.split(&nodes, g, kept))
            };
            if let Err(error) = split {
                return Some(Err(error));
            }
            self.search = Some(Circuits::new(nodes, lists, path, self.limit));
        }
    }
}

fn lists(each: impl Iterator<Item = Vec<u32>>) -> Result<NeighborLists> {
    let (mut offsets, mut targets) = (vec![0], Vec::new());
    for list in each {
        targets.extend(list);
        offsets.push(targets.len());
    }
    NeighborLists::new(offsets, targets)
}

/// The ways from the end of a path back to its start (Johnson and, with a limit, Gupta and Suzumura).
#[derive(Debug)]
struct Circuits {
    nodes: Vec<u32>,
    lists: NeighborLists,
    path: Vec<u32>,
    on_path: Vec<bool>,
    /// For each node of the path from its last one at the beginning on, which neighbor comes next, and whether a
    /// way through it has led to the start.
    stack: Vec<(usize, bool)>,
    /// A path that ends at a node goes on only if it has fewer nodes than this: with more, or without a limit
    /// with any, it has not led to the start.
    lock: Vec<usize>,
    /// The nodes that have failed because a node was locked.
    behind: Vec<BTreeSet<u32>>,
    limit: Option<usize>,
}

impl Circuits {
    fn new(nodes: Vec<u32>, lists: NeighborLists, path: Vec<u32>, limit: Option<usize>) -> Self {
        let n = nodes.len();
        let limit = limit.filter(|&limit| limit < n);
        let mut circuits = Circuits {
            nodes,
            lists,
            stack: vec![(0, false)],
            on_path: vec![false; n],
            lock: vec![limit.unwrap_or(n); n],
            behind: vec![BTreeSet::new(); n],
            limit,
            path,
        };
        for &v in &circuits.path {
            circuits.on_path[v as usize] = true;
            circuits.lock[v as usize] = 0;
        }
        circuits
    }

    fn next(&mut self) -> Option<Vec<u32>> {
        let ticker = Ticker::new();
        let start = self.path[0];
        loop {
            ticker.tick();
            let first = self.stack.len() == 1;
            let (at, closed) = self.stack.last_mut()?;
            let v = self.path[self.path.len() - 1];
            if let Some(&w) = self.lists.view().of(v as usize).get(*at) {
                *at += 1;
                if w == start {
                    // (The edge that a path of an undirected graph begins with is no way back.)
                    if first && self.path.len() == 2 {
                        continue;
                    }
                    *closed = true;
                    let named = self.path.iter().map(|&v| self.nodes[v as usize]);
                    return Some(named.collect());
                }
                if self.path.len() < self.lock[w as usize] {
                    self.path.push(w);
                    self.on_path[w as usize] = true;
                    self.lock[w as usize] = self.limit.map_or(0, |_| self.path.len());
                    self.stack.push((0, false));
                }
                continue;
            }
            let closed = *closed;
            self.stack.pop();
            self.path.pop();
            self.on_path[v as usize] = false;
            if closed {
                if let Some((_, before)) = self.stack.last_mut() {
                    *before = true;
                }
                self.unlock(v, &ticker);
            } else {
                for &w in self.lists.view().of(v as usize) {
                    self.behind[w as usize].insert(v);
                }
            }
        }
    }

    /// Lets paths go through `v` again, from which the start can be reached, and through those that have failed
    /// because of it.
    fn unlock(&mut self, v: u32, ticker: &Ticker) {
        // Each with the fewest edges that it can be away from the start.
        let mut open = vec![(1, v)];
        while let Some((least, v)) = open.pop() {
            ticker.tick();
            let free = match self.limit {
                None => self.nodes.len(),
                Some(limit) => (limit + 1).saturating_sub(least),
            };
            if self.lock[v as usize] >= free {
                continue;
            }
            self.lock[v as usize] = free;
            if self.limit.is_none() {
                let behind = mem::take(&mut self.behind[v as usize]);
                open.extend(behind.into_iter().map(|w| (least, w)));
            } else {
                let behind = self.behind[v as usize].iter().copied();
                let off = behind.filter(|&w| !self.on_path[w as usize]);
                open.extend(off.map(|w| (least + 1, w)));
            }
        }
    }
}
