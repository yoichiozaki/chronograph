//! Shortest paths beyond the persistent index: lengths and paths from one or many sources,
//! bidirectional and A* searches, all pairs, all equal-cost paths, the k shortest simple paths
//! (Yen) and graph Voronoi cells.
//!
//! Weights are nonnegative, so Dijkstra's algorithm is exact and Bellman–Ford or Johnson's
//! reweighting are never needed. Ties between equal-cost paths are broken deterministically
//! (by node ID), which may select a different one of several shortest paths than NetworkX.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashSet, VecDeque};
use std::sync::Arc;

use super::components::{Pairs, check_pairs, path_ids};
use super::frozen::{Frozen, NONE};
use super::memory::{Lists, square};
use super::search::{INF, search, step};
use super::{NodeMap, Nodes, Path, to_ids, to_map};
use crate::cancel::{self, Large};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

fn ids_path(g: &Frozen, path: &[usize]) -> Path {
    g.tick_by(1 + path.len() / 16);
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
///
/// With a consistent estimate (`h(u) <= w(u, v) + h(v)` for every arc) each node is expanded
/// once, in `O((n + m) log n)`. An admissible estimate need not be consistent: a node is then
/// expanded again whenever a cheaper way to it turns up, exponentially often in the worst case.
/// The estimate 0 is consistent, and so is the largest of several consistent ones.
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
        cancel::check(); // That can have taken any time.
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

type SearchRow<T> = dyn Fn(&Frozen, usize, &mut Pairs) -> Result<NodeMap<T>> + Send;

/// Rows of an all-pairs search in source ID order. Each step searches one source and
/// checks memory for that row only. The caller decides how many rows to keep.
pub struct PathRows<T> {
    g: Frozen,
    next: usize,
    search: Box<SearchRow<T>>,
}

impl<T> std::fmt::Debug for PathRows<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathRows")
            .field("remaining", &(self.g.n() - self.next))
            .finish_non_exhaustive()
    }
}

impl<T> Iterator for PathRows<T> {
    type Item = Result<(Arc<str>, NodeMap<T>)>;

    fn next(&mut self) -> Option<Self::Item> {
        let s = self.next;
        if s == self.g.n() {
            return None;
        }
        self.next += 1;
        Some((self.search)(&self.g, s, &mut Pairs::default()).map(|row| (self.g.id(s), row)))
    }
}

impl<T: Send + 'static> PathRows<T> {
    pub(super) fn new(
        g: Frozen,
        search: impl Fn(&Frozen, usize, &mut Pairs) -> Result<NodeMap<T>> + Send + 'static,
    ) -> Self {
        Self {
            g,
            next: 0,
            search: Box::new(search),
        }
    }

    /// Compute a block of rows, independently of the iterator's position. Each distinct
    /// source is searched once, in ID order. Memory is checked for the whole block.
    pub fn collect_sources(&self, sources: &[&str]) -> Result<NodeMap<NodeMap<T>>> {
        let indices = sources
            .iter()
            .map(|id| self.g.index(id))
            .collect::<Result<BTreeSet<_>>>()?;
        self.collect_rows(indices)
    }

    pub(super) fn collect_all(self, check: bool) -> Result<NodeMap<NodeMap<T>>> {
        if check {
            check_pairs::<T>(&self.g)?;
        }
        self.collect_rows(0..self.g.n())
    }

    fn collect_rows(
        &self,
        indices: impl IntoIterator<Item = usize>,
    ) -> Result<NodeMap<NodeMap<T>>> {
        let mut pairs = Pairs::default();
        let mut out = Large::new(NodeMap::new());
        for s in indices {
            out.insert(self.g.id(s), (self.search)(&self.g, s, &mut pairs)?);
        }
        Ok(out.into_inner())
    }
}

/// Distances between every ordered pair of nodes that are connected by a path (one search per
/// source: `O(n (m + n) log n)`, `O(n (n + m))` unweighted), up to `cutoff`.
pub fn all_pairs_shortest_path_length(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<NodeMap<u128>>> {
    all_pairs_shortest_path_length_rows(snapshot, weighted, cutoff).collect_all(cutoff.is_none())
}

/// [`all_pairs_shortest_path_length`] one source at a time.
pub fn all_pairs_shortest_path_length_rows(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> PathRows<u128> {
    PathRows::new(snapshot.frozen(), move |g, s, pairs| {
        let tree = search(g, &[s], weighted, false, cutoff, None);
        pairs.add_row::<u128>(tree.dist.iter().filter(|&&d| d != INF).count(), 0)?;
        Ok(to_map(
            g,
            (0..g.n())
                .filter(|&v| tree.dist[v] != INF)
                .map(|v| (v, tree.dist[v])),
        ))
    })
}

/// One shortest path between every ordered pair of connected nodes, up to `cutoff`.
/// `O(n^2)` paths: intended for small graphs.
pub fn all_pairs_shortest_path(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> Result<NodeMap<NodeMap<Path>>> {
    all_pairs_shortest_path_rows(snapshot, weighted, cutoff).collect_all(cutoff.is_none())
}

/// [`all_pairs_shortest_path`] one source at a time.
pub fn all_pairs_shortest_path_rows(
    snapshot: &Snapshot,
    weighted: bool,
    cutoff: Option<u128>,
) -> PathRows<Path> {
    PathRows::new(snapshot.frozen(), move |g, s, pairs| {
        let tree = search(g, &[s], weighted, false, cutoff, None);
        pairs.add_row::<Path>(
            tree.dist.iter().filter(|&&d| d != INF).count(),
            path_ids(&tree.pred, |v| tree.dist[v] != INF),
        )?;
        Ok(to_map(
            g,
            (0..g.n())
                .filter(|&v| tree.dist[v] != INF)
                .map(|v| (v, ids_path(g, &tree.path(v)))),
        ))
    })
}

/// All-pairs distances by the Floyd–Warshall recurrence on a dense matrix: `O(n^3)` time,
/// `O(n^2)` memory. Same result as [`all_pairs_shortest_path_length`]; preferable only for
/// small dense graphs.
pub fn floyd_warshall(snapshot: &Snapshot, weighted: bool) -> Result<NodeMap<NodeMap<u128>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let mut d = square(n, INF)?;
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
            g.tick_by(1 + n / 32);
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
/// unreachable. The number of paths can grow exponentially with the graph; `LimitExceeded` when
/// there is no memory for the next one.
///
/// The paths are enumerated from `source` in ID order through tight successors (`w(y, x) + d(x)
/// = d(y)` for distances to `target`). A positive tight arc leads to a node closer to `target`
/// than every node on the path, from which a tight path to `target` always remains. Zero-cost tight
/// arcs join nodes at one distance and may form cycles, so a zero-cost successor is only taken
/// if `target` stays reachable without revisiting the path, as a search of that level from nodes
/// with a positive tight successor shows. Such a search is kept and reused while the path
/// changes (see below), so a long run of zero-cost steps takes one search, not one per step.
/// Every partial path thus completes, and each node of an output path costs `O(n + m)` at
/// most.
pub fn all_shortest_paths(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<Vec<Path>> {
    all_shortest_paths_with_limit(snapshot, source, target, weighted, None)
}

/// Like [`all_shortest_paths`], stopping after the first `limit` paths (`None` for all).
pub fn all_shortest_paths_with_limit(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
    limit: Option<usize>,
) -> Result<Vec<Path>> {
    let g = snapshot.frozen();
    let (s, t) = (g.index(source)?, g.index(target)?);
    let limit = limit.unwrap_or(usize::MAX);
    if limit == 0 {
        return Ok(Vec::new());
    }
    if s == t {
        return Ok(vec![ids_path(&g, &[s])]);
    }
    let tree = search(&g, &[t], weighted, g.directed, None, None);
    let dist = &tree.dist;
    if dist[s] == INF {
        return Ok(Vec::new());
    }
    let n = g.n();
    // `zero[x]` lists the tails of zero-cost tight arcs into x; `exit[y]` holds for t and
    // for nodes with a positive tight successor.
    let mut successors: Vec<Vec<u32>> = vec![Vec::new(); n];
    let mut zero: Vec<Vec<u32>> = vec![Vec::new(); n];
    let mut exit = vec![false; n];
    exit[t] = true;
    for y in 0..n {
        let dy = dist[y];
        if dy > dist[s] || y == t {
            continue;
        }
        let (to, ws) = g.adj(y, false);
        for (&x, &w) in to.iter().zip(ws) {
            let dx = dist[x as usize];
            if dx != INF && dx + step(weighted, w) == dy {
                successors[y].push(x);
                if dx == dy {
                    zero[x as usize].push(y as u32);
                } else {
                    exit[y] = true;
                }
            }
        }
    }
    let mut exits: Vec<usize> = (0..n).filter(|&x| exit[x]).collect();
    exits.sort_by_key(|&x| dist[x]);
    // Enumerate simple paths forwards from s. Each frame is (node, start of its candidate
    // successors in `cands`, next candidate); the top frame's candidates end `cands`.
    //
    // The kept level search (stamp `search`) gives every node it reaches a witness: `depth`
    // zero-cost arcs back to an exit through nodes of smaller depth, all off the path when it
    // ran (`blocked` marks that path). A witness still avoids the current path if no node added
    // to the path since, other than in `blocked`, has a smaller depth: `trust` holds, per frame,
    // the smallest depth of such a node up to it.
    let mut out: Lists<usize> = Lists::new("shortest paths");
    let mut on_path = vec![false; n];
    let mut search = 0usize;
    let (mut reached, mut depth, mut blocked) = (vec![0usize; n], vec![0usize; n], vec![0usize; n]);
    let mut want = vec![0usize; n];
    let mut trust: Vec<usize> = Vec::new();
    let mut queue: Vec<usize> = Vec::new();
    let mut cands: Vec<u32> = Vec::new();
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    let mut enter = Some(s);
    loop {
        g.tick();
        if let Some(y) = enter.take() {
            if y == t {
                g.tick_by(stack.len() / 64);
                let path = stack.iter().map(|f| f.0).chain(std::iter::once(t));
                out.push(path.collect())?;
                if out.lists.len() == limit {
                    break;
                }
            } else {
                on_path[y] = true;
                let added = if search != 0 && reached[y] == search && blocked[y] != search {
                    depth[y]
                } else {
                    usize::MAX
                };
                trust.push(trust.last().map_or(added, |&t| t.min(added)));
                let dy = dist[y];
                let witnessed = |x: usize, trust: usize| {
                    search != 0 && reached[x] == search && depth[x] <= trust
                };
                let top = trust[trust.len() - 1];
                if successors[y].iter().any(|&x| {
                    let x = x as usize;
                    dist[x] == dy && !on_path[x] && !witnessed(x, top)
                }) {
                    // A new search of the level from its exits off the path, until every
                    // zero-cost candidate is settled; it witnesses for the whole path.
                    search += 1;
                    for &(v, _, _) in &stack {
                        blocked[v] = search;
                    }
                    blocked[y] = search;
                    trust.fill(usize::MAX);
                    let mut pending = 0;
                    for &x in &successors[y] {
                        let x = x as usize;
                        if dist[x] == dy && !on_path[x] && want[x] != search {
                            want[x] = search;
                            pending += 1;
                        }
                    }
                    let lo = exits.partition_point(|&e| dist[e] < dy);
                    let hi = exits.partition_point(|&e| dist[e] <= dy);
                    queue.clear();
                    for &e in &exits[lo..hi] {
                        if !on_path[e] {
                            reached[e] = search;
                            depth[e] = 0;
                            queue.push(e);
                            pending -= usize::from(want[e] == search);
                        }
                    }
                    let mut head = 0;
                    while head < queue.len() && pending > 0 {
                        g.tick();
                        let x = queue[head];
                        head += 1;
                        for &z in &zero[x] {
                            let z = z as usize;
                            if !on_path[z] && reached[z] != search {
                                reached[z] = search;
                                depth[z] = depth[x] + 1;
                                queue.push(z);
                                pending -= usize::from(want[z] == search);
                            }
                        }
                    }
                }
                let top = trust[trust.len() - 1];
                let start = cands.len();
                for &x in &successors[y] {
                    let xu = x as usize;
                    if dist[xu] < dy
                        || (!on_path[xu]
                            && search != 0
                            && reached[xu] == search
                            && depth[xu] <= top)
                    {
                        cands.push(x);
                    }
                }
                stack.push((y, start, start));
            }
        }
        let Some(&mut (y, start, ref mut pos)) = stack.last_mut() else {
            break;
        };
        if *pos < cands.len() {
            enter = Some(cands[*pos] as usize);
            *pos += 1;
        } else {
            on_path[y] = false;
            cands.truncate(start);
            trust.pop();
            stack.pop();
        }
    }
    out.ids(&g)
}

#[cfg(test)]
thread_local! {
    /// Arcs that the reachability checks of [`masked`] examined.
    static CHECKED_ARCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn count_checked(_arcs: usize) {
    #[cfg(test)]
    CHECKED_ARCS.with(|c| c.set(c.get() + _arcs));
}

/// Which zero-cost tight arcs the walk of [`masked`] can follow: those from whose head the
/// target can still be reached without revisiting the walk.
///
/// Every node with a distance has a tight path to the target, so only the walk can be in the
/// way. It never is when the arc leaves its strongly connected component of zero-cost tight
/// arcs, from which no path leads back. Inside a component of several nodes (a cycle of
/// zero-cost arcs; every zero-cost undirected edge is one) the head needs a path off the walk to
/// an exit of the component, as a breadth-first search backwards from the exits shows. Such a
/// search is kept: it gives every node that it reaches a witness of `depth` arcs through nodes
/// of smaller depth, which holds until the walk takes a node of smaller depth.
struct Escapes<'a, F: Fn(usize, u32, u64) -> Option<u128>> {
    g: &'a Frozen,
    /// The cost of an arc if it is usable and tight.
    tight: F,
    target: usize,
    /// Tarjan's algorithm, run from the first node of a distance level that is asked about:
    /// the number of nodes discovered, their 1-based discovery and low indexes and the stack of
    /// nodes without a component.
    discovered: u32,
    index: Vec<u32>,
    low: Vec<u32>,
    pending: Vec<usize>,
    /// Component of every node, 0 before it is known; `members` lists component `c` from
    /// `starts[c - 1]` to `starts[c]`.
    component: Vec<u32>,
    members: Vec<usize>,
    starts: Vec<usize>,
    /// The kept search: its component (0: none), the depth of the component's nodes (`NONE` if
    /// no exit was in reach) and the smallest depth the walk has taken since.
    searched: u32,
    depth: Vec<u32>,
    taken: u32,
}

impl<'a, F: Fn(usize, u32, u64) -> Option<u128>> Escapes<'a, F> {
    fn new(g: &'a Frozen, target: usize, tight: F) -> Self {
        let n = g.n();
        Escapes {
            g,
            tight,
            target,
            discovered: 0,
            index: vec![0; n],
            low: vec![0; n],
            pending: Vec::new(),
            component: vec![0; n],
            members: Vec::new(),
            starts: vec![0],
            searched: 0,
            depth: vec![NONE; n],
            taken: NONE,
        }
    }

    /// Whether the walk, at `x`, can follow the zero-cost tight arc to `y`, which is off the
    /// walk (`on_path`).
    fn open(&mut self, x: usize, y: usize, on_path: &[bool]) -> bool {
        if self.component[x] == 0 {
            self.components_from(x);
        }
        let c = self.component[x];
        if self.component[y] != c {
            return true;
        }
        // A node without a witness has none on a longer walk either.
        if self.searched != c || (self.depth[y] != NONE && self.depth[y] > self.taken) {
            self.search(c, on_path);
        }
        self.depth[y] != NONE
    }

    /// Records that the walk has moved to `y`.
    fn take(&mut self, y: usize) {
        if self.component[y] == self.searched {
            self.taken = self.taken.min(self.depth[y]);
        }
    }

    /// Assigns components to the nodes that zero-cost tight arcs reach from `root`.
    fn components_from(&mut self, root: usize) {
        let mut frames: Vec<(usize, usize)> = Vec::new();
        let mut enter = Some(root);
        loop {
            if let Some(x) = enter.take() {
                self.discovered += 1;
                (self.index[x], self.low[x]) = (self.discovered, self.discovered);
                self.pending.push(x);
                frames.push((x, 0));
                count_checked(self.g.out(x).len());
            }
            let Some(&mut (x, ref mut next)) = frames.last_mut() else {
                break;
            };
            let (to, ws) = self.g.adj(x, false);
            if let Some(&y) = to.get(*next) {
                let w = ws[*next];
                *next += 1;
                if (self.tight)(x, y, w) != Some(0) {
                    continue;
                }
                let y = y as usize;
                if self.index[y] == 0 {
                    enter = Some(y);
                } else if self.component[y] == 0 {
                    self.low[x] = self.low[x].min(self.index[y]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                self.low[parent] = self.low[parent].min(self.low[x]);
            }
            if self.low[x] == self.index[x] {
                let c = self.starts.len() as u32;
                while let Some(z) = self.pending.pop() {
                    self.component[z] = c;
                    self.members.push(z);
                    if z == x {
                        break;
                    }
                }
                self.starts.push(self.members.len());
            }
        }
    }

    /// Searches component `c` backwards from its exits off the walk: the target, the tails of
    /// positive tight arcs and of zero-cost ones to other components.
    fn search(&mut self, c: u32, on_path: &[bool]) {
        (self.searched, self.taken) = (c, NONE);
        let members = self.starts[c as usize - 1]..self.starts[c as usize];
        let mut queue = Vec::new();
        for i in members {
            let z = self.members[i];
            self.depth[z] = NONE;
            if on_path[z] {
                continue;
            }
            let (to, ws) = self.g.adj(z, false);
            count_checked(to.len());
            let leaves = |(&u, &w): (&u32, &u64)| {
                (self.tight)(z, u, w).is_some_and(|c0| c0 > 0 || self.component[u as usize] != c)
            };
            if z == self.target || to.iter().zip(ws).any(leaves) {
                self.depth[z] = 0;
                queue.push(z);
            }
        }
        let mut head = 0;
        while let Some(&x) = queue.get(head) {
            head += 1;
            let (from, ws) = self.g.adj(x, self.g.directed);
            count_checked(from.len());
            for (&z, &w) in from.iter().zip(ws) {
                let zu = z as usize;
                if self.component[zu] == c
                    && self.depth[zu] == NONE
                    && !on_path[zu]
                    && (self.tight)(zu, x as u32, w) == Some(0)
                {
                    self.depth[zu] = self.depth[x] + 1;
                    queue.push(zu);
                }
            }
        }
    }
}

/// The shortest simple path `s → t` avoiding blocked nodes and arcs that comes first by its ID
/// sequence, with its length; `None` if `t` is unreachable.
///
/// A reverse search gives every node's distance to `t`; the tight arcs (`w(x, y) + d(y) =
/// d(x)`) are exactly the arcs of shortest paths. The walk from `s` takes the smallest tight
/// successor from which `t` stays reachable without revisiting the path, so it never
/// backtracks. Only zero-cost arcs need that check (see [`Escapes`]): a positive tight arc leads
/// strictly closer to `t` than every node already on the path.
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
    let mut escapes = None;
    let mut on_path = vec![false; n];
    let mut path = vec![s];
    on_path[s] = true;
    let mut cur = s;
    while cur != t {
        let (to, ws) = g.adj(cur, false);
        let mut next = None;
        for (&y, &w) in to.iter().zip(ws) {
            let yu = y as usize;
            if on_path[yu] {
                continue;
            }
            let Some(c) = tight(cur, y, w) else {
                continue;
            };
            if c > 0
                || yu == t
                || escapes
                    .get_or_insert_with(|| Escapes::new(g, t, tight))
                    .open(cur, yu, &on_path)
            {
                next = Some(yu);
                break;
            }
        }
        let y = next?;
        on_path[y] = true;
        path.push(y);
        if let Some(escapes) = &mut escapes {
            escapes.take(y);
        }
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
/// `(length, path)`. Paths of equal length are ordered by their ID sequences. Fewer than `k`
/// paths are returned when no more exist.
///
/// Yen's algorithm: one search per node of each path but the last, `O(k n (n + m) log n)` in
/// all, plus `O(k^2 n)` to compare the paths. Cycles of zero-cost arcs on shortest paths can cost
/// more, up to `O(n (n + m))` in one search, if the path that comes first by IDs keeps running
/// into itself there.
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
        // How many nodes every accepted path shares with the last one from the source on.
        let common: Vec<usize> = accepted
            .iter()
            .map(|(_, p)| p.iter().zip(&prev).take_while(|(a, b)| a == b).count())
            .collect();
        for j in 0..prev.len().saturating_sub(1) {
            let spur = prev[j];
            let root = &prev[..=j];
            let mut arcs = HashSet::new();
            for ((_, p), &common) in accepted.iter().zip(&common) {
                if p.len() > j + 1 && common > j {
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

    use super::super::cliques::find_cliques;
    use super::super::cycles::{all_simple_paths, simple_cycles};
    use super::super::dag::all_topological_sorts;
    use super::super::generators::{
        complete_graph, complete_multipartite_graph, empty_graph, path_graph, star_graph,
    };
    use super::super::memory::{LOOKED_FOR, MEMORY, RETURNED};
    use super::super::rng::Rng;
    use super::super::{
        all_pairs_bellman_ford_path_length, all_pairs_dijkstra_path_length, communicability,
        johnson, lexicographic_product, line_graph, spring_layout, transitive_closure,
    };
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

    /// What the maps hold: IDs and values, and the IDs in the values.
    fn held<T>(result: &NodeMap<NodeMap<T>>, ids: impl Fn(&T) -> usize) -> u128 {
        let id = size_of::<std::sync::Arc<str>>();
        let values = result.values().flat_map(NodeMap::values);
        values
            .map(|x| (size_of::<(std::sync::Arc<str>, T)>() + ids(x) * id) as u128)
            .sum()
    }

    /// `f` runs if there is memory for just its result, and is refused with one byte less.
    fn needs_what_it_holds<T>(
        f: impl Fn() -> Result<NodeMap<NodeMap<T>>>,
        ids: impl Fn(&T) -> usize,
    ) {
        let bytes = held(&f().unwrap(), ids);
        MEMORY.set(bytes);
        let enough = f().is_ok();
        MEMORY.set(bytes - 1);
        let less = f().err();
        MEMORY.set(u128::MAX);
        assert!(enough, "{bytes}");
        assert!(matches!(less, Some(Error::LimitExceeded(_))), "{less:?}");
    }

    #[test]
    fn results_for_all_pairs_are_bounded_by_what_they_hold() {
        // On a chain no two nodes reach each other both ways.
        let names: Vec<String> = (0..12).map(|i| format!("{i:02}")).collect();
        let arcs: Vec<(&str, &str, u64)> = names.windows(2).map(|w| (&*w[0], &*w[1], 1)).collect();
        let mut rng = Rng::new(779);
        let mut cases = vec![snapshot(true, &[], &arcs)];
        for i in 0..20 {
            cases.push(random_snapshot(&mut rng, i % 2 == 0, 10, 14, 3).0);
        }
        for s in &cases {
            for limit in [None, Some(2)] {
                needs_what_it_holds(|| all_pairs_shortest_path_length(s, true, limit), |_| 0);
                needs_what_it_holds(|| all_pairs_shortest_path(s, true, limit), Vec::len);
                let limit = limit.map(|k| k as f64);
                needs_what_it_holds(|| all_pairs_dijkstra_path_length(s, "cost", limit), |_| 0);
            }
            needs_what_it_holds(|| all_pairs_bellman_ford_path_length(s, "cost"), |_| 0);
            needs_what_it_holds(|| johnson(s, "cost"), Vec::len);
        }
    }

    #[test]
    fn all_pairs_rows_charge_only_the_rows_kept() {
        use super::super::{
            all_pairs_bellman_ford_path_length_rows, all_pairs_dijkstra_path_length_rows,
            johnson_rows,
        };

        let s = snapshot(false, &[], &[("a", "b", 1), ("b", "c", 1)]);
        let distances = floyd_warshall(&s, true).unwrap();
        let paths = all_pairs_shortest_path(&s, true, None).unwrap();
        let costs = all_pairs_dijkstra_path_length(&s, "cost", None).unwrap();
        // Enough for the longest row of paths, but not even two such rows.
        MEMORY.set(held(
            &NodeMap::from([(s.frozen().id(0), paths["a"].clone())]),
            Vec::len,
        ));
        let lengths =
            all_pairs_shortest_path_length_rows(&s, true, None).collect::<Result<NodeMap<_>>>();
        let routes = all_pairs_shortest_path_rows(&s, true, None).collect::<Result<NodeMap<_>>>();
        let block = all_pairs_shortest_path_rows(&s, true, None).collect_sources(&["a", "c"]);
        let dijkstra = all_pairs_dijkstra_path_length_rows(&s, "cost", None)
            .unwrap()
            .collect::<Result<NodeMap<_>>>();
        let bellman = all_pairs_bellman_ford_path_length_rows(&s, "cost")
            .unwrap()
            .collect::<Result<NodeMap<_>>>();
        let reweighted = johnson_rows(&s, "cost")
            .unwrap()
            .collect::<Result<NodeMap<_>>>();
        MEMORY.set(u128::MAX);
        assert_eq!(lengths.unwrap(), distances);
        assert_eq!(routes.unwrap(), paths);
        assert!(matches!(block, Err(Error::LimitExceeded(_))));
        assert_eq!(dijkstra.unwrap(), costs);
        assert_eq!(bellman.unwrap(), costs);
        assert_eq!(reweighted.unwrap(), paths);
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

    #[test]
    fn k_shortest_paths_through_zero_cost_cycles_match_exhaustive_enumeration() {
        let mut rng = Rng::new(289);
        for round in 0..400 {
            let directed = round % 2 == 0;
            let n = 3 + rng.below(5) as usize;
            // Half of the graphs cost nothing at all: every tie, and every cycle, is at one
            // distance from the target.
            let (snap, edges) = random_snapshot(&mut rng, directed, n, 3 * n, round as u64 / 2 % 2);
            let (s, t) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
            let want: Vec<(u128, Vec<String>)> = simple_paths(n, directed, &edges, true, s, t)
                .into_iter()
                .map(|(c, p)| (c, p.iter().map(|v| format!("{v:02}")).collect()))
                .collect();
            for k in [1, 3, 12] {
                let got = k_shortest_paths(&snap, &format!("{s:02}"), &format!("{t:02}"), k, true)
                    .unwrap();
                let got: Vec<(u128, Vec<String>)> = got
                    .into_iter()
                    .map(|(c, p)| (c, p.iter().map(|x| x.to_string()).collect()))
                    .collect();
                assert_eq!(got, want[..k.min(want.len())], "round {round}, k {k}");
            }
        }
    }

    #[test]
    fn k_shortest_paths_check_zero_cost_arcs_in_linear_work_per_search() {
        let checked = |s: &Snapshot, first: &str, last: &str| {
            CHECKED_ARCS.with(|c| c.set(0));
            let paths = k_shortest_paths(s, first, last, 2, true).unwrap();
            assert_eq!(paths.len(), 2);
            (paths, CHECKED_ARCS.with(|c| c.get()))
        };
        for n in [64, 128, 256] {
            let names: Vec<String> = (0..n).map(|i| format!("{i:03}")).collect();
            let arc = |i: usize, j: usize| (names[i].as_str(), names[j].as_str(), 0);
            // One or two positions ahead, for free: the first path takes every position and each
            // of the n - 1 searches for the second one runs through the rest of the chain.
            let steps = (1..=2).flat_map(|d| (0..n - d).map(move |i| (i, i + d)));
            let s = snapshot(
                true,
                &[],
                &steps.map(|(i, j)| arc(i, j)).collect::<Vec<_>>(),
            );
            let (paths, work) = checked(&s, &names[0], &names[n - 1]);
            assert_eq!(strs(&paths[0].1), names);
            assert_eq!(paths[1].1.len(), n - 1);
            assert!(work <= 2 * n * n, "{work} arcs for {n} nodes");
            // Undirected zero-cost edges are cycles: both ways around a ring.
            let ring: Vec<_> = (0..n).map(|i| arc(i, (i + 1) % n)).collect();
            let s = snapshot(false, &[], &ring);
            let (paths, work) = checked(&s, &names[0], &names[n / 2]);
            assert_eq!(paths[0].1.len(), n / 2 + 1);
            assert_eq!(paths[1].1.len(), n / 2 + 1);
            assert!(work <= 6 * n * n, "{work} arcs for a ring of {n} nodes");
        }
    }

    /// Estimates that never exceed the true cost keep A* exact, consistent or not.
    #[test]
    fn astar_expands_nodes_again_under_inconsistent_estimates() {
        // The cheaper way to b (1 + 1) turns up after b was expanded at cost 3, because a's
        // estimate 4 exceeds the step to b plus b's estimate 0.
        let s = snapshot(
            true,
            &[],
            &[("s", "a", 1), ("s", "b", 3), ("a", "b", 1), ("b", "t", 3)],
        );
        let mut estimate = |v: &str| Ok(if v == "a" { 4 } else { 0 });
        let (length, path) = astar_path(&s, "s", "t", true, &mut estimate)
            .unwrap()
            .unwrap();
        assert_eq!((length, strs(&path)), (5, vec!["s", "a", "b", "t"]));
        let mut rng = Rng::new(283);
        for round in 0..500 {
            let directed = round % 2 == 0;
            let n = 2 + rng.below(8) as usize;
            let (snap, edges) = random_snapshot(&mut rng, directed, n, 3 * n, 9);
            let d = all_pairs(n, directed, &edges, true);
            let t = rng.below(n as u64) as usize;
            // Any value up to the true remaining cost, anything where there is none.
            let h: Vec<u128> = (0..n)
                .map(|v| u128::from(rng.below(d[v][t].map_or(50, |x| x as u64) + 1)))
                .collect();
            for s in 0..n {
                let mut estimate = |v: &str| Ok(h[v.parse::<usize>().unwrap()]);
                let found = astar_path(
                    &snap,
                    &format!("{s:02}"),
                    &format!("{t:02}"),
                    true,
                    &mut estimate,
                )
                .unwrap();
                assert_eq!(found.map(|(length, _)| length), d[s][t], "round {round}");
            }
        }
    }

    /// A complete zero-cost digraph on `0..k`, entered and left only through `0`: the only
    /// simple path `s → t` is `s, 0, t`, but an unpruned enumeration tries every order of the
    /// other `k - 1` nodes.
    fn trap(k: usize, directed: bool) -> Snapshot {
        let names: Vec<String> = (0..k).map(|i| i.to_string()).collect();
        let mut edges: Vec<(&str, &str, u64)> = vec![("s", "0", 1), ("0", "t", 1)];
        for u in &names {
            for v in &names {
                if u != v && (directed || u < v) {
                    edges.push((u, v, 0));
                }
            }
        }
        snapshot(directed, &[], &edges)
    }

    #[test]
    fn path_enumerations_skip_dead_zero_cost_cycles() {
        for directed in [true, false] {
            let s = trap(13, directed);
            for weighted in [true, false] {
                let paths = all_shortest_paths(&s, "s", "t", weighted).unwrap();
                assert_eq!(
                    paths.iter().map(|p| strs(p)).collect::<Vec<_>>(),
                    [["s", "0", "t"]]
                );
            }
            for cutoff in [None, Some(2), Some(5)] {
                let paths = all_simple_paths(&s, "s", &["t"], cutoff).unwrap();
                assert_eq!(
                    paths.iter().map(|p| strs(p)).collect::<Vec<_>>(),
                    [["s", "0", "t"]]
                );
            }
            let paths = all_simple_paths(&s, "s", &["t", "s", "0"], None).unwrap();
            let want: [&[&str]; 3] = [&["s"], &["s", "0"], &["s", "0", "t"]];
            assert_eq!(paths.iter().map(|p| strs(p)).collect::<Vec<_>>(), want);
        }
    }

    #[test]
    fn path_enumerations_reuse_their_searches_along_long_paths() {
        // One search for the whole path rather than one per step (quadratic work).
        let n = 40_000;
        let names: Vec<String> = (0..n).map(|i| format!("{i:06}")).collect();
        let edges: Vec<(&str, &str, u64)> = names
            .windows(2)
            .map(|w| (w[0].as_str(), w[1].as_str(), 0))
            .collect();
        for directed in [true, false] {
            let s = snapshot(directed, &[], &edges);
            let (first, last) = (names[0].as_str(), names[n - 1].as_str());
            let paths = all_simple_paths(&s, first, &[last], None).unwrap();
            assert_eq!(paths.len(), 1);
            assert_eq!(paths[0].len(), n);
            let paths = all_shortest_paths(&s, first, last, true).unwrap();
            assert_eq!(paths.len(), 1);
            assert_eq!(paths[0].len(), n);
        }
    }

    #[test]
    fn all_shortest_paths_match_exhaustive_enumeration() {
        let mut rng = Rng::new(15);
        for round in 0..600 {
            let directed = round % 2 == 0;
            let weighted = round % 4 != 0;
            let n = 2 + rng.below(7) as usize;
            // Weights in 0..=1 make zero-cost cycles common.
            let (snap, edges) = random_snapshot(&mut rng, directed, n, 3 * n, 1 + round as u64 % 2);
            let (s, t) = (rng.below(n as u64) as usize, rng.below(n as u64) as usize);
            let all = simple_paths(n, directed, &edges, weighted, s, t);
            let want: Vec<Vec<String>> = all
                .iter()
                .take_while(|(c, _)| *c == all[0].0)
                .map(|(_, p)| p.iter().map(|v| format!("{v:02}")).collect())
                .collect();
            let got = all_shortest_paths(&snap, &format!("{s:02}"), &format!("{t:02}"), weighted)
                .unwrap();
            let got: Vec<Vec<String>> = got
                .iter()
                .map(|p| p.iter().map(|x| x.to_string()).collect())
                .collect();
            assert_eq!(got, want, "round {round}");
        }
    }

    #[test]
    fn all_simple_paths_match_the_unpruned_search() {
        /// NetworkX's depth-first enumeration without pruning.
        fn unpruned(
            adj: &[Vec<usize>],
            targets: &BTreeSet<usize>,
            cutoff: usize,
            path: &mut Vec<usize>,
            out: &mut Vec<Vec<usize>>,
        ) {
            let v = path[path.len() - 1];
            for &u in &adj[v] {
                if path.contains(&u) {
                    continue;
                }
                if targets.contains(&u) {
                    out.push(path.iter().copied().chain([u]).collect());
                }
                let more = targets.iter().any(|t| *t != u && !path.contains(t));
                if path.len() < cutoff && more {
                    path.push(u);
                    unpruned(adj, targets, cutoff, path, out);
                    path.pop();
                }
            }
        }
        let mut rng = Rng::new(16);
        for round in 0..600 {
            let directed = round % 2 == 0;
            let n = 1 + rng.below(8) as usize;
            let m = rng.below(3 * n as u64 + 1) as usize;
            let (snap, edges) = random_snapshot(&mut rng, directed, n, m, 1);
            let mut adj = vec![Vec::new(); n];
            for &(u, v, _) in &edges {
                adj[u].push(v);
                if !directed {
                    adj[v].push(u);
                }
            }
            for list in &mut adj {
                list.sort_unstable();
            }
            let s = rng.below(n as u64) as usize;
            let k = 1 + rng.below(3) as usize;
            let targets: BTreeSet<usize> = (0..k).map(|_| rng.below(n as u64) as usize).collect();
            let names: Vec<String> = targets.iter().map(|t| format!("{t:02}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            for cutoff in [None, Some(0), Some(1), Some(2), Some(3)] {
                let limit = cutoff.unwrap_or(n - 1);
                let mut want = Vec::new();
                if targets.contains(&s) {
                    want.push(vec![s]);
                }
                if limit > 0 && targets.iter().any(|&t| t != s) {
                    unpruned(&adj, &targets, limit, &mut vec![s], &mut want);
                }
                let want: Vec<Vec<String>> = want
                    .iter()
                    .map(|p| p.iter().map(|v| format!("{v:02}")).collect())
                    .collect();
                let got = all_simple_paths(&snap, &format!("{s:02}"), &refs, cutoff).unwrap();
                let got: Vec<Vec<String>> = got
                    .iter()
                    .map(|p| p.iter().map(|x| x.to_string()).collect())
                    .collect();
                assert_eq!(got, want, "round {round}, cutoff {cutoff:?}");
            }
        }
    }

    /// What `f` looks for and what it gets, in bytes.
    fn asked<T>(f: impl Fn() -> Result<T>) -> (u128, u128) {
        LOOKED_FOR.set(0);
        RETURNED.set(0);
        assert!(f().is_ok());
        let bytes = RETURNED.get();
        (LOOKED_FOR.get(), bytes)
    }

    #[test]
    fn matrices_are_what_was_asked_for() {
        let n = 40;
        let s = path_graph(n, false).unwrap();
        let cells = (n * n) as u128;
        let spring = |s| spring_layout(s, None, 1, 1e-4, false, 1.0, (0.0, 0.0), 0);
        assert_eq!(asked(|| spring(&s)), (0, 8 * cells));
        // Several at a time: a look at all of them, and each is then what was asked for.
        let (looked, returned) = asked(|| communicability(&s));
        assert_eq!((looked, returned), (3 * 8 * cells, 3 * 8 * cells));
        MEMORY.set(8 * cells - 1);
        let refused = spring(&s);
        MEMORY.set(u128::MAX);
        assert!(matches!(refused, Err(Error::LimitExceeded(_))));
    }

    /// The list of the edges of a line graph fits, the graph does not.
    #[test]
    fn graphs_are_refused_before_they_are_built() {
        let star = star_graph(100).unwrap();
        let pair = complete_graph(2, false).unwrap();
        let half = complete_graph(50, false).unwrap();
        let (n, m) = (100, 4950);
        let list = 40 * m;
        for f in [
            &|| line_graph(&star, "-") as Result<Snapshot>,
            &|| complete_graph(100, false),
            &|| lexicographic_product(&pair, &half, "-"),
        ] as [&dyn Fn() -> Result<Snapshot>; 3]
        {
            assert_eq!(f().unwrap().edge_count(), m as usize);
            for bytes in [list, list + 256 * n + 192 * m - 1] {
                MEMORY.set(bytes);
                let refused = f();
                MEMORY.set(u128::MAX);
                let Err(Error::LimitExceeded(message)) = refused else {
                    panic!("{bytes}: {refused:?}");
                };
                assert_eq!(
                    message,
                    "a graph of 100 nodes and 4950 edges takes 0.0 GB, more than there is memory for"
                );
            }
            MEMORY.set(list + 256 * n + 192 * m);
            assert!(f().is_ok());
            MEMORY.set(u128::MAX);
        }
        // How many edges the closure has is known only when they are found.
        let path = path_graph(100, true).unwrap();
        MEMORY.set(256 * n + 192 * m - 1);
        let refused = transitive_closure(&path, None);
        MEMORY.set(u128::MAX);
        assert!(matches!(refused, Err(Error::LimitExceeded(_))));
    }

    /// 13 diamonds in a row: 8,192 paths of 27 nodes, and as many maximal cliques in the graph of 13
    /// pairs. A complete graph of 9 nodes has 62,814 cycles, and 8 nodes without edges 8! orders.
    #[test]
    fn lists_that_grow_exponentially_are_refused_when_memory_ends() {
        let mut arcs = Vec::new();
        for i in 0..13 {
            for side in ["x", "y"] {
                arcs.push((format!("{i:02}"), format!("{i:02}{side}"), 1));
                arcs.push((format!("{i:02}{side}"), format!("{:02}", i + 1), 1));
            }
        }
        let arcs: Vec<(&str, &str, u64)> = arcs.iter().map(|(u, v, w)| (&**u, &**v, *w)).collect();
        let s = snapshot(true, &[], &arcs);
        let pairs = complete_multipartite_graph(&[2; 13]).unwrap();
        type Lists = Result<Vec<Vec<std::sync::Arc<str>>>>;
        let complete = complete_graph(9, false).unwrap();
        let apart = empty_graph(8, true).unwrap();
        let enumerations: [(usize, &dyn Fn() -> Lists); 5] = [
            (1 << 13, &|| all_shortest_paths(&s, "00", "13", true)),
            (1 << 13, &|| all_simple_paths(&s, "00", &["13"], None)),
            (1 << 13, &|| find_cliques(&pairs)),
            (62_814, &|| simple_cycles(&complete, None, None)),
            (40_320, &|| all_topological_sorts(&apart, None)),
        ];
        for (i, (count, f)) in enumerations.iter().enumerate() {
            assert_eq!(f().unwrap().len(), *count, "{i}");
            MEMORY.set(3 << 19);
            let refused = f();
            MEMORY.set(u128::MAX);
            assert!(matches!(refused, Err(Error::LimitExceeded(_))), "{i}");
        }
    }
}
