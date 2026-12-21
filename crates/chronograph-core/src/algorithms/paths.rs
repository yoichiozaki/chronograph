//! Shortest paths beyond the persistent index: lengths and paths from one or many sources,
//! bidirectional and A* searches, all pairs, all equal-cost paths, the k shortest simple paths
//! (Yen) and graph Voronoi cells.
//!
//! Weights are nonnegative, so Dijkstra's algorithm is exact and Bellman–Ford or Johnson's
//! reweighting are never needed. Ties between equal-cost paths are broken deterministically
//! (by node ID), which may select a different one of several shortest paths than NetworkX.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashSet, VecDeque};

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

/// Multi-source search labelling every reached node with `(distance, owner)`: its distance to
/// the nearest of `starts` (sorted, deduplicated) and the smallest such start. Labels compare
/// lexicographically, which adding a nonnegative step preserves, so Dijkstra on the pair is
/// exact even with zero weights. `NONE` marks unreached nodes.
fn nearest_starts(g: &Frozen, starts: &[usize], weighted: bool) -> (Vec<u128>, Vec<u32>) {
    let n = g.n();
    let mut dist = vec![INF; n];
    let mut owner = vec![NONE; n];
    if !weighted {
        // Starts enter in index order, so every level is dequeued in order of owners and a
        // node is first discovered from its smallest nearest start.
        let mut queue = VecDeque::new();
        for &c in starts {
            dist[c] = 0;
            owner[c] = c as u32;
            queue.push_back(c);
        }
        while let Some(x) = queue.pop_front() {
            for &y in g.adj(x, false).0 {
                let y = y as usize;
                if dist[y] == INF {
                    dist[y] = dist[x] + 1;
                    owner[y] = owner[x];
                    queue.push_back(y);
                }
            }
        }
        return (dist, owner);
    }
    let mut heap = BinaryHeap::new();
    for &c in starts {
        dist[c] = 0;
        owner[c] = c as u32;
        heap.push(Reverse((0u128, c as u32, c as u32)));
    }
    while let Some(Reverse((d, o, x))) = heap.pop() {
        let x = x as usize;
        if (d, o) != (dist[x], owner[x]) {
            continue;
        }
        let (to, ws) = g.adj(x, false);
        for (&y, &w) in to.iter().zip(ws) {
            let y = y as usize;
            let nd = d + u128::from(w);
            if (nd, o) < (dist[y], owner[y]) {
                dist[y] = nd;
                owner[y] = o;
                heap.push(Reverse((nd, o, y as u32)));
            }
        }
    }
    (dist, owner)
}

/// Graph Voronoi cells: every reached node other than a center is assigned to the center with
/// the smallest `(distance, ID)`, so ties go to the smaller center ID; every center keeps its
/// own cell. Returns the cells, each center's list sorted and including the center, and the
/// sorted list of nodes no center reaches.
pub fn voronoi_cells(
    snapshot: &Snapshot,
    centers: &[&str],
    weighted: bool,
) -> Result<(NodeMap<Nodes>, Nodes)> {
    let g = snapshot.frozen();
    let mut starts = g.indexes(centers)?;
    if starts.is_empty() {
        return Err(Error::InvalidArgument("centers must not be empty".into()));
    }
    starts.sort_unstable();
    starts.dedup();
    let (dist, owner) = nearest_starts(&g, &starts, weighted);
    let mut is_center = vec![false; g.n()];
    for &c in &starts {
        is_center[c] = true;
    }
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); g.n()];
    let mut unreachable = Vec::new();
    for v in 0..g.n() {
        if dist[v] == INF {
            unreachable.push(v);
        } else if is_center[v] {
            cells[v].push(v);
        } else {
            cells[owner[v] as usize].push(v);
        }
    }
    let mut out = NodeMap::new();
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

/// The shortest simple path `s → t` avoiding blocked nodes and arcs that comes first by its ID
/// sequence, with its length; `None` if `t` is unreachable.
///
/// A reverse search gives every node's distance to `t`; the tight arcs (`w(x, y) + d(y) =
/// d(x)`) are exactly the arcs of shortest paths. The walk from `s` takes the smallest tight
/// successor from which `t` stays reachable without revisiting the path, so it never
/// backtracks. Only zero-cost arcs need that check: a positive tight arc leads strictly closer
/// to `t` than every node already on the path. A failed check marks every node it explored
/// as dead for the rest of the walk, since the path only grows.
fn masked(
    g: &Frozen,
    s: usize,
    t: usize,
    weighted: bool,
    blocked_nodes: &[bool],
    blocked_arcs: &HashSet<(u32, u32)>,
) -> Option<(u128, Vec<usize>)> {
    let n = g.n();
    if blocked_nodes[s] || blocked_nodes[t] {
        return None;
    }
    let mut dt = vec![INF; n];
    let mut heap = BinaryHeap::new();
    dt[t] = 0;
    heap.push(Reverse((0u128, t as u32)));
    while let Some(Reverse((d, y))) = heap.pop() {
        if d > dt[s] {
            break;
        }
        let y = y as usize;
        if d > dt[y] {
            continue;
        }
        let (from, ws) = g.adj(y, g.directed);
        for (&x, &w) in from.iter().zip(ws) {
            let xu = x as usize;
            if blocked_nodes[xu] || blocked_arcs.contains(&(x, y as u32)) {
                continue;
            }
            let nd = d + step(weighted, w);
            if nd < dt[xu] {
                dt[xu] = nd;
                heap.push(Reverse((nd, x)));
            }
        }
    }
    if dt[s] == INF {
        return None;
    }
    // The cost of arc `x -> y` if it is usable and tight.
    let tight = |x: usize, y: u32, w: u64| -> Option<u128> {
        let (yu, c) = (y as usize, step(weighted, w));
        (!blocked_nodes[yu]
            && dt[yu] != INF
            && c + dt[yu] == dt[x]
            && !blocked_arcs.contains(&(x as u32, y)))
        .then_some(c)
    };
    let mut on_path = vec![false; n];
    let mut dead = vec![false; n];
    let mut mark = vec![0u32; n];
    let mut stamp = 0u32;
    let mut path = vec![s];
    on_path[s] = true;
    let mut cur = s;
    while cur != t {
        let (to, ws) = g.adj(cur, false);
        let mut next = None;
        for (&y, &w) in to.iter().zip(ws) {
            let yu = y as usize;
            if on_path[yu] || dead[yu] {
                continue;
            }
            let Some(c) = tight(cur, y, w) else {
                continue;
            };
            if c == 0 && yu != t {
                // Search the zero-cost tight arcs off the path for `t` or a positive tight arc.
                stamp += 1;
                mark[yu] = stamp;
                let (mut stack, mut seen) = (vec![yu], vec![yu]);
                let mut found = false;
                'explore: while let Some(z) = stack.pop() {
                    let (zt, zw) = g.adj(z, false);
                    for (&u, &wu) in zt.iter().zip(zw) {
                        let uu = u as usize;
                        let Some(cu) = tight(z, u, wu) else {
                            continue;
                        };
                        if cu > 0 || uu == t {
                            found = true;
                            break 'explore;
                        }
                        if !on_path[uu] && !dead[uu] && mark[uu] != stamp {
                            mark[uu] = stamp;
                            seen.push(uu);
                            stack.push(uu);
                        }
                    }
                }
                if !found {
                    for z in seen {
                        dead[z] = true;
                    }
                    continue;
                }
            }
            next = Some(yu);
            break;
        }
        let y = next?;
        on_path[y] = true;
        path.push(y);
        cur = y;
    }
    Some((dt[s], path))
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::super::rng::Rng;
    use super::*;
    use crate::graph::Graph;

    fn snapshot(directed: bool, nodes: &[&str], edges: &[(&str, &str, u64)]) -> Snapshot {
        let mut names: BTreeSet<&str> = nodes.iter().copied().collect();
        for &(u, v, _) in edges {
            names.extend([u, v]);
        }
        let mut g = Graph::new(directed);
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().copied()).unwrap();
        g.commit("test")
    }

    fn strs(nodes: &[std::sync::Arc<str>]) -> Vec<&str> {
        nodes.iter().map(|s| &**s).collect()
    }

    /// A random graph on `n` nodes `"0"`, `"1"`, ... with weights in `0..=wmax`.
    fn random_snapshot(
        rng: &mut Rng,
        directed: bool,
        n: usize,
        m: usize,
        wmax: u64,
    ) -> (Snapshot, Vec<(usize, usize, u64)>) {
        let names: Vec<String> = (0..n).map(|i| format!("{i:02}")).collect();
        let mut seen = BTreeSet::new();
        let mut edges = Vec::new();
        for _ in 0..m {
            let (u, v) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
            let key = if directed {
                (u, v)
            } else {
                (u.min(v), u.max(v))
            };
            if u != v && seen.insert(key) {
                edges.push((u, v, rng.below(wmax + 1)));
            }
        }
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let named: Vec<(&str, &str, u64)> = edges
            .iter()
            .map(|&(u, v, w)| (refs[u], refs[v], w))
            .collect();
        (snapshot(directed, &refs, &named), edges)
    }

    /// All-pairs distances by Floyd–Warshall (`None` if unreachable).
    fn all_pairs(
        n: usize,
        directed: bool,
        edges: &[(usize, usize, u64)],
        weighted: bool,
    ) -> Vec<Vec<Option<u128>>> {
        let mut d = vec![vec![None; n]; n];
        for (v, row) in d.iter_mut().enumerate() {
            row[v] = Some(0);
        }
        for &(u, v, w) in edges {
            let w = if weighted { u128::from(w) } else { 1 };
            for (a, b) in [(u, v), (v, u)]
                .into_iter()
                .take(if directed { 1 } else { 2 })
            {
                if d[a][b].is_none_or(|x| w < x) {
                    d[a][b] = Some(w);
                }
            }
        }
        for k in 0..n {
            for i in 0..n {
                for j in 0..n {
                    if let (Some(a), Some(b)) = (d[i][k], d[k][j])
                        && d[i][j].is_none_or(|x| a + b < x)
                    {
                        d[i][j] = Some(a + b);
                    }
                }
            }
        }
        d
    }

    #[test]
    fn voronoi_ties_go_to_the_smaller_center() {
        let s = snapshot(true, &[], &[("a", "x", 1), ("x", "t", 1), ("b", "t", 2)]);
        for centers in [["a", "b"], ["b", "a"]] {
            let (cells, unreachable) = voronoi_cells(&s, &centers, true).unwrap();
            assert_eq!(strs(&cells["a"]), ["a", "t", "x"]);
            assert_eq!(strs(&cells["b"]), ["b"]);
            assert!(unreachable.is_empty());
        }
        // A zero-cost arc between centers keeps both cells; `y` is equally far from both.
        let s = snapshot(true, &[], &[("a", "b", 0), ("b", "y", 1)]);
        let (cells, _) = voronoi_cells(&s, &["b", "a"], true).unwrap();
        assert_eq!(strs(&cells["a"]), ["a", "y"]);
        assert_eq!(strs(&cells["b"]), ["b"]);
    }

    #[test]
    fn voronoi_cells_match_the_smallest_distance_and_center() {
        let mut rng = Rng::new(13);
        for round in 0..300 {
            let directed = round % 2 == 0;
            let weighted = round % 3 != 0;
            let n = 2 + rng.below(9) as usize;
            let (s, edges) = random_snapshot(&mut rng, directed, n, 2 * n, 3);
            let d = all_pairs(n, directed, &edges, weighted);
            let k = 1 + rng.below(3) as usize;
            let mut centers = rng.sample(n, k);
            rng.shuffle(&mut centers);
            let ids: Vec<String> = centers.iter().map(|c| format!("{c:02}")).collect();
            let refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
            let (cells, unreachable) = voronoi_cells(&s, &refs, weighted).unwrap();
            let mut owner = BTreeMap::new();
            for (c, members) in &cells {
                for v in members {
                    assert!(owner.insert(v.to_string(), c.to_string()).is_none());
                }
            }
            for v in 0..n {
                let best = centers
                    .iter()
                    .filter_map(|&c| d[c][v].map(|x| (x, c)))
                    .min()
                    .map(|(_, c)| if centers.contains(&v) { v } else { c });
                let id = format!("{v:02}");
                match best {
                    Some(c) => assert_eq!(owner[&id], format!("{c:02}"), "round {round} node {v}"),
                    None => assert!(unreachable.iter().any(|u| **u == *id)),
                }
            }
        }
    }

    /// Every simple path `s → t` with its cost, sorted by cost, then by its nodes.
    fn simple_paths(
        n: usize,
        directed: bool,
        edges: &[(usize, usize, u64)],
        weighted: bool,
        s: usize,
        t: usize,
    ) -> Vec<(u128, Vec<usize>)> {
        fn extend(
            adj: &[Vec<(usize, u128)>],
            t: usize,
            path: &mut Vec<usize>,
            cost: u128,
            out: &mut Vec<(u128, Vec<usize>)>,
        ) {
            let x = path[path.len() - 1];
            if x == t {
                out.push((cost, path.clone()));
                return;
            }
            for &(y, c) in &adj[x] {
                if !path.contains(&y) {
                    path.push(y);
                    extend(adj, t, path, cost + c, out);
                    path.pop();
                }
            }
        }
        let mut adj = vec![Vec::new(); n];
        for &(u, v, w) in edges {
            let c = if weighted { u128::from(w) } else { 1 };
            adj[u].push((v, c));
            if !directed {
                adj[v].push((u, c));
            }
        }
        let mut out = Vec::new();
        extend(&adj, t, &mut vec![s], 0, &mut out);
        out.sort_unstable();
        out
    }

    #[test]
    fn k_shortest_paths_order_equal_lengths_by_ids() {
        let s = snapshot(true, &[], &[("s", "a", 1), ("a", "t", 1), ("s", "t", 2)]);
        let got = |k| -> Vec<(u128, String)> {
            k_shortest_paths(&s, "s", "t", k, true)
                .unwrap()
                .into_iter()
                .map(|(c, p)| (c, strs(&p).join("-")))
                .collect()
        };
        assert_eq!(got(1), [(2, "s-a-t".to_string())]);
        assert_eq!(got(2), [(2, "s-a-t".to_string()), (2, "s-t".to_string())]);
        // Zero-cost cycles: `0 -> 1 -> 0` must not trap the walk, and `0 -> 2 -> 3` follows.
        let s = snapshot(
            true,
            &[],
            &[
                ("0", "1", 0),
                ("1", "0", 0),
                ("0", "2", 0),
                ("2", "3", 1),
                ("1", "3", 2),
            ],
        );
        let paths = k_shortest_paths(&s, "0", "3", 3, true).unwrap();
        let paths: Vec<(u128, Vec<&str>)> = paths.iter().map(|(c, p)| (*c, strs(p))).collect();
        assert_eq!(paths, [(1, vec!["0", "2", "3"]), (2, vec!["0", "1", "3"])]);
    }

    #[test]
    fn k_shortest_paths_match_exhaustive_enumeration() {
        let mut rng = Rng::new(14);
        for round in 0..400 {
            let directed = round % 2 == 0;
            let weighted = round % 4 != 0;
            let n = 2 + rng.below(6) as usize;
            let (snap, edges) = random_snapshot(&mut rng, directed, n, 2 * n, 3);
            let (s, t) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
            let want = simple_paths(n, directed, &edges, weighted, s, t);
            for k in [1, 2, 3, 8] {
                let got =
                    k_shortest_paths(&snap, &format!("{s:02}"), &format!("{t:02}"), k, weighted)
                        .unwrap();
                let got: Vec<(u128, Vec<String>)> = got
                    .into_iter()
                    .map(|(c, p)| (c, p.iter().map(|x| x.to_string()).collect()))
                    .collect();
                let want: Vec<(u128, Vec<String>)> = want
                    .iter()
                    .take(k)
                    .map(|(c, p)| (*c, p.iter().map(|v| format!("{v:02}")).collect()))
                    .collect();
                assert_eq!(got, want, "round {round}, k {k}");
            }
        }
    }
}
