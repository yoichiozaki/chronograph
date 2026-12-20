//! Static structural algorithms on one snapshot: strongly connected components, topological
//! order and minimum spanning forests.
//!
//! All results are deterministic and independent of insertion order: components and orders
//! are expressed in external IDs compared by UTF-8 bytes, and ties are broken by ID.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::{Handle, NO_HANDLE};

const UNVISITED: u32 = u32::MAX;

/// An edge `(u, v, weight)` in external IDs.
pub type WeightedEdge = (Arc<str>, Arc<str>, u64);

/// Strongly connected components (Tarjan's algorithm with an explicit stack, no recursion).
/// On an undirected graph these are its connected components. Each component is sorted by ID;
/// components are ordered by their smallest ID. `O(n + m)` plus `O(n log n)` for sorting.
///
/// ```
/// use chronograph_core::{Graph, strongly_connected_components};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["a", "b", "c"])?;
/// g.add_edges([("a", "b", 1), ("b", "a", 1), ("b", "c", 1)])?;
/// let sccs = strongly_connected_components(&g.commit(""));
/// let ids: Vec<Vec<&str>> = sccs.iter().map(|c| c.iter().map(|s| &**s).collect()).collect();
/// assert_eq!(ids, [vec!["a", "b"], vec!["c"]]);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn strongly_connected_components(snapshot: &Snapshot) -> Vec<Vec<Arc<str>>> {
    let state = snapshot.state();
    let names = snapshot.names();
    let n = state.bound;
    let mut index = vec![UNVISITED; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<Handle> = Vec::new();
    let mut next_index = 0u32;
    let mut out: Vec<Vec<Arc<str>>> = Vec::new();
    // Call frames: (vertex, position of the next neighbor to visit).
    let mut frames: Vec<(Handle, usize)> = Vec::new();
    for (root, _) in state.nodes.iter() {
        if index[root] != UNVISITED {
            continue;
        }
        frames.push((root as Handle, 0));
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root as Handle);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut pos)) = frames.last_mut() {
            let adj = state.out(v);
            if let Some(a) = adj.get(*pos) {
                *pos += 1;
                let w = a.node as usize;
                if index[w] == UNVISITED {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(a.node);
                    on_stack[w] = true;
                    frames.push((a.node, 0));
                } else if on_stack[w] {
                    low[v as usize] = low[v as usize].min(index[w]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent as usize] = low[parent as usize].min(low[v as usize]);
            }
            if low[v as usize] == index[v as usize] {
                let mut comp = Vec::new();
                loop {
                    let w = stack.pop().expect("Tarjan stack holds the component");
                    on_stack[w as usize] = false;
                    comp.push(names.arc(w));
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                out.push(comp);
            }
        }
    }
    out.sort_unstable_by(|a, b| a[0].cmp(&b[0]));
    out
}

/// The lexicographically smallest topological order of a directed acyclic graph (Kahn's
/// algorithm, always taking the smallest available ID). `RequiresDirected` for undirected
/// graphs; `NotAcyclic` with one directed cycle (`[a, ..., a]`, a self-loop is `[a, a]`) if the
/// graph has one. `O((n + m) log n)`.
///
/// ```
/// use chronograph_core::{Error, Graph, topological_sort};
///
/// let mut g = Graph::directed();
/// g.add_nodes(["shirt", "tie", "jacket", "belt"])?;
/// g.add_edges([("shirt", "tie", 1), ("tie", "jacket", 1), ("belt", "jacket", 1)])?;
/// let order = topological_sort(&g.commit(""))?;
/// assert_eq!(order.iter().map(|s| &**s).collect::<Vec<_>>(), ["belt", "shirt", "tie", "jacket"]);
/// g.add_edge("jacket", "shirt", 1)?;
/// assert!(matches!(topological_sort(&g.commit("")), Err(Error::NotAcyclic { .. })));
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn topological_sort(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    if !snapshot.is_directed() {
        return Err(Error::RequiresDirected);
    }
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot
        .tie_ranks(true)
        .expect("rank table is computed on request");
    let mut indegree = vec![0usize; state.bound];
    let mut heap = BinaryHeap::new();
    for (h, _) in state.nodes.iter() {
        indegree[h] = state.inc(h as Handle).len();
        if indegree[h] == 0 {
            heap.push(Reverse((ranks[h], h as Handle)));
        }
    }
    let mut order = Vec::with_capacity(state.node_count());
    while let Some(Reverse((_, x))) = heap.pop() {
        order.push(x);
        for a in state.out(x) {
            let d = &mut indegree[a.node as usize];
            *d -= 1;
            if *d == 0 {
                heap.push(Reverse((ranks[a.node as usize], a.node)));
            }
        }
    }
    if order.len() == state.node_count() {
        return Ok(order.into_iter().map(|h| names.arc(h)).collect());
    }
    // Every remaining node keeps an incoming arc from another remaining node: walk backwards
    // from the smallest remaining ID until a node repeats.
    let start = state
        .nodes
        .iter()
        .map(|(h, _)| h as Handle)
        .filter(|&h| indegree[h as usize] > 0)
        .min_by_key(|&h| ranks[h as usize])
        .expect("a cycle leaves nodes behind");
    let mut position = vec![NO_HANDLE; state.bound];
    let mut walk = Vec::new();
    let mut x = start;
    while position[x as usize] == NO_HANDLE {
        position[x as usize] = walk.len() as Handle;
        walk.push(x);
        x = state
            .inc(x)
            .iter()
            .map(|a| a.node)
            .find(|&p| indegree[p as usize] > 0)
            .expect("remaining nodes have a remaining predecessor");
    }
    // `walk` follows arcs backwards; the cycle is its suffix from `x`, reversed.
    let mut cycle: Vec<String> = walk[position[x as usize] as usize..]
        .iter()
        .rev()
        .map(|&h| names.get(h).to_string())
        .collect();
    cycle.push(cycle[0].clone());
    Err(Error::NotAcyclic { cycle })
}

/// Minimum spanning forest of an undirected graph (Kruskal). Edges of equal weight are taken in
/// `(u, v)` ID order, which makes the forest unique. Returns `(u, v, weight)` with `u <= v`,
/// sorted by `(u, v)`; self-loops never belong to a forest. `RequiresUndirected` for directed
/// graphs. `O(m log m)`.
///
/// ```
/// use chronograph_core::{Graph, minimum_spanning_forest};
///
/// let mut g = Graph::undirected();
/// g.add_nodes(["a", "b", "c", "d"])?;
/// g.add_edges([("a", "b", 4), ("b", "c", 1), ("a", "c", 2), ("c", "d", 7)])?;
/// let forest = minimum_spanning_forest(&g.commit(""))?;
/// let total: u64 = forest.iter().map(|e| e.2).sum();
/// assert_eq!(total, 10);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn minimum_spanning_forest(snapshot: &Snapshot) -> Result<Vec<WeightedEdge>> {
    if snapshot.is_directed() {
        return Err(Error::RequiresUndirected);
    }
    let state = snapshot.state();
    let names = snapshot.names();
    let ranks = snapshot
        .tie_ranks(true)
        .expect("rank table is computed on request");
    let mut edges: Vec<(u64, u32, u32, Handle, Handle)> = Vec::with_capacity(state.edge_count);
    for (h, _) in state.nodes.iter() {
        let u = h as Handle;
        for a in state.out(u) {
            let (ru, rv) = (ranks[u as usize], ranks[a.node as usize]);
            if ru < rv {
                edges.push((a.weight(), ru, rv, u, a.node));
            }
        }
    }
    edges.sort_unstable();
    let mut parent: Vec<Handle> = (0..state.bound as Handle).collect();
    fn root(parent: &mut [Handle], mut x: Handle) -> Handle {
        while parent[x as usize] != x {
            let up = parent[parent[x as usize] as usize];
            parent[x as usize] = up;
            x = up;
        }
        x
    }
    let mut forest = Vec::new();
    for (w, _, _, u, v) in edges {
        let (ru, rv) = (root(&mut parent, u), root(&mut parent, v));
        if ru != rv {
            parent[ru as usize] = rv;
            forest.push((names.arc(u), names.arc(v), w));
        }
    }
    forest.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Ok(forest)
}
