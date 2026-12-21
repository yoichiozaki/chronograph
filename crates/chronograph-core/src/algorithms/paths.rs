//! Shortest paths beyond the persistent index: lengths and paths from one or many sources,
//! bidirectional and A* searches, all pairs, all equal-cost paths, the k shortest simple paths
//! (Yen) and graph Voronoi cells.
//!
//! Weights are nonnegative, so Dijkstra's algorithm is exact and Bellman–Ford or Johnson's
//! reweighting are never needed. Ties between equal-cost paths are broken deterministically
//! (by node ID), which may select a different one of several shortest paths than NetworkX.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashSet};

use super::frozen::{Frozen, NONE};
use super::search::{INF, search, step};
use super::{NodeMap, Nodes, Path, to_ids, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

fn ids_path(g: &Frozen, path: &[usize]) -> Path {
    path.iter().map(|&v| g.id(v)).collect()
}

/// One shortest path `source → target` (`[source]` if equal), `None` if unreachable. Ties are
/// broken as by [`crate::shortest_path`], which this generalizes to hop counts.
pub fn shortest_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<Option<Path>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let tree = search(&g, &[s], weighted, false, None, Some(t));
    Ok((tree.dist[t] != INF).then(|| ids_path(&g, &tree.path(t))))
}

/// Length of a shortest path `source → target`, `None` if `target` is unreachable. `O(m log n)`
/// (BFS when unweighted), stopping once `target` is settled.
pub fn shortest_path_length(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<Option<u128>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let tree = search(&g, &[s], weighted, false, None, Some(t));
    Ok((tree.dist[t] != INF).then_some(tree.dist[t]))
}

/// Distances from `source` to every node it reaches (itself included), up to `cutoff`.
pub fn single_source_shortest_path_length(
    snapshot: &Snapshot,
    source: &str,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    let tree = search(&g, &[s], weighted, false, cutoff, None);
    Ok(to_map(
        &g,
        (0..g.n())
            .filter(|&v| tree.dist[v] != INF)
            .map(|v| (v, tree.dist[v])),
    ))
}

/// Distances from every node that reaches `target` to `target`, up to `cutoff`.
pub fn single_target_shortest_path_length(
    snapshot: &Snapshot,
    target: &str,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    let t = g.index(target)?;
    let tree = search(&g, &[t], weighted, g.directed, cutoff, None);
    Ok(to_map(
        &g,
        (0..g.n())
            .filter(|&v| tree.dist[v] != INF)
            .map(|v| (v, tree.dist[v])),
    ))
}

/// One shortest path from `source` to every node it reaches, up to `cutoff`.
pub fn single_source_shortest_path(
    snapshot: &Snapshot,
    source: &str,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<Path>> {
    let g = snapshot.frozen();
    let s = g.index(source)?;
    let tree = search(&g, &[s], weighted, false, cutoff, None);
    Ok(to_map(
        &g,
        (0..g.n())
            .filter(|&v| tree.dist[v] != INF)
            .map(|v| (v, ids_path(&g, &tree.path(v)))),
    ))
}

/// Distance from the nearest of `sources` to every node they reach, up to `cutoff`.
pub fn multi_source_shortest_path_length(
    snapshot: &Snapshot,
    sources: &[&str],
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<u128>> {
    let g = snapshot.frozen();
    let starts = g.indexes(sources)?;
    if starts.is_empty() {
        return Err(Error::InvalidArgument("sources must not be empty".into()));
    }
    let tree = search(&g, &starts, weighted, false, cutoff, None);
    Ok(to_map(
        &g,
        (0..g.n())
            .filter(|&v| tree.dist[v] != INF)
            .map(|v| (v, tree.dist[v])),
    ))
}

/// Graph Voronoi cells: every node reached from `centers` is assigned to its nearest center
/// (ties by the deterministic search order). Returns the cells, each center's list sorted and
/// including the center, and the sorted list of nodes no center reaches.
pub fn voronoi_cells(
    snapshot: &Snapshot,
    centers: &[&str],
    weighted: bool,
) -> Result<(NodeMap<Nodes>, Nodes)> {
    let g = snapshot.frozen();
    let starts = g.indexes(centers)?;
    if starts.is_empty() {
        return Err(Error::InvalidArgument("centers must not be empty".into()));
    }
    let tree = search(&g, &starts, weighted, false, None, None);
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); g.n()];
    let mut unreachable = Vec::new();
    for v in 0..g.n() {
        if tree.dist[v] == INF {
            unreachable.push(v);
        } else {
            cells[tree.path(v)[0]].push(v);
        }
    }
    let mut out = NodeMap::new();
    let mut starts = starts;
    starts.sort_unstable();
    starts.dedup();
    for c in starts {
        out.insert(g.id(c), to_ids(&g, std::mem::take(&mut cells[c])));
    }
    Ok((out, to_ids(&g, unreachable)))
}

fn bidirectional(g: &Frozen, s: usize, t: usize, weighted: bool) -> Option<(u128, Vec<usize>)> {
    if s == t {
        return Some((0, vec![s]));
    }
    let n = g.n();
    let mut dist = [vec![INF; n], vec![INF; n]];
    let mut pred = [vec![NONE; n], vec![NONE; n]];
    let mut heaps: [BinaryHeap<Reverse<(u128, u32)>>; 2] = [BinaryHeap::new(), BinaryHeap::new()];
    dist[0][s] = 0;
    dist[1][t] = 0;
    heaps[0].push(Reverse((0, s as u32)));
    heaps[1].push(Reverse((0, t as u32)));
    let mut best = INF;
    // Best meeting edge (x, y): x in the forward tree, y in the backward tree.
    let mut meet = (NONE as usize, NONE as usize);
    let mut side = 1;
    while let (Some(a), Some(b)) = (heaps[0].peek(), heaps[1].peek()) {
        if best != INF && a.0.0.saturating_add(b.0.0) >= best {
            break;
        }
        side = 1 - side;
        let Some(Reverse((d, x))) = heaps[side].pop() else {
            break;
        };
        let x = x as usize;
        if d > dist[side][x] {
            continue;
        }
        let reverse = side == 1 && g.directed;
        let (to, ws) = g.adj(x, reverse);
        for (&y, &w) in to.iter().zip(ws) {
            let y = y as usize;
            let nd = d + step(weighted, w);
            if nd < dist[side][y] {
                dist[side][y] = nd;
                pred[side][y] = x as u32;
                heaps[side].push(Reverse((nd, y as u32)));
            }
            let other = dist[1 - side][y];
            if other != INF && nd + other < best {
                best = nd + other;
                meet = if side == 0 { (x, y) } else { (y, x) };
            }
        }
    }
    if best == INF {
        return None;
    }
    let (x, y) = meet;
    let mut path = vec![x];
    let mut cur = x;
    while pred[0][cur] != NONE {
        cur = pred[0][cur] as usize;
        path.push(cur);
    }
    path.reverse();
    let mut cur = y;
    path.push(cur);
    while pred[1][cur] != NONE {
        cur = pred[1][cur] as usize;
        path.push(cur);
    }
    Some((best, path))
}

/// Length and one shortest path `source → target` by bidirectional Dijkstra (breadth-first
/// when unweighted), `None` if unreachable. Usually settles far fewer nodes than a one-sided
/// search.
pub fn bidirectional_dijkstra(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<Option<(u128, Path)>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    Ok(bidirectional(&g, s, t, weighted).map(|(d, p)| (d, ids_path(&g, &p))))
}

/// A* search: length and one shortest path `source → target`, `None` if unreachable.
/// `heuristic(node)` estimates the remaining cost to `target`; with an admissible estimate
/// (never above the true cost) the path is optimal. Each node's estimate is requested at most
/// once; an error from it aborts the search.
pub fn astar_path(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
    heuristic: &mut dyn FnMut(&str) -> Result<u128>,
) -> Result<Option<(u128, Path)>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let n = g.n();
    let mut h: Vec<Option<u128>> = vec![None; n];
    let mut estimate = |v: usize, h: &mut Vec<Option<u128>>| -> Result<u128> {
        if let Some(x) = h[v] {
            return Ok(x);
        }
        let x = heuristic(&g.ids[v])?;
        h[v] = Some(x);
        Ok(x)
    };
    let mut gs = vec![INF; n];
    let mut pred = vec![NONE; n];
    let mut closed = vec![false; n];
    let mut heap = BinaryHeap::new();
    gs[s] = 0;
    heap.push(Reverse((estimate(s, &mut h)?, s as u32)));
    while let Some(Reverse((f, x))) = heap.pop() {
        let x = x as usize;
        let hx = estimate(x, &mut h)?;
        if closed[x] || f > gs[x].saturating_add(hx) {
            continue;
        }
        if x == t {
            let mut path = vec![t];
            let mut cur = t;
            while pred[cur] != NONE {
                cur = pred[cur] as usize;
                path.push(cur);
            }
            path.reverse();
            return Ok(Some((gs[t], ids_path(&g, &path))));
        }
        closed[x] = true;
        let (to, ws) = g.adj(x, false);
        for (&y, &w) in to.iter().zip(ws) {
            let y = y as usize;
            let ng = gs[x] + step(weighted, w);
            if ng < gs[y] {
                gs[y] = ng;
                pred[y] = x as u32;
                closed[y] = false;
                let hy = estimate(y, &mut h)?;
                heap.push(Reverse((ng.saturating_add(hy), y as u32)));
            }
        }
    }
    Ok(None)
}

/// Distances between every ordered pair of nodes that are connected by a path (one search per
/// source: `O(n (m + n) log n)`, `O(n (n + m))` unweighted), up to `cutoff`.
pub fn all_pairs_shortest_path_length(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<NodeMap<u128>>> {
    let g = snapshot.frozen();
    Ok(to_map(
        &g,
        (0..g.n()).map(|s| {
            let tree = search(&g, &[s], weighted, false, cutoff, None);
            let row = to_map(
                &g,
                (0..g.n())
                    .filter(|&v| tree.dist[v] != INF)
                    .map(|v| (v, tree.dist[v])),
            );
            (s, row)
        }),
    ))
}

/// One shortest path between every ordered pair of connected nodes, up to `cutoff`.
/// `O(n^2)` paths: intended for small graphs.
pub fn all_pairs_shortest_path(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<NodeMap<Path>>> {
    let g = snapshot.frozen();
    Ok(to_map(
        &g,
        (0..g.n()).map(|s| {
            let tree = search(&g, &[s], weighted, false, cutoff, None);
            let row = to_map(
                &g,
                (0..g.n())
                    .filter(|&v| tree.dist[v] != INF)
                    .map(|v| (v, ids_path(&g, &tree.path(v)))),
            );
            (s, row)
        }),
    ))
}

/// All-pairs distances by the Floyd–Warshall recurrence on a dense matrix: `O(n^3)` time,
/// `O(n^2)` memory. Same result as [`all_pairs_shortest_path_length`]; preferable only for
/// small dense graphs.
pub fn floyd_warshall(snapshot: &Snapshot, weighted: bool) -> Result<NodeMap<NodeMap<u128>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut d = vec![INF; n * n];
    for v in 0..n {
        d[v * n + v] = 0;
    }
    for (u, v, w) in g.edge_list() {
        if u == v {
            continue;
        }
        let w = step(weighted, w);
        d[u * n + v] = d[u * n + v].min(w);
        if !g.directed {
            d[v * n + u] = d[v * n + u].min(w);
        }
    }
    for k in 0..n {
        for i in 0..n {
            let dik = d[i * n + k];
            if dik == INF {
                continue;
            }
            for j in 0..n {
                let dkj = d[k * n + j];
                if dkj != INF && dik + dkj < d[i * n + j] {
                    d[i * n + j] = dik + dkj;
                }
            }
        }
    }
    Ok(to_map(
        &g,
        (0..n).map(|i| {
            let row = to_map(
                &g,
                (0..n)
                    .filter(|&j| d[i * n + j] != INF)
                    .map(|j| (j, d[i * n + j])),
            );
            (i, row)
        }),
    ))
}

/// Every shortest simple path `source → target`, sorted by their ID sequences; empty if
/// unreachable. The number of paths can grow exponentially with the graph.
pub fn all_shortest_paths(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<Vec<Path>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let tree = search(&g, &[s], weighted, false, None, None);
    if tree.dist[t] == INF {
        return Ok(Vec::new());
    }
    // Every node on a shortest path to t has distance <= dist(t); its tight predecessors are
    // the in-neighbors x with dist(x) + w(x, y) = dist(y).
    let limit = tree.dist[t];
    let mut preds: Vec<Vec<u32>> = vec![Vec::new(); g.n()];
    for y in 0..g.n() {
        let dy = tree.dist[y];
        if dy == INF || dy > limit || y == s {
            continue;
        }
        let (to, ws) = g.adj(y, g.directed);
        for (&x, &w) in to.iter().zip(ws) {
            let dx = tree.dist[x as usize];
            if dx != INF && dx + step(weighted, w) == dy {
                preds[y].push(x);
            }
        }
    }
    // Enumerate simple paths backwards from t through tight predecessors.
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut on_path = vec![false; g.n()];
    let mut stack: Vec<(usize, usize)> = vec![(t, 0)];
    on_path[t] = true;
    while let Some(&(y, pos)) = stack.last() {
        if y == s {
            out.push(stack.iter().rev().map(|&(v, _)| v).collect());
        }
        if y != s && pos < preds[y].len() {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let x = preds[y][pos] as usize;
            if !on_path[x] {
                on_path[x] = true;
                stack.push((x, 0));
            }
        } else {
            on_path[y] = false;
            stack.pop();
        }
    }
    out.sort_unstable();
    Ok(out.iter().map(|p| ids_path(&g, p)).collect())
}

/// Dijkstra (or BFS) from `s` to `t` avoiding blocked nodes and arcs; deterministic ties.
fn masked(
    g: &Frozen,
    s: usize,
    t: usize,
    weighted: bool,
    blocked_nodes: &[bool],
    blocked_arcs: &HashSet<(u32, u32)>,
) -> Option<(u128, Vec<usize>)> {
    let n = g.n();
    let mut dist = vec![INF; n];
    let mut pred = vec![NONE; n];
    let mut heap = BinaryHeap::new();
    dist[s] = 0;
    heap.push(Reverse((0u128, s as u32)));
    while let Some(Reverse((d, x))) = heap.pop() {
        let x = x as usize;
        if d > dist[x] {
            continue;
        }
        if x == t {
            let mut path = vec![t];
            let mut cur = t;
            while pred[cur] != NONE {
                cur = pred[cur] as usize;
                path.push(cur);
            }
            path.reverse();
            return Some((d, path));
        }
        let (to, ws) = g.adj(x, false);
        for (&y, &w) in to.iter().zip(ws) {
            let yu = y as usize;
            if blocked_nodes[yu] || blocked_arcs.contains(&(x as u32, y)) {
                continue;
            }
            let nd = d + step(weighted, w);
            if nd < dist[yu] {
                dist[yu] = nd;
                pred[yu] = x as u32;
                heap.push(Reverse((nd, y)));
            }
        }
    }
    None
}

fn path_cost(g: &Frozen, path: &[usize], weighted: bool) -> u128 {
    path.windows(2)
        .map(|e| step(weighted, g.weight(e[0], e[1]).unwrap_or(0)))
        .sum()
}

/// The `k` shortest simple paths `source → target` in non-decreasing length, as
/// `(length, path)` (Yen's algorithm, `O(k n (m + n log n))`). Paths of equal length are
/// ordered by their ID sequences. Fewer than `k` paths are returned when no more exist.
pub fn k_shortest_paths(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    k: usize,
    weighted: bool,
) -> Result<Vec<(u128, Path)>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let n = g.n();
    let mut accepted: Vec<(u128, Vec<usize>)> = Vec::new();
    if k == 0 {
        return Ok(Vec::new());
    }
    let none = vec![false; n];
    let Some(first) = masked(&g, s, t, weighted, &none, &HashSet::new()) else {
        return Ok(Vec::new());
    };
    accepted.push(first);
    let mut known: HashSet<Vec<usize>> = HashSet::from([accepted[0].1.clone()]);
    let mut candidates: BTreeSet<(u128, Vec<usize>)> = BTreeSet::new();
    while accepted.len() < k {
        let prev = accepted[accepted.len() - 1].1.clone();
        for j in 0..prev.len().saturating_sub(1) {
            let spur = prev[j];
            let root = &prev[..=j];
            let mut arcs = HashSet::new();
            for (_, p) in &accepted {
                if p.len() > j + 1 && &p[..=j] == root {
                    let (a, b) = (p[j] as u32, p[j + 1] as u32);
                    arcs.insert((a, b));
                    if !g.directed {
                        arcs.insert((b, a));
                    }
                }
            }
            let mut blocked = vec![false; n];
            for &v in &root[..j] {
                blocked[v] = true;
            }
            if let Some((cost, tail)) = masked(&g, spur, t, weighted, &blocked, &arcs) {
                let mut path = root[..j].to_vec();
                path.extend(tail);
                if !known.contains(&path) {
                    let total = path_cost(&g, root, weighted) + cost;
                    candidates.insert((total, path));
                }
            }
        }
        let Some((cost, path)) = candidates.pop_first() else {
            break;
        };
        known.insert(path.clone());
        accepted.push((cost, path));
    }
    Ok(accepted
        .into_iter()
        .map(|(c, p)| (c, ids_path(&g, &p)))
        .collect())
}
