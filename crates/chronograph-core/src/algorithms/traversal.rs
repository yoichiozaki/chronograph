//! Traversals: breadth- and depth-first orders, trees and layers, reachability.
//!
//! Neighbors are visited in ID order. Depth limits follow NetworkX: a limit `d` reports tree
//! edges up to depth `d` and expands no node at depth `d`. The depth-first traversals expand their
//! start nodes also with the limit 0, as NetworkX does, so it gives what the limit 1 gives.

use std::sync::Arc;

use super::components::bucket_sort;
use super::frozen::{Frozen, Rows};
use super::search::{INF, search};
use super::{Edge, NodeMap, require_undirected, to_ids, to_map};
use crate::cancel::Ticker;
use crate::error::Result;
use crate::graph::Snapshot;

fn bfs_tree_edges(
    g: &Frozen,
    source: usize,
    reverse: bool,
    depth_limit: Option<usize>,
) -> Vec<(usize, usize)> {
    let limit = depth_limit.unwrap_or(usize::MAX);
    let mut seen = vec![false; g.n()];
    seen[source] = true;
    let mut edges = Vec::new();
    let mut layer = vec![source];
    let mut depth = 0;
    while !layer.is_empty() && depth < limit {
        let mut next = Vec::new();
        for &x in &layer {
            for &y in g.adj(x, reverse).0 {
                let y = y as usize;
                if !seen[y] {
                    seen[y] = true;
                    next.push(y);
                    edges.push((x, y));
                }
            }
        }
        layer = next;
        depth += 1;
    }
    edges
}

/// Breadth-first tree edges `(parent, child)` from `source`, in visit order. With `reverse`, a
/// directed graph is searched against edge direction. `O(n + m)`.
pub fn bfs_edges(
    snapshot: &Snapshot,
    source: &str,
    reverse: bool,
    depth_limit: Option<usize>,
) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    let reverse = reverse && g.directed;
    Ok(bfs_tree_edges(&g, s, reverse, depth_limit)
        .into_iter()
        .map(|(u, v)| (g.id(u), g.id(v)))
        .collect())
}

/// Breadth-first layers from a set of sources: layer 0 holds the sources, layer `k` the nodes
/// at `k` hops from the nearest source. Each layer is sorted by ID. `O(n + m)`.
pub fn bfs_layers(snapshot: &Snapshot, sources: &[&str]) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    let starts = g.indexes(sources)?;
    let tree = search(&g, &starts, false, false, None, None);
    let mut layers: Vec<Vec<usize>> = Vec::new();
    for v in 0..g.n() {
        if tree.dist[v] != INF {
            let d = tree.dist[v] as usize;
            if layers.len() <= d {
                layers.resize_with(d + 1, Vec::new);
            }
            layers[d].push(v);
        }
    }
    Ok(layers.into_iter().map(|l| to_ids(&g, l)).collect())
}

/// Parent of every node reached by a breadth-first search from `source` (the source has none).
pub fn bfs_predecessors(
    snapshot: &Snapshot,
    source: &str,
    depth_limit: Option<usize>,
) -> Result<NodeMap<Arc<str>>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    Ok(predecessors(&g, bfs_tree_edges(&g, s, false, depth_limit)))
}

fn predecessors(g: &Frozen, mut edges: Vec<(usize, usize)>) -> NodeMap<Arc<str>> {
    bucket_sort(&mut edges, g.n(), |&(_, child)| child);
    to_map(g, edges.into_iter().map(|(p, c)| (c, g.id(p))))
}

fn successors(
    g: &Frozen,
    edges: Vec<(usize, usize)>,
    source: Option<usize>,
) -> NodeMap<Vec<Arc<str>>> {
    let mut children = vec![Vec::new(); g.n()];
    for (p, c) in edges {
        children[p].push(g.id(c));
    }
    to_map(
        g,
        children
            .into_iter()
            .enumerate()
            .filter(|(p, row)| !row.is_empty() || Some(*p) == source),
    )
}

/// Children of every node in the breadth-first tree from `source`, each list in visit order.
/// Other nodes without children are omitted, but the source is always present (as NetworkX
/// reports it).
pub fn bfs_successors(
    snapshot: &Snapshot,
    source: &str,
    depth_limit: Option<usize>,
) -> Result<NodeMap<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    Ok(successors(
        &g,
        bfs_tree_edges(&g, s, false, depth_limit),
        Some(s),
    ))
}

/// Events of a depth-first search, with NetworkX's depth semantics.
struct Dfs {
    /// Tree edges in discovery order.
    edges: Vec<(usize, usize)>,
    preorder: Vec<usize>,
    /// Nodes whose expansion finished (nodes cut by the depth limit are not expanded).
    postorder: Vec<usize>,
}

fn dfs_run(g: &Rows, source: Option<usize>, depth_limit: Option<usize>) -> Dfs {
    let n = g.n();
    let ticker = Ticker::new();
    let limit = depth_limit.unwrap_or(n.max(1));
    let mut seen = vec![false; n];
    let mut run = Dfs {
        edges: Vec::new(),
        preorder: Vec::new(),
        postorder: Vec::new(),
    };
    let starts: Vec<usize> = match source {
        Some(s) => vec![s],
        None => (0..n).collect(),
    };
    for start in starts {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        run.preorder.push(start);
        // Frames: (node, next neighbor position); depth = stack length.
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some(&(x, mut pos)) = stack.last() {
            ticker.tick();
            let nbrs = g.out(x);
            let mut next = None;
            while pos < nbrs.len() {
                let y = nbrs[pos] as usize;
                pos += 1;
                if seen[y] {
                    continue;
                }
                seen[y] = true;
                run.edges.push((x, y));
                run.preorder.push(y);
                if stack.len() < limit {
                    next = Some(y);
                    break;
                }
            }
            if let Some(frame) = stack.last_mut() {
                frame.1 = pos;
            }
            match next {
                Some(y) => stack.push((y, 0)),
                None => {
                    stack.pop();
                    run.postorder.push(x);
                }
            }
        }
    }
    run
}

fn optional_index(g: &Frozen, source: Option<&str>) -> Result<Option<usize>> {
    source.map(|s| g.index(s)).transpose()
}

/// Depth-first tree edges in discovery order, from `source` or, without one, from every
/// unvisited node in ID order. A depth limit of 0 counts as 1. `O(n + m)`.
pub fn dfs_edges(
    snapshot: &Snapshot,
    source: Option<&str>,
    depth_limit: Option<usize>,
) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let run = dfs_run(&g, optional_index(&g, source)?, depth_limit);
    Ok(run
        .edges
        .into_iter()
        .map(|(u, v)| (g.id(u), g.id(v)))
        .collect())
}

/// Depth-first preorder (see [`dfs_edges`] for the start nodes).
pub fn dfs_preorder_nodes(
    snapshot: &Snapshot,
    source: Option<&str>,
    depth_limit: Option<usize>,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let run = dfs_run(&g, optional_index(&g, source)?, depth_limit);
    Ok(to_ids(&g, run.preorder))
}

/// Depth-first postorder (see [`dfs_edges`]). As in NetworkX, nodes reached exactly at the
/// depth limit are not expanded and do not appear, except for the start nodes.
pub fn dfs_postorder_nodes(
    snapshot: &Snapshot,
    source: Option<&str>,
    depth_limit: Option<usize>,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let run = dfs_run(&g, optional_index(&g, source)?, depth_limit);
    Ok(to_ids(&g, run.postorder))
}

/// Parent of every node in the depth-first forest (roots have none).
pub fn dfs_predecessors(
    snapshot: &Snapshot,
    source: Option<&str>,
    depth_limit: Option<usize>,
) -> Result<NodeMap<Arc<str>>> {
    let g = snapshot.frozen();
    let run = dfs_run(&g, optional_index(&g, source)?, depth_limit);
    Ok(predecessors(&g, run.edges))
}

/// Children of every node in the depth-first forest, in discovery order (nodes without
/// children are omitted).
pub fn dfs_successors(
    snapshot: &Snapshot,
    source: Option<&str>,
    depth_limit: Option<usize>,
) -> Result<NodeMap<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    let run = dfs_run(&g, optional_index(&g, source)?, depth_limit);
    Ok(successors(&g, run.edges, None))
}

/// The nodes that a search from `v` reaches, itself included, in ID order.
fn reach(g: &Frozen, v: usize, reverse: bool) -> impl Iterator<Item = usize> {
    let tree = search(g, &[v], false, reverse, None, None);
    (0..g.n()).filter(move |&x| tree.dist[x] != INF)
}

/// Nodes reachable from `node`, excluding it, sorted (its component if undirected). `O(n + m)`.
pub fn descendants(snapshot: &Snapshot, node: &str) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let v = g.index(node)?;
    Ok(to_ids(&g, reach(&g, v, false).filter(|&x| x != v)))
}

/// Nodes that can reach `node`, excluding it, sorted (its component if undirected).
pub fn ancestors(snapshot: &Snapshot, node: &str) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let v = g.index(node)?;
    Ok(to_ids(&g, reach(&g, v, g.directed).filter(|&x| x != v)))
}

/// Whether `target` is reachable from `source` (a node always reaches itself).
pub fn has_path(snapshot: &Snapshot, source: &str, target: &str) -> Result<bool> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let tree = search(&g, &[s], false, false, None, Some(t));
    Ok(tree.dist[t] != INF)
}

/// The connected component containing `node`, sorted. Undirected graphs only.
pub fn node_connected_component(snapshot: &Snapshot, node: &str) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let v = g.index(node)?;
    Ok(to_ids(&g, reach(&g, v, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_maps_keep_child_order_and_only_bfs_includes_empty_roots() {
        let mut graph = crate::Graph::new(true);
        graph.add_nodes(["z", "d", "b", "a"]).unwrap();
        graph
            .add_edges([("z", "d", 1), ("z", "b", 1), ("b", "a", 1)])
            .unwrap();
        let s = graph.commit("tree");
        let children = bfs_successors(&s, "z", None).unwrap();
        assert_eq!(children, dfs_successors(&s, Some("z"), None).unwrap());
        assert_eq!(
            children["z"].iter().map(AsRef::as_ref).collect::<Vec<_>>(),
            ["b", "d"]
        );
        assert!(bfs_successors(&s, "a", None).unwrap()["a"].is_empty());
        assert!(dfs_successors(&s, Some("a"), None).unwrap().is_empty());
        let parents = bfs_predecessors(&s, "z", None).unwrap();
        assert_eq!(parents, dfs_predecessors(&s, Some("z"), None).unwrap());
        assert_eq!(&*parents["a"], "b");
    }
}
