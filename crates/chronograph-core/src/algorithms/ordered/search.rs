//! Breadth-first and depth-first searches.

use super::reached::Reached;
use super::{Neighbors, read};
use crate::cancel::Ticker;
use crate::error::Result;

/// Tree edges `(parent, child)` of a breadth-first search from `source`, in the order in which it finds
/// the children. With a `depth_limit`, no node at that depth is expanded. `O(n + m)`.
pub fn bfs_edges(
    g: Neighbors<'_>,
    source: usize,
    depth_limit: Option<usize>,
) -> Result<Vec<(u32, u32)>> {
    g.check([source])?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    reached.insert(source as u32);
    let mut edges = Vec::new();
    let mut layer = vec![source as u32];
    for _ in 0..depth_limit.unwrap_or(usize::MAX) {
        let found = edges.len();
        for &u in &layer {
            let list = g.of(u as usize);
            read(&ticker, list.len());
            for &v in list {
                if reached.insert(v) {
                    edges.push((u, v));
                }
            }
        }
        if edges.len() == found {
            break;
        }
        layer.clear();
        layer.extend(edges[found..].iter().map(|e| e.1));
    }
    Ok(edges)
}

/// The nodes that a breadth-first search from `source` finds, nearest first, each with its number of
/// hops: all nodes at most `cutoff` hops away. `O(n + m)`.
pub fn hops(g: Neighbors<'_>, source: usize, cutoff: Option<usize>) -> Result<Vec<(u32, u32)>> {
    g.check([source])?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    reached.insert(source as u32);
    let mut hops = vec![0u32];
    let mut head = 0;
    while let Some(&v) = reached.nodes().get(head) {
        let level = hops[head] + 1;
        if cutoff.is_some_and(|limit| level as usize > limit) {
            break;
        }
        head += 1;
        let list = g.of(v as usize);
        read(&ticker, list.len());
        for &w in list {
            if reached.insert(w) {
                hops.push(level);
            }
        }
    }
    Ok(reached.into_nodes().into_iter().zip(hops).collect())
}

/// Breadth-first searches one after the other in the same graph, which share their memory.
pub(crate) struct Search {
    /// The number of the last search that has seen a node.
    seen: Vec<u32>,
    searches: u32,
    /// The nodes of the last search, in the order in which it found them.
    nodes: Vec<u32>,
    /// Where each layer begins among them.
    layers: Vec<usize>,
}

impl Search {
    /// For a graph with `nodes` nodes.
    pub(crate) fn new(nodes: usize) -> Search {
        Search {
            seen: vec![0; nodes],
            searches: 0,
            nodes: Vec::new(),
            layers: Vec::new(),
        }
    }

    /// Searches from `source`, a node of the graph `g`, as far as `cutoff` hops.
    pub(crate) fn run(&mut self, g: Neighbors<'_>, source: usize, cutoff: Option<usize>) {
        let ticker = Ticker::new();
        if self.searches == u32::MAX {
            self.seen.fill(0);
            self.searches = 0;
        }
        self.searches += 1;
        self.seen[source] = self.searches;
        self.nodes.clear();
        self.nodes.push(source as u32);
        self.layers.clear();
        self.layers.push(0);
        let mut begin = 0;
        for _ in 0..cutoff.unwrap_or(usize::MAX) {
            let end = self.nodes.len();
            for i in begin..end {
                let list = g.of(self.nodes[i] as usize);
                read(&ticker, list.len());
                for &v in list {
                    if self.seen[v as usize] != self.searches {
                        self.seen[v as usize] = self.searches;
                        self.nodes.push(v);
                    }
                }
            }
            if self.nodes.len() == end {
                break;
            }
            self.layers.push(end);
            begin = end;
        }
    }

    /// The nodes that the last search found at each number of hops, from 0 on.
    pub(crate) fn layers(&self) -> impl Iterator<Item = &[u32]> + '_ {
        let ends = self
            .layers
            .iter()
            .skip(1)
            .copied()
            .chain([self.nodes.len()]);
        self.layers
            .iter()
            .zip(ends)
            .map(|(&a, b)| &self.nodes[a..b])
    }
}

/// The layers of a breadth-first search: `first`, whose nodes must differ, then every node in the layer of
/// its number of hops from the nearest one of them, in the order in which the search finds it. `O(n + m)`.
pub fn bfs_layers(g: Neighbors<'_>, first: &[u32]) -> Result<Vec<Vec<u32>>> {
    g.check(first.iter().map(|&v| v as usize))?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    for &v in first {
        reached.insert(v);
    }
    let mut layers = Vec::new();
    let mut layer = first.to_vec();
    while !layer.is_empty() {
        let mut next = Vec::new();
        for &u in &layer {
            let list = g.of(u as usize);
            read(&ticker, list.len());
            next.extend(list.iter().filter(|&&v| reached.insert(v)));
        }
        layers.push(std::mem::replace(&mut layer, next));
    }
    Ok(layers)
}

/// What an edge is to a breadth-first search (see [`bfs_labeled_edges`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BfsLabel {
    /// It leads to a node that the search has not seen.
    Tree,
    /// It joins two nodes of the same depth.
    Level,
    /// It leads one layer on, to a node that another edge has reached first.
    Forward,
    /// It leads back (directed graphs only).
    Reverse,
}

/// Every edge that a breadth-first search from `sources`, whose nodes must differ, comes by, with its
/// label. An undirected edge has a label in the direction in which the search sees it first. `O(n + m)`.
pub fn bfs_labeled_edges(
    g: Neighbors<'_>,
    directed: bool,
    sources: &[u32],
) -> Result<Vec<(u32, u32, BfsLabel)>> {
    g.check(sources.iter().map(|&v| v as usize))?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    for &s in sources {
        reached.insert(s);
    }
    // How far each of them is away, by number.
    let mut depth = vec![0u32; reached.nodes().len()];
    let mut head = 0;
    let mut out = Vec::new();
    while let Some(&u) = reached.nodes().get(head) {
        let list = g.of(u as usize);
        read(&ticker, list.len());
        let du = depth[head];
        for &v in list {
            let label = match reached.number(v) {
                None => {
                    reached.insert(v);
                    depth.push(du + 1);
                    BfsLabel::Tree
                }
                // Every edge of an undirected graph has its label once one of its ends is done.
                Some(i) if du == depth[i] && (directed || i >= head) => BfsLabel::Level,
                Some(i) if du < depth[i] => BfsLabel::Forward,
                Some(i) if du > depth[i] && directed => BfsLabel::Reverse,
                Some(_) => continue,
            };
            out.push((u, v, label));
        }
        head += 1;
    }
    Ok(out)
}

/// A path with the fewest edges from `source` to `target`, or `None`: a breadth-first search from each of the two,
/// which takes a layer at a time from the side that has the smaller one. `out` and `inc` are the
/// outgoing and the incoming lists. `O(n + m)`, and far less for nodes that are near.
pub fn bidirectional_path(
    out: Neighbors<'_>,
    inc: Neighbors<'_>,
    source: usize,
    target: usize,
) -> Result<Option<Vec<u32>>> {
    out.check([source, target])?;
    inc.check([source, target])?;
    Ok(meet(
        out,
        inc,
        (source as u32, target as u32),
        |_| true,
        |_, _| true,
    ))
}

/// [`bidirectional_path`] in the part of the graph with the nodes and the edges for which `node` and `edge`
/// are true (an edge as the pair of its ends in its direction).
pub(super) fn meet(
    out: Neighbors<'_>,
    inc: Neighbors<'_>,
    (source, target): (u32, u32),
    node: impl Fn(u32) -> bool,
    edge: impl Fn(u32, u32) -> bool,
) -> Option<Vec<u32>> {
    if source == target {
        return Some(vec![source]);
    }
    let ticker = Ticker::new();
    /// The nodes that one of the searches has reached, each with the one from which it came there, by number. An end of
    /// the path has itself.
    struct Side {
        reached: Reached,
        from: Vec<u32>,
        fringe: Vec<u32>,
    }
    impl Side {
        fn new(nodes: usize, end: u32) -> Side {
            let mut reached = Reached::new(nodes);
            reached.insert(end);
            let (from, fringe) = (vec![end], vec![end]);
            Side {
                reached,
                from,
                fringe,
            }
        }

        /// The nodes from `v` to the end, without `v`.
        fn back(&self, mut v: u32) -> impl Iterator<Item = u32> + '_ {
            std::iter::from_fn(move || {
                let next = self.from[self.reached.number(v)?];
                (next != v).then(|| {
                    v = next;
                    next
                })
            })
        }
    }
    let mut forward = Side::new(out.node_count(), source);
    let mut backward = Side::new(out.node_count(), target);
    let found = 'search: loop {
        if forward.fringe.is_empty() || backward.fringe.is_empty() {
            return None;
        }
        let ahead = forward.fringe.len() <= backward.fringe.len();
        let (g, own, other) = if ahead {
            (out, &mut forward, &backward)
        } else {
            (inc, &mut backward, &forward)
        };
        for v in std::mem::take(&mut own.fringe) {
            let list = g.of(v as usize);
            read(&ticker, list.len());
            for &w in list {
                let allowed = if ahead { edge(v, w) } else { edge(w, v) };
                if !allowed || !node(w) {
                    continue;
                }
                if own.reached.insert(w) {
                    own.from.push(v);
                    own.fringe.push(w);
                }
                if other.reached.number(w).is_some() {
                    break 'search w;
                }
            }
        }
    };
    let mut path: Vec<u32> = forward.back(found).collect();
    path.reverse();
    path.push(found);
    path.extend(backward.back(found));
    Some(path)
}

/// The predecessors of nodes on their shortest paths from some sources. A place is one in `nodes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Predecessors {
    /// The nodes that were reached, in the order in which the search found them: the sources come first.
    pub nodes: Vec<u32>,
    /// How many of them are sources.
    pub sources: usize,
    /// For each of `nodes` the places of its predecessors, in the order in which the search found them.
    pub lists: Vec<Vec<u32>>,
}

impl Predecessors {
    /// The place of `v`, if it was reached. `O(n)`.
    pub fn place(&self, v: usize) -> Option<usize> {
        self.nodes.iter().position(|&u| u as usize == v)
    }

    /// The predecessors of the node at a place.
    pub fn of(&self, place: usize) -> impl Iterator<Item = u32> + '_ {
        self.lists[place].iter().map(|&p| self.nodes[p as usize])
    }
}

/// For every node that a breadth-first search from `source` finds all of its predecessors on paths with the fewest
/// edges, and its number of hops, parallel to [`Predecessors::nodes`]. `O(n + m)`.
pub fn bfs_all_predecessors(
    g: Neighbors<'_>,
    source: usize,
    cutoff: Option<usize>,
) -> Result<(Predecessors, Vec<u32>)> {
    g.check([source])?;
    let ticker = Ticker::new();
    let mut reached = Reached::new(g.node_count());
    reached.insert(source as u32);
    let (mut hops, mut lists) = (vec![0u32], vec![Vec::new()]);
    let mut head = 0;
    while let Some(&v) = reached.nodes().get(head) {
        let level = hops[head] + 1;
        if cutoff.is_some_and(|limit| level as usize > limit) {
            break;
        }
        let list = g.of(v as usize);
        read(&ticker, list.len());
        for &w in list {
            match reached.number(w) {
                None => {
                    reached.insert(w);
                    hops.push(level);
                    lists.push(vec![head as u32]);
                }
                Some(i) if hops[i] == level => lists[i].push(head as u32),
                Some(_) => {}
            }
        }
        head += 1;
    }
    let predecessors = Predecessors {
        nodes: reached.into_nodes(),
        sources: 1,
        lists,
    };
    Ok((predecessors, hops))
}

/// What a step of a depth-first search is (see [`dfs_labeled_edges`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DfsLabel {
    /// To a node that the search has not seen, or the start of a tree (from a node to itself).
    Forward,
    /// An edge to a node that it has seen.
    Nontree,
    /// Back from a node whose edges are done, or the end of a tree.
    Reverse,
    /// Back from a node at the depth limit, whose edges are not looked at.
    ReverseDepthLimit,
}

/// Every step of a depth-first search, from `source` or, without one, from every node that it has not seen yet.
/// `O(n + m)`.
pub fn dfs_labeled_edges(
    g: Neighbors<'_>,
    source: Option<usize>,
    depth_limit: Option<usize>,
) -> Result<Vec<(u32, u32, DfsLabel)>> {
    let mut out = Vec::new();
    dfs(g, source, depth_limit, |u, v, label| {
        out.push((u, v, label))
    })?;
    Ok(out)
}

/// Tree edges `(parent, child)` of the search of [`dfs_labeled_edges`], in the order in which it finds the
/// children. `O(n + m)`.
pub fn dfs_edges(
    g: Neighbors<'_>,
    source: Option<usize>,
    depth_limit: Option<usize>,
) -> Result<Vec<(u32, u32)>> {
    let mut out = Vec::new();
    dfs(g, source, depth_limit, |u, v, label| {
        if label == DfsLabel::Forward && u != v {
            out.push((u, v));
        }
    })?;
    Ok(out)
}

/// The nodes in the order in which the search of [`dfs_labeled_edges`] finds them. `O(n + m)`.
pub fn dfs_preorder(
    g: Neighbors<'_>,
    source: Option<usize>,
    depth_limit: Option<usize>,
) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    dfs(g, source, depth_limit, |_, v, label| {
        if label == DfsLabel::Forward {
            out.push(v);
        }
    })?;
    Ok(out)
}

/// The nodes in the order in which the search of [`dfs_labeled_edges`] is done with their edges. The nodes at
/// the depth limit are not among them. `O(n + m)`.
pub fn dfs_postorder(
    g: Neighbors<'_>,
    source: Option<usize>,
    depth_limit: Option<usize>,
) -> Result<Vec<u32>> {
    let mut out = Vec::new();
    dfs(g, source, depth_limit, |_, v, label| {
        if label == DfsLabel::Reverse {
            out.push(v);
        }
    })?;
    Ok(out)
}

/// Calls `step(u, v, label)` for every step of a depth-first search.
fn dfs(
    g: Neighbors<'_>,
    source: Option<usize>,
    depth_limit: Option<usize>,
    mut step: impl FnMut(u32, u32, DfsLabel),
) -> Result<()> {
    g.check(source)?;
    let ticker = Ticker::new();
    let n = g.node_count();
    let limit = depth_limit.unwrap_or(n);
    let mut reached = Reached::new(n);
    // The nodes on the way from the start, each with its next neighbor's place in its list.
    let mut stack: Vec<(u32, usize)> = Vec::new();
    for start in source.map_or(0..n, |s| s..s + 1) {
        let start = start as u32;
        if !reached.insert(start) {
            continue;
        }
        step(start, start, DfsLabel::Forward);
        stack.push((start, 0));
        while let Some(&mut (parent, ref mut next)) = stack.last_mut() {
            ticker.tick();
            let list = g.of(parent as usize);
            let mut deeper = None;
            while let Some(&child) = list.get(*next) {
                *next += 1;
                if !reached.insert(child) {
                    step(parent, child, DfsLabel::Nontree);
                    continue;
                }
                step(parent, child, DfsLabel::Forward);
                deeper = Some(child);
                break;
            }
            match deeper {
                Some(child) if stack.len() < limit => stack.push((child, 0)),
                Some(child) => step(parent, child, DfsLabel::ReverseDepthLimit),
                None => {
                    stack.pop();
                    if let Some(&(before, _)) = stack.last() {
                        step(before, parent, DfsLabel::Reverse);
                    }
                }
            }
        }
        step(start, start, DfsLabel::Reverse);
    }
    Ok(())
}
