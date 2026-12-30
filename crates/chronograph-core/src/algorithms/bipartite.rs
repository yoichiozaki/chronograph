//! Bipartite graphs: recognition and two-coloring, maximum matching (Hopcroft–Karp), minimum
//! vertex cover (König), minimum-weight full matching (successive shortest paths with
//! potentials, the Jonker–Volgenant approach for sparse graphs), projections and density.
//!
//! Directed graphs are bipartite when their underlying undirected graph is. Functions that need
//! the two sides take `top_nodes`; without it the sides come from a two-coloring, which must be
//! unique (the graph connected) where the result depends on it.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;

use super::frozen::Frozen;
use super::potentials::reduced;
use super::{Edge, Halves, NodeMap, new_snapshot, require_undirected, to_ids, to_map};
use crate::cancel::Large;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Two-coloring of the underlying undirected graph as NetworkX's `bipartite.color`: each
/// component's first node (in ID order) with out-edges gets 1, nodes without edges 0. `None` if
/// the graph is not bipartite (a self-loop never is).
fn two_color(g: &Frozen) -> Option<Vec<u8>> {
    let n = g.n();
    let mut color = vec![u8::MAX; n];
    for s in 0..n {
        if color[s] != u8::MAX || g.out(s).is_empty() {
            continue;
        }
        color[s] = 1;
        let mut stack = vec![s];
        while let Some(v) = stack.pop() {
            let ins: &[u32] = if g.directed { g.inc(v) } else { &[] };
            for &w in g.out(v).iter().chain(ins) {
                let w = w as usize;
                if color[w] == u8::MAX {
                    color[w] = 1 - color[v];
                    stack.push(w);
                } else if color[w] == color[v] {
                    return None;
                }
            }
        }
    }
    for c in &mut color {
        if *c == u8::MAX {
            *c = 0;
        }
    }
    Some(color)
}

/// Whether the graph (its underlying undirected graph, if directed) is bipartite.
pub fn is_bipartite(snapshot: &Snapshot) -> bool {
    two_color(&snapshot.frozen()).is_some()
}

/// A two-coloring `{node: 0 or 1}` (see the module notes); `InvalidArgument` if the graph is
/// not bipartite.
pub fn bipartite_color(snapshot: &Snapshot) -> Result<NodeMap<u8>> {
    let g = snapshot.frozen();
    let color = two_color(&g).ok_or_else(not_bipartite)?;
    Ok(to_map(&g, color.into_iter().enumerate()))
}

fn not_bipartite() -> Error {
    Error::InvalidArgument("the graph is not bipartite".into())
}

/// Whether `nodes` is one side of a bipartition: no edge joins two of them, nor two of the
/// other nodes.
pub fn is_bipartite_node_set(snapshot: &Snapshot, nodes: &[&str]) -> Result<bool> {
    let g = snapshot.frozen();
    let side = side_of(&g, nodes)?;
    Ok(g.edge_list()
        .into_iter()
        .all(|(u, v, _)| side[u] != side[v]))
}

fn side_of(g: &Frozen, nodes: &[&str]) -> Result<Vec<bool>> {
    let mut side = vec![false; g.n()];
    for v in g.indexes(nodes)? {
        side[v] = true;
    }
    Ok(side)
}

/// Resolves the top side: from `top_nodes` (validated), else from a two-coloring with the smallest
/// node of each component on top. There may be only one component if `require_unique`.
fn top_side(g: &Frozen, top_nodes: Option<&[&str]>, require_unique: bool) -> Result<Vec<bool>> {
    if let Some(top) = top_nodes {
        let side = side_of(g, top)?;
        if !g
            .edge_list()
            .into_iter()
            .all(|(u, v, _)| side[u] != side[v])
        {
            return Err(Error::InvalidArgument(
                "top_nodes is not one side of a bipartition".into(),
            ));
        }
        return Ok(side);
    }
    let color = two_color(g).ok_or_else(not_bipartite)?;
    let components = super::components::weak_components(g);
    if require_unique && components.len() > 1 {
        return Err(Error::InvalidArgument(
            "the bipartition of a disconnected graph is ambiguous; pass top_nodes".into(),
        ));
    }
    let mut side = vec![false; g.n()];
    for nodes in components {
        let top = color[nodes[0]];
        for v in nodes {
            side[v] = color[v] == top;
        }
    }
    Ok(side)
}

/// The two sides `(top, bottom)` of a bipartite graph, each sorted: `top_nodes` and the rest,
/// or from the two-coloring (the side of the smallest node is top), which requires a connected
/// graph.
pub fn bipartite_sets(snapshot: &Snapshot, top_nodes: Option<&[&str]>) -> Result<Halves> {
    let g = snapshot.frozen();
    let side = top_side(&g, top_nodes, true)?;
    Ok((
        to_ids(&g, (0..g.n()).filter(|&v| side[v])),
        to_ids(&g, (0..g.n()).filter(|&v| !side[v])),
    ))
}

/// Undirected neighbors of a node (both directions if directed).
fn nbrs(g: &Frozen, v: usize) -> Vec<usize> {
    g.both(v).into_iter().map(|u| u as usize).collect()
}

/// Maximum-cardinality matching of a bipartite graph (Hopcroft–Karp, `O(m sqrt(n))`), as
/// `(top, bottom)` pairs sorted by the top node. Without `top_nodes` the
/// smallest node of each component is on top.
pub fn hopcroft_karp_matching(
    snapshot: &Snapshot,
    top_nodes: Option<&[&str]>,
) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    let top = top_side(&g, top_nodes, false)?;
    let pairs = hopcroft_karp(&g, &top);
    Ok(pairs.into_iter().map(|(u, v)| (g.id(u), g.id(v))).collect())
}

fn hopcroft_karp(g: &Frozen, top: &[bool]) -> Vec<(usize, usize)> {
    let n = g.n();
    let adj: Vec<Vec<usize>> = (0..n)
        .map(|v| if top[v] { nbrs(g, v) } else { Vec::new() })
        .collect();
    let mut mate = vec![usize::MAX; n];
    let mut dist = vec![usize::MAX; n];
    loop {
        g.tick_by(n / 64);
        // Layers from free top nodes.
        let mut queue = VecDeque::new();
        for v in 0..n {
            if top[v] && mate[v] == usize::MAX {
                dist[v] = 0;
                queue.push_back(v);
            } else {
                dist[v] = usize::MAX;
            }
        }
        let mut shortest = usize::MAX;
        while let Some(u) = queue.pop_front() {
            if dist[u] >= shortest {
                break;
            }
            g.tick_by(1 + adj[u].len() / 64);
            for &w in &adj[u] {
                match mate[w] {
                    usize::MAX => shortest = dist[u] + 1,
                    m if dist[u] + 1 < shortest && dist[m] == usize::MAX => {
                        dist[m] = dist[u] + 1;
                        queue.push_back(m);
                    }
                    _ => {}
                }
            }
        }
        if shortest == usize::MAX {
            break;
        }
        // Disjoint shortest augmenting paths by iterative depth-first search.
        let mut next = vec![0usize; n];
        for s in 0..n {
            if !top[s] || mate[s] != usize::MAX {
                continue;
            }
            let mut stack = vec![s];
            let mut path: Vec<usize> = Vec::new();
            while let Some(&u) = stack.last() {
                g.tick();
                if next[u] == adj[u].len() {
                    dist[u] = usize::MAX;
                    stack.pop();
                    path.pop();
                    continue;
                }
                let w = adj[u][next[u]];
                next[u] += 1;
                match mate[w] {
                    usize::MAX => {
                        if dist[u] + 1 != shortest {
                            continue;
                        }
                        path.push(w);
                        g.tick_by(path.len() / 64);
                        // Augment along the stack: stack[i] -> path[i].
                        for (i, &x) in stack.iter().enumerate() {
                            let y = path[i];
                            mate[x] = y;
                            mate[y] = x;
                        }
                        break;
                    }
                    m if dist[m] < shortest && dist[m] == dist[u] + 1 => {
                        path.push(w);
                        stack.push(m);
                    }
                    _ => {}
                }
            }
        }
    }
    (0..n)
        .filter(|&v| top[v] && mate[v] != usize::MAX)
        .map(|v| (v, mate[v]))
        .collect()
}

/// Minimum vertex cover of a bipartite graph from a maximum matching (König's theorem): its
/// size equals the matching's. `matching` must be a maximum matching (for example from
/// [`hopcroft_karp_matching`]): `InvalidArgument` if a pair is not an edge, a node is matched
/// twice, or an alternating path from an unmatched top node reaches an unmatched bottom node
/// (the matching is not maximum, so König's construction would not give a minimum cover).
/// Sorted. Without `top_nodes` the sides are those of [`hopcroft_karp_matching`].
pub fn bipartite_vertex_cover(
    snapshot: &Snapshot,
    matching: &[(&str, &str)],
    top_nodes: Option<&[&str]>,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let top = top_side(&g, top_nodes, false)?;
    let n = g.n();
    let mut mate = vec![usize::MAX; n];
    for (u, v) in matching {
        let (a, b) = (g.index(u)?, g.index(v)?);
        if !(g.has_edge(a, b) || g.has_edge(b, a)) {
            return Err(Error::InvalidArgument(format!(
                "the matching pair ({u:?}, {v:?}) is not an edge"
            )));
        }
        for x in [a, b] {
            if mate[x] != usize::MAX {
                return Err(Error::InvalidArgument(format!(
                    "{:?} is matched twice",
                    &*g.ids[x]
                )));
            }
        }
        mate[a] = b;
        mate[b] = a;
    }
    // Z: reachable from free top nodes by alternating paths.
    let mut z = vec![false; n];
    let mut stack: Vec<usize> = (0..n)
        .filter(|&v| top[v] && mate[v] == usize::MAX)
        .collect();
    for &v in &stack {
        z[v] = true;
    }
    while let Some(u) = stack.pop() {
        if top[u] {
            for w in nbrs(&g, u) {
                if !z[w] && mate[u] != w {
                    if mate[w] == usize::MAX {
                        return Err(Error::InvalidArgument(format!(
                            "the matching is not maximum: an augmenting path ends at {:?}",
                            &*g.ids[w]
                        )));
                    }
                    z[w] = true;
                    stack.push(w);
                }
            }
        } else if mate[u] != usize::MAX && !z[mate[u]] {
            z[mate[u]] = true;
            stack.push(mate[u]);
        }
    }
    Ok(to_ids(
        &g,
        (0..n).filter(|&v| if top[v] { !z[v] } else { z[v] }),
    ))
}

/// Minimum-weight full matching of a bipartite graph: every node of the smaller side matched,
/// minimizing total weight (successive shortest augmenting paths with potentials, `O(k m log n)`
/// for `k` matched nodes). `InvalidArgument` if no full matching exists. `(top, bottom)` pairs
/// sorted by the top node, and the total weight.
pub fn minimum_weight_full_matching(
    snapshot: &Snapshot,
    top_nodes: Option<&[&str]>,
    weighted: bool,
) -> Result<(u128, Vec<Edge>)> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let top = top_side(&g, top_nodes, true)?;
    let n = g.n();
    let tops = top.iter().filter(|&&t| t).count();
    // Rows: the smaller side.
    let row_side = tops <= n - tops;
    let is_row = |v: usize| top[v] == row_side;
    let cost = |u: usize, v: usize| -> i128 {
        if weighted {
            i128::from(g.weight(u, v).unwrap_or(0))
        } else {
            1
        }
    };
    // See `potentials.rs`.
    let mut pot = vec![0i128; n];
    let mut mate = vec![usize::MAX; n];
    for s in (0..n).filter(|&v| is_row(v)) {
        g.tick_by(n / 64);
        // Dijkstra over reduced costs from row s; columns reached through unmatched edges,
        // rows through matched ones.
        let mut dist = vec![i128::MAX; n];
        let mut pred = vec![usize::MAX; n];
        let mut done = vec![false; n];
        let mut heap = BinaryHeap::new();
        dist[s] = 0;
        heap.push(Reverse((0i128, s)));
        let mut target = usize::MAX;
        while let Some(Reverse((d, x))) = heap.pop() {
            if done[x] || d > dist[x] {
                continue;
            }
            done[x] = true;
            if !is_row(x) {
                if mate[x] == usize::MAX {
                    target = x;
                    break;
                }
                let r = mate[x];
                let nd = d + reduced(-cost(r, x), pot[x], pot[r]);
                if nd < dist[r] {
                    dist[r] = nd;
                    pred[r] = x;
                    heap.push(Reverse((nd, r)));
                }
                continue;
            }
            for &y in g.out(x) {
                let y = y as usize;
                if y == x || mate[x] == y {
                    continue;
                }
                let nd = d + reduced(cost(x, y), pot[x], pot[y]);
                if nd < dist[y] {
                    dist[y] = nd;
                    pred[y] = x;
                    heap.push(Reverse((nd, y)));
                }
            }
        }
        if target == usize::MAX {
            return Err(Error::InvalidArgument(
                "the graph has no full matching".into(),
            ));
        }
        let reach = dist[target];
        for v in 0..n {
            pot[v] += if done[v] { dist[v].min(reach) } else { reach };
        }
        // Augment: target <- row <- column <- ... <- s.
        let mut y = target;
        while y != usize::MAX {
            let x = pred[y];
            let prev = pred[x];
            mate[x] = y;
            mate[y] = x;
            y = if x == s { usize::MAX } else { prev };
        }
    }
    let mut total = 0u128;
    let mut pairs = Vec::new();
    for v in 0..n {
        if top[v] && mate[v] != usize::MAX {
            total += if weighted {
                u128::from(g.weight(v, mate[v]).unwrap_or(0))
            } else {
                1
            };
            pairs.push((g.id(v), g.id(mate[v])));
        }
    }
    Ok((total, pairs))
}

/// Projection of a bipartite (undirected) graph onto `nodes`: an edge between two of them when
/// they share a neighbor, weighted by the number of shared neighbors when `weighted` (else 1).
/// A new snapshot.
pub fn bipartite_projected_graph(
    snapshot: &Snapshot,
    nodes: &[&str],
    weighted: bool,
) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut keep = g.indexes(nodes)?;
    keep.sort_unstable();
    keep.dedup();
    let mut inside = vec![false; g.n()];
    for &v in &keep {
        inside[v] = true;
    }
    let mut count = vec![0u64; g.n()];
    let mut edges = Large::new(Vec::new());
    for &u in &keep {
        let mut touched = Vec::new();
        for &x in g.out(u) {
            for &v in g.out(x as usize) {
                let v = v as usize;
                if inside[v] && v > u {
                    if count[v] == 0 {
                        touched.push(v);
                    }
                    count[v] += 1;
                }
            }
        }
        touched.sort_unstable();
        edges
            .try_reserve(touched.len())
            .map_err(|_| Error::Overflow("edge count"))?;
        for v in touched {
            edges.push((g.id(u), g.id(v), if weighted { count[v] } else { 1 }));
            count[v] = 0;
        }
    }
    let ids: Vec<Arc<str>> = keep.iter().map(|&v| g.id(v)).collect();
    new_snapshot(false, &ids, &edges, "bipartite projection")
}

/// Density of a bipartite graph with one side `nodes`: `m / (|top| |bottom|)` (halved if
/// directed); 0 without edges. `InvalidArgument` if an edge joins two nodes of `nodes` or two
/// of the others (`nodes` is then not one side of a bipartition, and the ratio means nothing or
/// divides by zero).
pub fn bipartite_density(snapshot: &Snapshot, nodes: &[&str]) -> Result<f64> {
    let g = snapshot.frozen();
    let inside = side_of(&g, nodes)?;
    let m = g.edges as f64;
    if m == 0.0 {
        return Ok(0.0);
    }
    if g.edge_list()
        .into_iter()
        .any(|(u, v, _)| inside[u] == inside[v])
    {
        return Err(Error::InvalidArgument(
            "nodes is not one side of a bipartition".into(),
        ));
    }
    let nb = inside.iter().filter(|&&x| x).count();
    let (nb, nt) = (nb as f64, (g.n() - nb) as f64);
    Ok(if g.directed {
        m / (2.0 * nb * nt)
    } else {
        m / (nb * nt)
    })
}
