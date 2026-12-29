//! Components: connected, weakly and strongly connected, attracting and biconnected components,
//! the condensation, semiconnectedness and isolated nodes.
//!
//! Every component is a sorted list of node IDs and component lists are sorted by their member
//! lists (equivalently, by their smallest member).

use std::sync::Arc;

use super::frozen::{Frozen, NONE, Rows};
use super::{
    Edge, Nodes, check_memory, check_more_memory, require_directed, require_nodes,
    require_undirected, to_edge, to_groups, to_ids,
};
use crate::cancel::{self, Ticker};
use crate::error::Result;
use crate::graph::Snapshot;

/// Components of the underlying undirected graph, members sorted, ordered by smallest member.
pub(crate) fn weak_components(g: &Rows) -> Vec<Vec<usize>> {
    let n = g.n();
    let ticker = Ticker::new();
    let mut seen = vec![false; n];
    let mut out = Vec::new();
    let mut queue = Vec::new();
    for s in 0..n {
        if seen[s] {
            continue;
        }
        seen[s] = true;
        queue.clear();
        queue.push(s);
        let mut head = 0;
        while head < queue.len() {
            ticker.tick();
            let x = queue[head];
            head += 1;
            let ins: &[u32] = if g.directed { g.inc(x) } else { &[] };
            for ends in [g.out(x), ins] {
                for &y in ends {
                    let y = y as usize;
                    if !seen[y] {
                        seen[y] = true;
                        queue.push(y);
                    }
                }
            }
        }
        let mut members = queue.clone();
        members.sort_unstable();
        out.push(members);
    }
    out
}

/// `LimitExceeded` unless there is memory for a `T` for every two nodes that reach each other. A
/// result for all pairs holds more: see [`Pairs`].
pub(super) fn check_pairs<T>(g: &Frozen) -> Result<()> {
    let pairs: u128 = tarjan(g).iter().map(|c| (c.len() as u128).pow(2)).sum();
    check_memory(
        pairs * size_of::<(Arc<str>, T)>() as u128,
        format_args!("a result for {pairs} pairs of nodes"),
    )
}

/// The size of a result for all pairs of nodes while it grows. How many nodes reach each other one
/// way only and how long the paths are is known no sooner than the search from each source is done.
#[derive(Default)]
pub(super) struct Pairs {
    count: u128,
    bytes: u128,
}

impl Pairs {
    /// `LimitExceeded` unless there is memory for a row of `nodes` values `T` that hold `ids` node
    /// IDs together. To be asked before the row is made.
    pub(super) fn add_row<T>(&mut self, nodes: usize, ids: u128) -> Result<()> {
        let row = nodes as u128 * size_of::<(Arc<str>, T)>() as u128
            + ids * size_of::<Arc<str>>() as u128;
        self.count += nodes as u128;
        check_more_memory(
            self.bytes,
            row,
            format_args!("a result for at least {} pairs of nodes", self.count),
        )?;
        self.bytes += row;
        Ok(())
    }
}

/// How many IDs the paths to the `reached` nodes of an acyclic predecessor forest hold together.
/// `O(n)`.
pub(super) fn path_ids(pred: &[u32], reached: impl Fn(usize) -> bool) -> u128 {
    // The IDs on the path to a node, 0 before they are counted.
    let mut length = vec![0u32; pred.len()];
    let mut stack = Vec::new();
    let mut total = 0;
    for v in (0..pred.len()).filter(|&v| reached(v)) {
        let mut x = v;
        while length[x] == 0 && pred[x] != NONE {
            stack.push(x);
            x = pred[x] as usize;
        }
        length[x] = length[x].max(1);
        let mut ids = length[x];
        while let Some(y) = stack.pop() {
            ids += 1;
            length[y] = ids;
        }
        total += u128::from(length[v]);
    }
    total
}

/// Strongly connected components (connected components if undirected) by an iterative Tarjan
/// search, in reverse topological order of the condensation (sink components first); members
/// sorted.
pub(crate) fn tarjan(g: &Rows) -> Vec<Vec<usize>> {
    let n = g.n();
    let ticker = Ticker::new();
    let mut index = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut comps = Vec::new();
    let mut counter = 0u32;
    let mut call: Vec<(usize, usize)> = Vec::new();
    for s in 0..n {
        if index[s] != NONE {
            continue;
        }
        index[s] = counter;
        low[s] = counter;
        counter += 1;
        stack.push(s);
        on_stack[s] = true;
        call.push((s, 0));
        while let Some(&(v, pos)) = call.last() {
            ticker.tick();
            let nbrs = g.out(v);
            if pos < nbrs.len() {
                if let Some(top) = call.last_mut() {
                    top.1 += 1;
                }
                let w = nbrs[pos] as usize;
                if index[w] == NONE {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            call.pop();
            if let Some(&(p, _)) = call.last() {
                low[p] = low[p].min(low[v]);
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                comps.push(comp);
            }
        }
    }
    comps
}

/// Component label of every node for a list of disjoint components.
pub(crate) fn labels(n: usize, comps: &[Vec<usize>]) -> Vec<u32> {
    let mut label = vec![NONE; n];
    for (c, members) in comps.iter().enumerate() {
        for &v in members {
            label[v] = c as u32;
        }
    }
    label
}

/// Connected components of an undirected graph.
pub fn connected_components(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(to_groups(&g, weak_components(&g)))
}

/// Number of connected components of an undirected graph.
pub fn number_connected_components(snapshot: &Snapshot) -> Result<usize> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(weak_components(&g).len())
}

/// Whether an undirected graph is connected (`InvalidArgument` for a graph without nodes).
pub fn is_connected(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "connectivity")?;
    Ok(weak_components(&g).len() == 1)
}

/// Weakly connected components of a directed graph (components when edge direction is
/// ignored).
pub fn weakly_connected_components(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(to_groups(&g, weak_components(&g)))
}

/// Number of weakly connected components of a directed graph.
pub fn number_weakly_connected_components(snapshot: &Snapshot) -> Result<usize> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(weak_components(&g).len())
}

/// Whether a directed graph is weakly connected (`InvalidArgument` without nodes).
pub fn is_weakly_connected(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    require_nodes(&g, "connectivity")?;
    Ok(weak_components(&g).len() == 1)
}

/// Number of strongly connected components (connected components if undirected).
pub fn number_strongly_connected_components(snapshot: &Snapshot) -> usize {
    tarjan(&snapshot.frozen()).len()
}

/// Whether every node reaches every other node (`InvalidArgument` without nodes); for an
/// undirected graph, whether it is connected.
pub fn is_strongly_connected(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "connectivity")?;
    Ok(tarjan(&g).len() == 1)
}

/// The components of [`condensation`] and the arcs between them as component index pairs.
pub type Condensation = (Vec<Nodes>, Vec<(usize, usize)>);

/// Condensation of a directed graph: its strongly connected components (ordered by smallest
/// member, so component `i` is the `i`-th list) and the edges between them as sorted index
/// pairs `(i, j)`, which form a directed acyclic graph.
pub fn condensation(snapshot: &Snapshot) -> Result<Condensation> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let mut comps = tarjan(&g);
    cancel::sort(&mut comps);
    let label = labels(g.n(), &comps);
    let mut edges: Vec<(usize, usize)> = Vec::new();
    for u in 0..g.n() {
        for &v in g.out(u) {
            let (a, b) = (label[u] as usize, label[v as usize] as usize);
            if a != b {
                edges.push((a, b));
            }
        }
    }
    cancel::sort(&mut edges);
    edges.dedup();
    let members = comps.into_iter().map(|c| to_ids(&g, c)).collect();
    Ok((members, edges))
}

/// Attracting components of a directed graph: strongly connected components that no edge
/// leaves (a random walk that enters one never leaves it).
pub fn attracting_components(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let comps = tarjan(&g);
    let label = labels(g.n(), &comps);
    let attracting = comps
        .into_iter()
        .enumerate()
        .filter(|(c, members)| {
            members
                .iter()
                .all(|&u| g.out(u).iter().all(|&v| label[v as usize] as usize == *c))
        })
        .map(|(_, members)| members)
        .collect();
    Ok(to_groups(&g, attracting))
}

/// Number of attracting components of a directed graph.
pub fn number_attracting_components(snapshot: &Snapshot) -> Result<usize> {
    Ok(attracting_components(snapshot)?.len())
}

/// Whether a directed graph is one attracting component (strongly connected).
pub fn is_attracting_component(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let comps = attracting_components(snapshot)?;
    Ok(comps.len() == 1 && comps[0].len() == g.n())
}

/// Whether, for every pair of nodes, one reaches the other (`InvalidArgument` without nodes).
/// Directed graphs only.
pub fn is_semiconnected(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    require_nodes(&g, "connectivity")?;
    // Tarjan emits components sinks first, so the reverse is a topological order; the graph is
    // semiconnected iff consecutive components in it are joined by an edge.
    let mut comps = tarjan(&g);
    comps.reverse();
    let label = labels(g.n(), &comps);
    let mut linked = vec![false; comps.len()];
    for u in 0..g.n() {
        let a = label[u] as usize;
        for &v in g.out(u) {
            if label[v as usize] as usize == a + 1 {
                linked[a] = true;
            }
        }
    }
    Ok(linked.iter().take(comps.len() - 1).all(|&x| x))
}

/// Biconnected components as edge lists (iterative Hopcroft–Tarjan); self-loops are ignored.
fn biconnected(g: &Frozen) -> Vec<Vec<(usize, usize)>> {
    let n = g.n();
    let mut disc = vec![NONE; n];
    let mut low = vec![0u32; n];
    let mut time = 0u32;
    let mut edge_stack: Vec<(usize, usize)> = Vec::new();
    let mut comps = Vec::new();
    for root in 0..n {
        if disc[root] != NONE {
            continue;
        }
        disc[root] = time;
        low[root] = time;
        time += 1;
        let mut stack: Vec<(usize, usize, usize)> = vec![(usize::MAX, root, 0)];
        while let Some(&(parent, v, pos)) = stack.last() {
            let nbrs = g.out(v);
            if pos < nbrs.len() {
                if let Some(top) = stack.last_mut() {
                    top.2 += 1;
                }
                let w = nbrs[pos] as usize;
                if w == parent || w == v {
                    continue;
                }
                if disc[w] == NONE {
                    disc[w] = time;
                    low[w] = time;
                    time += 1;
                    edge_stack.push((v, w));
                    stack.push((v, w, 0));
                } else if disc[w] < disc[v] {
                    low[v] = low[v].min(disc[w]);
                    edge_stack.push((v, w));
                }
                continue;
            }
            stack.pop();
            if parent != usize::MAX {
                low[parent] = low[parent].min(low[v]);
                if low[v] >= disc[parent] {
                    let mut comp = Vec::new();
                    while let Some(e) = edge_stack.pop() {
                        comp.push(e);
                        if e == (parent, v) {
                            break;
                        }
                    }
                    comps.push(comp);
                }
            }
        }
    }
    comps
}

/// Biconnected components of an undirected graph as node lists: maximal subgraphs that stay
/// connected after removing any one node. A bridge forms a two-node component; isolated nodes
/// belong to none. Self-loops are ignored.
pub fn biconnected_components(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let groups = biconnected(&g)
        .into_iter()
        .map(|edges| {
            let mut nodes: Vec<usize> = edges.iter().flat_map(|&(u, v)| [u, v]).collect();
            nodes.sort_unstable();
            nodes.dedup();
            nodes
        })
        .collect();
    Ok(to_groups(&g, groups))
}

/// Biconnected components of an undirected graph as edge lists (`u <= v`, sorted), sorted by
/// their edge lists. Self-loops belong to no component.
pub fn biconnected_component_edges(snapshot: &Snapshot) -> Result<Vec<Vec<Edge>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut comps: Vec<Vec<(usize, usize)>> = biconnected(&g)
        .into_iter()
        .map(|edges| {
            let mut e: Vec<(usize, usize)> = edges
                .into_iter()
                .map(|(u, v)| (u.min(v), u.max(v)))
                .collect();
            cancel::sort(&mut e);
            e
        })
        .collect();
    cancel::sort(&mut comps);
    Ok(comps
        .into_iter()
        .map(|c| c.into_iter().map(|(u, v)| to_edge(&g, u, v)).collect())
        .collect())
}

/// Whether an undirected graph is biconnected: connected, with at least two nodes, and without
/// articulation points (a single edge counts as biconnected).
pub fn is_biconnected(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let comps = biconnected(&g);
    if comps.len() != 1 {
        return Ok(false);
    }
    let mut nodes: Vec<usize> = comps[0].iter().flat_map(|&(u, v)| [u, v]).collect();
    nodes.sort_unstable();
    nodes.dedup();
    Ok(nodes.len() == g.n())
}

/// Nodes without incident edges (a self-loop counts as an incident edge), sorted.
pub fn isolates(snapshot: &Snapshot) -> Vec<Arc<str>> {
    let g = snapshot.frozen();
    to_ids(&g, (0..g.n()).filter(|&v| g.degree(v) == 0))
}

/// Number of nodes without incident edges.
pub fn number_of_isolates(snapshot: &Snapshot) -> usize {
    let g = snapshot.frozen();
    (0..g.n()).filter(|&v| g.degree(v) == 0).count()
}

/// Whether `node` has no incident edges.
pub fn is_isolate(snapshot: &Snapshot, node: &str) -> Result<bool> {
    let g = snapshot.frozen();
    let v = g.index(node)?;
    Ok(g.degree(v) == 0)
}
