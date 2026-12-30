//! Directed acyclic graphs: acyclicity, topological generations and orders, longest paths,
//! transitive closure and reduction, lowest common ancestors and d-separation.
//!
//! Functions that need a DAG fail with [`Error::NotAcyclic`] (listing one cycle) on a graph
//! with a directed cycle and with [`Error::RequiresDirected`] on an undirected graph.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::memory::{Lists, reserve};
use super::{Edge, Path, new_snapshot, require_directed, to_ids};
use crate::cancel::{Large, Ticker};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// One directed cycle among `alive` nodes, as `[x, ..., x]` in arc order. Every alive node
/// must have an alive predecessor, as every node Kahn's algorithm leaves does (its remaining
/// in-degree counts them); successors need not be alive. Follows the smallest alive
/// predecessor from the smallest alive node until a node repeats, then reverses.
fn find_cycle_among(g: &Frozen, alive: &[bool]) -> Vec<usize> {
    let Some(start) = (0..g.n()).find(|&v| alive[v]) else {
        return Vec::new();
    };
    let mut pos = vec![usize::MAX; g.n()];
    let mut walk = Vec::new();
    let mut v = start;
    while pos[v] == usize::MAX {
        pos[v] = walk.len();
        walk.push(v);
        match g.inc(v).iter().map(|&u| u as usize).find(|&u| alive[u]) {
            Some(u) => v = u,
            None => return Vec::new(),
        }
    }
    // The walk runs against the arcs: walk[i + 1] -> walk[i].
    let mut cycle = walk[pos[v]..].to_vec();
    cycle.reverse();
    cycle.push(cycle[0]);
    cycle
}

/// Kahn's algorithm with the order itself as a FIFO. No caller here needs lexicographic order.
fn topo_order(g: &Frozen) -> Result<Vec<usize>> {
    let n = g.n();
    let mut indeg: Vec<usize> = (0..n).map(|v| g.inc(v).len()).collect();
    let mut order = Vec::with_capacity(n);
    order.extend((0..n).filter(|&v| indeg[v] == 0));
    let mut head = 0;
    while head < order.len() {
        let v = order[head];
        head += 1;
        for &u in g.out(v) {
            let u = u as usize;
            indeg[u] -= 1;
            if indeg[u] == 0 {
                order.push(u);
            }
        }
    }
    if order.len() == n {
        return Ok(order);
    }
    let mut alive = vec![true; n];
    for &v in &order {
        alive[v] = false;
    }
    let cycle = find_cycle_among(g, &alive);
    Err(Error::NotAcyclic {
        cycle: cycle.iter().map(|&v| g.ids[v].to_string()).collect(),
    })
}

fn require_dag(g: &Frozen) -> Result<Vec<usize>> {
    require_directed(g)?;
    topo_order(g)
}

/// Whether the graph is directed and has no directed cycle (a self-loop is a cycle).
pub fn is_directed_acyclic_graph(snapshot: &Snapshot) -> bool {
    let g = snapshot.frozen();
    g.directed && topo_order(&g).is_ok()
}

/// Topological generations: generation 0 holds the nodes without predecessors, generation `k`
/// the nodes whose predecessors all lie in earlier generations; each generation sorted.
pub fn topological_generations(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let mut indeg: Vec<usize> = (0..n).map(|v| g.inc(v).len()).collect();
    let mut current: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut out = Vec::new();
    while !current.is_empty() {
        let mut next = Vec::new();
        for &v in &current {
            for &u in g.out(v) {
                let u = u as usize;
                indeg[u] -= 1;
                if indeg[u] == 0 {
                    next.push(u);
                }
            }
        }
        out.push(to_ids(&g, current));
        next.sort_unstable();
        current = next;
    }
    Ok(out)
}

/// Every topological order in lexicographic order, at most `limit` of them (all when `None`).
/// The number of orders can grow factorially with the graph, but each one takes at most
/// `O((n + m) log n)`: the nodes that can come next are kept in an ordered set, which placing a
/// node and taking it back change only at that node and its successors, and every partial order
/// leads to a complete one. `LimitExceeded` when there is no memory for the next one.
pub fn all_topological_sorts(
    snapshot: &Snapshot,
    limit: Option<usize>,
) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let limit = limit.unwrap_or(usize::MAX);
    if n == 0 {
        return Ok(vec![Vec::new(); limit.min(1)]);
    }
    let mut indeg: Vec<usize> = (0..n).map(|v| g.inc(v).len()).collect();
    // The unplaced nodes whose predecessors are all placed.
    let mut ready: BTreeSet<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut out = Lists::new("topological orders");
    // The smallest node to try next after `order`.
    let mut from = 0;
    while out.lists.len() < limit {
        if let Some(&v) = ready.range(from..).next() {
            ready.remove(&v);
            order.push(v);
            for &u in g.out(v) {
                let u = u as usize;
                indeg[u] -= 1;
                if indeg[u] == 0 {
                    ready.insert(u);
                }
            }
            if order.len() == n {
                out.push(to_ids(&g, order.iter().copied()))?;
            }
            from = 0;
        } else if let Some(v) = order.pop() {
            for &u in g.out(v) {
                let u = u as usize;
                if indeg[u] == 0 {
                    ready.remove(&u);
                }
                indeg[u] += 1;
            }
            ready.insert(v);
            from = v + 1;
        } else {
            break;
        }
    }
    Ok(out.lists.into_inner())
}

fn longest(g: &Frozen, order: &[usize], weighted: bool) -> (u128, Vec<usize>) {
    let n = g.n();
    let mut dist = vec![0u128; n];
    let mut pred = vec![NONE; n];
    for &v in order {
        for (&u, &w) in g.inc(v).iter().zip(g.inc_w(v)) {
            let u = u as usize;
            let d = dist[u] + if weighted { u128::from(w) } else { 1 };
            if d > dist[v] {
                dist[v] = d;
                pred[v] = u as u32;
            }
        }
    }
    let Some(&end) = order.iter().max_by_key(|&&v| (dist[v], Reverse(v))) else {
        return (0, Vec::new());
    };
    let mut path = vec![end];
    let mut cur = end;
    while pred[cur] != NONE {
        cur = pred[cur] as usize;
        path.push(cur);
    }
    path.reverse();
    (dist[end], path)
}

/// One longest path of a DAG (by total weight, or edge count when unweighted); ties are
/// broken towards smaller IDs. Empty for a graph without nodes.
pub fn dag_longest_path(snapshot: &Snapshot, weighted: bool) -> Result<Path> {
    let g = snapshot.frozen();
    let order = require_dag(&g)?;
    Ok(to_ids(&g, longest(&g, &order, weighted).1))
}

/// Length of the longest path of a DAG.
pub fn dag_longest_path_length(snapshot: &Snapshot, weighted: bool) -> Result<u128> {
    let g = snapshot.frozen();
    let order = require_dag(&g)?;
    Ok(longest(&g, &order, weighted).0)
}

/// Transitive closure of a directed graph as a new snapshot: an edge `u -> v` for every `v`
/// reachable from `u`. Existing edges keep their weights; added edges get weight 1.
/// `reflexive`: `Some(true)` adds a self-loop at every node, `Some(false)` at the nodes on a
/// cycle, `None` none (existing self-loops are always kept).
pub fn transitive_closure(snapshot: &Snapshot, reflexive: Option<bool>) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    let n = g.n();
    let mut edges = Large::new(Vec::new());
    let mut seen = vec![usize::MAX; n];
    let mut queue = Vec::new();
    for v in 0..n {
        // Nodes reachable from v by at least one edge; v itself is among them iff on a cycle.
        queue.clear();
        for &u in g.out(v) {
            if seen[u as usize] != v {
                seen[u as usize] = v;
                queue.push(u as usize);
            }
        }
        let mut head = 0;
        while head < queue.len() {
            let x = queue[head];
            head += 1;
            for &u in g.out(x) {
                if seen[u as usize] != v {
                    seen[u as usize] = v;
                    queue.push(u as usize);
                }
            }
        }
        let on_cycle = seen[v] == v;
        let mut targets: Vec<usize> = queue.iter().copied().filter(|&u| u != v).collect();
        let self_loop = g.has_self_loop(v)
            || match reflexive {
                Some(true) => true,
                Some(false) => on_cycle,
                None => false,
            };
        if self_loop {
            targets.push(v);
        }
        targets.sort_unstable();
        reserve(&mut edges, targets.len(), "the list of the edges")?;
        for u in targets {
            let w = g.weight(v, u).unwrap_or(1);
            edges.push((g.id(v), g.id(u), w));
        }
    }
    new_snapshot(true, &g.ids, &edges, "transitive closure")
}

/// Transitive reduction of a DAG as a new snapshot: the fewest edges with the same
/// reachability (unique for a DAG). Kept edges keep their weights.
pub fn transitive_reduction(snapshot: &Snapshot) -> Result<Snapshot> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let mut mark = vec![usize::MAX; n];
    let mut edges = Vec::new();
    let mut stack = Vec::new();
    for u in 0..n {
        // Nodes reachable from u through a path of length >= 2.
        stack.clear();
        for &c in g.out(u) {
            for &d in g.out(c as usize) {
                if mark[d as usize] != u {
                    mark[d as usize] = u;
                    stack.push(d as usize);
                }
            }
        }
        while let Some(x) = stack.pop() {
            for &d in g.out(x) {
                if mark[d as usize] != u {
                    mark[d as usize] = u;
                    stack.push(d as usize);
                }
            }
        }
        for (&v, &w) in g.out(u).iter().zip(g.out_w(u)) {
            if mark[v as usize] != u {
                edges.push((g.id(u), g.id(v as usize), w));
            }
        }
    }
    new_snapshot(true, &g.ids, &edges, "transitive reduction")
}

/// `marks[v]` is true for `v` and its ancestors.
fn ancestor_marks(g: &Frozen, v: usize) -> Vec<bool> {
    let mut seen = vec![false; g.n()];
    seen[v] = true;
    let mut stack = vec![v];
    while let Some(x) = stack.pop() {
        for &p in g.inc(x) {
            if !seen[p as usize] {
                seen[p as usize] = true;
                stack.push(p as usize);
            }
        }
    }
    seen
}

fn lca(g: &Frozen, a: &[bool], b: &[bool]) -> Option<usize> {
    let mut cur = (0..g.n()).find(|&v| a[v] && b[v])?;
    // Walk down to a common ancestor without common-ancestor successors.
    while let Some(next) = g
        .out(cur)
        .iter()
        .map(|&u| u as usize)
        .find(|&u| a[u] && b[u])
    {
        cur = next;
    }
    Some(cur)
}

/// A lowest common ancestor of `u` and `v` in a DAG: a common ancestor (each node is its own
/// ancestor) none of whose successors is a common ancestor, `None` if there is none. Found by
/// walking down from the smallest common ancestor along smallest successors.
pub fn lowest_common_ancestor(snapshot: &Snapshot, u: &str, v: &str) -> Result<Option<Arc<str>>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let (a, b) = (g.index(u)?, g.index(v)?);
    Ok(lca(&g, &ancestor_marks(&g, a), &ancestor_marks(&g, b)).map(|x| g.id(x)))
}

/// Entries of the ancestor marks [`all_pairs_lowest_common_ancestor`] may keep between pairs.
const LCA_CACHE_ENTRIES: usize = 1 << 24;

#[cfg(test)]
thread_local! {
    static BATCH_SLOTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`lowest_common_ancestor`] of each pair, `((u, v), lca)` for the pairs that have one, in
/// order. `O(n + m)` per pair; a node with itself needs no search. Pairs sharing an endpoint
/// reuse its ancestor marks, kept until their last use but at most `max(2, 2^24 / n)` at once
/// (least recently used first out): rebuilding a mask costs no more than the pair's own walk,
/// so the extra memory stays `O(n + 2^24)` whatever the number of pairs.
pub fn all_pairs_lowest_common_ancestor(
    snapshot: &Snapshot,
    pairs: &[(&str, &str)],
) -> Result<Vec<(Edge, Arc<str>)>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let capacity = (LCA_CACHE_ENTRIES / g.n().max(1)).max(2);
    let mut out = Vec::new();
    lca_pairs(&g, pairs, capacity, |a, b, found| {
        if let Some(c) = found {
            out.push(((g.id(a), g.id(b)), g.id(c)));
        }
    })?;
    Ok(out)
}

/// The lowest common ancestor of each pair, with at most `capacity >= 2` ancestor marks alive
/// at once, each dropped after its last use or when it is the least recently used one; also
/// the most marks that were alive at once.
fn lca_pairs(
    g: &Frozen,
    pairs: &[(&str, &str)],
    capacity: usize,
    mut emit: impl FnMut(usize, usize, Option<usize>),
) -> Result<usize> {
    // Resolve IDs twice rather than storing one index pair per query, even for misses.
    let indexed = pairs
        .iter()
        .map(|(u, v)| -> Result<_> { Ok((g.index(u)?, g.index(v)?)) });
    let mut last = std::collections::HashMap::new();
    for (i, pair) in indexed.clone().enumerate() {
        let (a, b) = pair?;
        last.insert(a, i);
        last.insert(b, i);
    }
    // node -> (its marks, the last pair that used them)
    let mut cache: std::collections::HashMap<usize, (Vec<bool>, usize)> = Default::default();
    let mut peak = 0;
    for (i, pair) in indexed.enumerate() {
        let (a, b) = pair?;
        if a == b {
            emit(a, b, Some(a));
        } else {
            for x in [a, b] {
                if let Some(entry) = cache.get_mut(&x) {
                    entry.1 = i;
                    continue;
                }
                if cache.len() >= capacity
                    && let Some(old) = cache.iter().map(|(&k, e)| (e.1, k)).min()
                {
                    cache.remove(&old.1);
                }
                cache.insert(x, (ancestor_marks(g, x), i));
            }
            peak = peak.max(cache.len());
            emit(a, b, lca(g, &cache[&a].0, &cache[&b].0));
        }
        for x in [a, b] {
            if last[&x] == i {
                cache.remove(&x);
            }
        }
    }
    #[cfg(test)]
    BATCH_SLOTS.set(last.capacity() + cache.capacity());
    Ok(peak)
}

/// Moral graph of the ancestral set `keep`: arcs as undirected edges plus edges between the
/// parents of every node, as adjacency lists. The parents of a node with several of them are
/// joined through one extra vertex of their own (indexes from `g.n()` on), never blocked,
/// instead of a clique: reachability between graph nodes is the same, and the lists hold
/// `O(n + m)` entries rather than a quadratic number.
fn moral_ancestral(g: &Frozen, keep: &[bool]) -> Vec<Vec<usize>> {
    let n = g.n();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for v in 0..n {
        if !keep[v] {
            continue;
        }
        let parents: Vec<usize> = g
            .inc(v)
            .iter()
            .map(|&p| p as usize)
            .filter(|&p| keep[p] && p != v)
            .collect();
        for &p in &parents {
            adj[p].push(v);
            adj[v].push(p);
        }
        if parents.len() >= 2 {
            let family = adj.len();
            for &p in &parents {
                adj[p].push(family);
            }
            adj.push(parents);
        }
    }
    // Only reachability matters, so neither sorting nor removing duplicates is needed.
    adj
}

/// Nodes reachable in `adj` from `from`, not expanding nodes of `stop` (which are reached and
/// included), restricted to `keep`; the extra vertices of [`moral_ancestral`] are kept and never
/// stop.
fn closure(adj: &[Vec<usize>], from: &[usize], stop: &[bool], keep: &[bool]) -> Vec<bool> {
    let n = keep.len();
    let mut seen = vec![false; adj.len()];
    let mut stack: Vec<usize> = from.to_vec();
    for &x in from {
        seen[x] = true;
    }
    let mut start = vec![false; n];
    for &x in from {
        start[x] = true;
    }
    let ticker = Ticker::new();
    while let Some(x) = stack.pop() {
        ticker.tick();
        if x < n && stop[x] && !start[x] {
            continue;
        }
        for &y in &adj[x] {
            if (y >= n || keep[y]) && !seen[y] {
                seen[y] = true;
                stack.push(y);
            }
        }
    }
    seen.truncate(n);
    seen
}

struct DSets {
    x: Vec<usize>,
    y: Vec<usize>,
    z: Vec<bool>,
}

fn d_sets(g: &Frozen, x: &[&str], y: &[&str], z: &[&str]) -> Result<DSets> {
    let n = g.n();
    let mut owner = vec![0u8; n];
    let mut fill = |ids: &[&str], tag: u8| -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for id in ids {
            let v = g.index(id)?;
            if owner[v] != 0 && owner[v] != tag {
                return Err(Error::InvalidArgument(format!(
                    "the node sets must be disjoint; {id:?} is in two of them"
                )));
            }
            if owner[v] == 0 {
                owner[v] = tag;
                out.push(v);
            }
        }
        Ok(out)
    };
    let x = fill(x, 1)?;
    let y = fill(y, 2)?;
    let zs = fill(z, 3)?;
    let mut z = vec![false; n];
    for v in zs {
        z[v] = true;
    }
    Ok(DSets { x, y, z })
}

fn ancestral(g: &Frozen, seeds: impl IntoIterator<Item = usize>) -> Vec<bool> {
    let mut keep = vec![false; g.n()];
    let mut stack: Vec<usize> = Vec::new();
    for v in seeds {
        if !keep[v] {
            keep[v] = true;
            stack.push(v);
        }
    }
    while let Some(x) = stack.pop() {
        for &p in g.inc(x) {
            if !keep[p as usize] {
                keep[p as usize] = true;
                stack.push(p as usize);
            }
        }
    }
    keep
}

/// Whether `z` d-separates `x` from `y` in a DAG (every path between them is blocked), tested
/// by separation in the moral graph of the ancestors of `x ∪ y ∪ z` (Lauritzen). The three
/// sets must be disjoint.
pub fn is_d_separator(snapshot: &Snapshot, x: &[&str], y: &[&str], z: &[&str]) -> Result<bool> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let s = d_sets(&g, x, y, z)?;
    let zs: Vec<usize> = (0..g.n()).filter(|&v| s.z[v]).collect();
    let keep = ancestral(&g, s.x.iter().chain(&s.y).chain(&zs).copied());
    let adj = moral_ancestral(&g, &keep);
    let mut blocked = s.z.clone();
    for &v in &s.x {
        blocked[v] = false;
    }
    let reach = closure(&adj, &s.x, &blocked, &keep);
    Ok(!s.y.iter().any(|&v| reach[v] && !s.z[v]))
}

/// A minimal d-separator of `x` and `y` in a DAG (van der Zander, Liśkiewicz and Textor):
/// contains `included`, lies within `restricted` (all nodes when `None`), and no proper subset
/// with these properties separates. `None` if no separator exists under the constraints.
pub fn find_minimal_d_separator(
    snapshot: &Snapshot,
    x: &[&str],
    y: &[&str],
    included: &[&str],
    restricted: Option<&[&str]>,
) -> Result<Option<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let s = d_sets(&g, x, y, included)?;
    let inc: Vec<usize> = (0..n).filter(|&v| s.z[v]).collect();
    let allowed = match restricted {
        None => vec![true; n],
        Some(r) => {
            let mut a = vec![false; n];
            for v in g.indexes(r)? {
                a[v] = true;
            }
            a
        }
    };
    if inc.iter().any(|&v| !allowed[v]) {
        return Err(Error::InvalidArgument(
            "included must be a subset of restricted".into(),
        ));
    }
    let keep = ancestral(&g, s.x.iter().chain(&s.y).chain(&inc).copied());
    let adj = moral_ancestral(&g, &keep);
    let mut in_xy = vec![false; n];
    for &v in s.x.iter().chain(&s.y) {
        in_xy[v] = true;
    }
    let z_init: Vec<bool> = (0..n).map(|v| allowed[v] && keep[v] && !in_xy[v]).collect();
    let x_closure = closure(&adj, &s.x, &z_init, &keep);
    if s.y.iter().any(|&v| x_closure[v]) {
        return Ok(None);
    }
    let z_mid: Vec<bool> = (0..n)
        .map(|v| z_init[v] && (x_closure[v] || s.z[v]))
        .collect();
    let y_closure = closure(&adj, &s.y, &z_mid, &keep);
    let found = (0..n).filter(|&v| z_mid[v] && (y_closure[v] || s.z[v]));
    Ok(Some(to_ids(&g, found)))
}

/// Whether `z` is a minimal d-separator of `x` and `y` (see [`find_minimal_d_separator`] for
/// the meaning of `included` and `restricted`).
pub fn is_minimal_d_separator(
    snapshot: &Snapshot,
    x: &[&str],
    y: &[&str],
    z: &[&str],
    included: &[&str],
    restricted: Option<&[&str]>,
) -> Result<bool> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let s = d_sets(&g, x, y, z)?;
    let mut inc = vec![false; n];
    for v in g.indexes(included)? {
        inc[v] = true;
    }
    if (0..n).any(|v| inc[v] && !s.z[v]) {
        return Err(Error::InvalidArgument(
            "included nodes must be in the proposed separator".into(),
        ));
    }
    if let Some(r) = restricted {
        let mut allowed = vec![false; n];
        for v in g.indexes(r)? {
            allowed[v] = true;
        }
        if (0..n).any(|v| s.z[v] && !allowed[v]) {
            return Err(Error::InvalidArgument(
                "the proposed separator must lie within restricted".into(),
            ));
        }
    }
    let inc_list: Vec<usize> = (0..n).filter(|&v| inc[v]).collect();
    let keep = ancestral(&g, s.x.iter().chain(&s.y).chain(&inc_list).copied());
    let adj = moral_ancestral(&g, &keep);
    let x_closure = closure(&adj, &s.x, &s.z, &keep);
    if s.y.iter().any(|&v| x_closure[v]) {
        return Ok(false);
    }
    if (0..n).any(|v| s.z[v] && !keep[v]) {
        return Ok(false);
    }
    let y_closure = closure(&adj, &s.y, &s.z, &keep);
    Ok((0..n).all(|v| !s.z[v] || inc[v] || (x_closure[v] && y_closure[v])))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::rng::Rng;
    use super::*;
    use crate::graph::Graph;

    fn snapshot(nodes: &[&str], edges: &[(&str, &str)]) -> Snapshot {
        let mut names: BTreeSet<&str> = nodes.iter().copied().collect();
        for &(u, v) in edges {
            names.extend([u, v]);
        }
        let mut g = Graph::directed();
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().map(|&(u, v)| (u, v, 1))).unwrap();
        g.commit("test")
    }

    /// The cycle each DAG function reports, which must be closed and use only real arcs.
    fn check_cycles(s: &Snapshot) -> Vec<Vec<String>> {
        let results = [
            topological_generations(s).map(|_| ()),
            dag_longest_path(s, true).map(|_| ()),
            transitive_reduction(s).map(|_| ()),
            all_topological_sorts(s, Some(1)).map(|_| ()),
        ];
        results
            .into_iter()
            .map(|r| match r {
                Err(Error::NotAcyclic { cycle }) => {
                    assert!(cycle.len() >= 2 && cycle[0] == cycle[cycle.len() - 1]);
                    for e in cycle.windows(2) {
                        assert!(s.has_edge(&e[0], &e[1]), "{cycle:?}");
                    }
                    cycle
                }
                other => panic!("expected NotAcyclic, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn moral_graphs_join_co_parents_in_linear_space() {
        // The former moral graph, with a clique on every set of co-parents.
        fn cliques(g: &Frozen, keep: &[bool]) -> Vec<Vec<usize>> {
            let n = g.n();
            let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
            for v in (0..n).filter(|&v| keep[v]) {
                let parents: Vec<usize> = g
                    .inc(v)
                    .iter()
                    .map(|&p| p as usize)
                    .filter(|&p| keep[p] && p != v)
                    .collect();
                for &p in &parents {
                    adj[p].push(v);
                    adj[v].push(p);
                }
                for (i, &p) in parents.iter().enumerate() {
                    for &q in &parents[i + 1..] {
                        adj[p].push(q);
                        adj[q].push(p);
                    }
                }
            }
            adj
        }
        let mut rng = Rng::new(111);
        for _ in 0..300 {
            let n = 1 + rng.below(8) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in u + 1..n {
                    if rng.below(3) == 0 {
                        edges.push((refs[u], refs[v]));
                    }
                }
            }
            let s = snapshot(&refs, &edges);
            let g = s.frozen();
            let keep: Vec<bool> = (0..n).map(|_| rng.below(4) != 0).collect();
            let stop: Vec<bool> = (0..n).map(|_| rng.below(3) == 0).collect();
            let from: Vec<usize> = (0..n).filter(|&v| keep[v] && rng.below(3) == 0).collect();
            assert_eq!(
                closure(&moral_ancestral(&g, &keep), &from, &stop, &keep),
                closure(&cliques(&g, &keep), &from, &stop, &keep)
            );
        }
        // One child with k parents: about 4k adjacency entries instead of k^2.
        let k = 2000;
        let names: Vec<String> = (0..k).map(|i| format!("p{i:04}")).collect();
        let edges: Vec<(&str, &str)> = names.iter().map(|p| (p.as_str(), "z")).collect();
        let s = snapshot(&[], &edges);
        let g = s.frozen();
        let adj = moral_ancestral(&g, &vec![true; g.n()]);
        assert!(adj.iter().map(Vec::len).sum::<usize>() <= 4 * k);
        assert!(!is_d_separator(&s, &["p0000"], &["p0001"], &["z"]).unwrap());
        assert!(is_d_separator(&s, &["p0000"], &["p0001"], &[]).unwrap());
    }

    /// Against every permutation in lexicographic order. The search for the next node once began at
    /// the first node of the graph in every step, which took quadratic time for a single order.
    #[test]
    fn topological_orders_match_brute_force() {
        fn extend(
            arcs: &[(usize, usize)],
            n: usize,
            order: &mut Vec<usize>,
            out: &mut Vec<Vec<usize>>,
        ) {
            if order.len() == n {
                out.push(order.clone());
            }
            for v in 0..n {
                let ready = arcs.iter().all(|&(u, x)| x != v || order.contains(&u));
                if ready && !order.contains(&v) {
                    order.push(v);
                    extend(arcs, n, order, out);
                    order.pop();
                }
            }
        }
        let mut rng = super::super::rng::Rng::new(304);
        for round in 0..200 {
            let n = rng.below(7) as usize;
            // Arcs along a random order, so that index order is not topological.
            let mut hidden: Vec<usize> = (0..n).collect();
            rng.shuffle(&mut hidden);
            let mut arcs = Vec::new();
            for i in 0..n {
                for j in i + 1..n {
                    if rng.below(3) == 0 {
                        arcs.push((hidden[i], hidden[j]));
                    }
                }
            }
            let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let mut g = Graph::directed();
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            g.add_edges(arcs.iter().map(|&(u, v)| (&*names[u], &*names[v], 1)))
                .unwrap();
            let s = g.commit("dag");
            let mut want = Vec::new();
            extend(&arcs, n, &mut Vec::new(), &mut want);
            for limit in [None, Some(0), Some(1), Some(2), Some(5), Some(want.len())] {
                let got: Vec<Vec<usize>> = all_topological_sorts(&s, limit)
                    .unwrap()
                    .iter()
                    .map(|order| order.iter().map(|v| v.parse().unwrap()).collect())
                    .collect();
                let len = limit.unwrap_or(usize::MAX).min(want.len());
                assert_eq!(got, want[..len], "round {round}, limit {limit:?}");
            }
        }
    }

    #[test]
    fn reported_cycles_use_real_arcs() {
        // The cycle feeds a smaller sink and a smaller source with a chain into it.
        let s = snapshot(&[], &[("b", "c"), ("c", "b"), ("b", "a")]);
        for cycle in check_cycles(&s) {
            assert_eq!(cycle, ["c", "b", "c"]);
        }
        let s = snapshot(
            &[],
            &[("0", "x"), ("x", "y"), ("y", "x"), ("y", "1"), ("1", "2")],
        );
        check_cycles(&s);
        let s = snapshot(&[], &[("a", "a")]);
        for cycle in check_cycles(&s) {
            assert_eq!(cycle, ["a", "a"]);
        }
        let mut rng = Rng::new(110);
        let mut cyclic = 0;
        for _ in 0..300 {
            let n = 1 + rng.below(7) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in 0..n {
                    if rng.below(6) == 0 {
                        edges.push((refs[u], refs[v]));
                    }
                }
            }
            let s = snapshot(&refs, &edges);
            if !is_directed_acyclic_graph(&s) {
                cyclic += 1;
                check_cycles(&s);
            }
        }
        assert!(cyclic > 50);
    }

    #[test]
    fn dag_validation_uses_a_fifo_on_disjoint_arcs() {
        let names: Vec<String> = (0..1024).map(|i| format!("{i:04}")).collect();
        let arcs: Vec<_> = names
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[to, from]| (from.as_str(), to.as_str()))
            .collect();
        let s = snapshot(&[], &arcs);
        assert_eq!(
            lowest_common_ancestor(&s, "0001", "0000")
                .unwrap()
                .as_deref(),
            Some("0001")
        );
        let expected: Vec<_> = (1..1024).step_by(2).chain((0..1024).step_by(2)).collect();
        assert_eq!(require_dag(&s.frozen()).unwrap(), expected);
    }

    #[test]
    fn lca_misses_use_bounded_scratch() {
        let s = snapshot(&["a", "b"], &[]);
        let slots = |count| {
            let pairs = vec![("a", "b"); count];
            let hits = all_pairs_lowest_common_ancestor(&s, &pairs).unwrap();
            assert!(hits.is_empty());
            BATCH_SLOTS.get() + hits.capacity()
        };
        assert_eq!(slots(2), slots(16384));
    }

    #[test]
    fn lca_marks_are_released_and_bounded() {
        // A chain 0 -> 1 -> ... and isolated nodes.
        let names: Vec<String> = (0..40).map(|i| format!("{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let chain: Vec<(&str, &str)> = refs[..20].windows(2).map(|w| (w[0], w[1])).collect();
        let s = snapshot(&refs, &chain);
        let g = s.frozen();
        let single = |a: usize, b: usize| {
            lowest_common_ancestor(&s, refs[a], refs[b])
                .unwrap()
                .map(|x| g.index(&x).unwrap())
        };
        let batch = |pairs: &[(usize, usize)], capacity| {
            let ids: Vec<_> = pairs.iter().map(|&(a, b)| (refs[a], refs[b])).collect();
            let mut found = Vec::new();
            let peak = lca_pairs(&g, &ids, capacity, |_, _, c| found.push(c)).unwrap();
            (found, peak)
        };
        // Identities need no marks; disjoint pairs keep only their own.
        let same: Vec<(usize, usize)> = (0..40).map(|v| (v, v)).collect();
        let (found, peak) = batch(&same, 1000);
        assert_eq!(peak, 0);
        assert_eq!(found, (0..40).map(Some).collect::<Vec<_>>());
        let disjoint: Vec<(usize, usize)> = (0..20).map(|i| (2 * i, 2 * i + 1)).collect();
        let (found, peak) = batch(&disjoint, 1000);
        assert_eq!(peak, 2);
        let want: Vec<Option<usize>> = disjoint.iter().map(|&(a, b)| single(a, b)).collect();
        assert_eq!(found, want);
        // Shared endpoints in any order, with as few marks as allowed.
        let mut rng = Rng::new(252);
        let pairs: Vec<(usize, usize)> = (0..300)
            .map(|_| (rng.below(40) as usize, rng.below(40) as usize))
            .collect();
        let want: Vec<Option<usize>> = pairs.iter().map(|&(a, b)| single(a, b)).collect();
        for capacity in [2, 3, 7, 1000] {
            let (found, peak) = batch(&pairs, capacity);
            assert_eq!(found, want, "capacity {capacity}");
            assert!(peak <= capacity.max(2), "{peak} > {capacity}");
        }
        let ids: Vec<(&str, &str)> = pairs.iter().map(|&(a, b)| (refs[a], refs[b])).collect();
        let all = all_pairs_lowest_common_ancestor(&s, &ids).unwrap();
        let expected: Vec<(Edge, Arc<str>)> = pairs
            .iter()
            .zip(&want)
            .filter_map(|(&(a, b), c)| c.map(|c| ((g.id(a), g.id(b)), g.id(c))))
            .collect();
        assert_eq!(all, expected);
        // An unknown ID fails the whole batch, even after answerable pairs, naming the first one.
        let err = all_pairs_lowest_common_ancestor(&s, &[("00", "00"), ("00", "x1"), ("x2", "01")]);
        assert_eq!(err, Err(Error::NodeNotFound("x1".into())));
    }
}
