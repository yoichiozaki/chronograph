//! Directed acyclic graphs: acyclicity, topological generations and orders, longest paths,
//! transitive closure and reduction, lowest common ancestors and d-separation.
//!
//! Functions that need a DAG fail with [`Error::NotAcyclic`] (listing one cycle) on a graph
//! with a directed cycle and with [`Error::RequiresDirected`] on an undirected graph.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::{Edge, Path, new_snapshot, require_directed, to_ids};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// One directed cycle among `alive` nodes (each of which has an alive successor).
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
        v = g
            .out(v)
            .iter()
            .map(|&u| u as usize)
            .find(|&u| alive[u])
            .unwrap_or(v);
    }
    let mut cycle = walk[pos[v]..].to_vec();
    cycle.push(v);
    cycle
}

/// The lexicographically smallest topological order (Kahn with a min-heap), or `NotAcyclic`.
pub(crate) fn topo_order(g: &Frozen) -> Result<Vec<usize>> {
    let n = g.n();
    let mut indeg: Vec<usize> = (0..n).map(|v| g.inc(v).len()).collect();
    let mut heap: BinaryHeap<Reverse<usize>> =
        (0..n).filter(|&v| indeg[v] == 0).map(Reverse).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse(v)) = heap.pop() {
        order.push(v);
        for &u in g.out(v) {
            let u = u as usize;
            indeg[u] -= 1;
            if indeg[u] == 0 {
                heap.push(Reverse(u));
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
/// The number of orders can grow factorially with the graph.
pub fn all_topological_sorts(
    snapshot: &Snapshot,
    limit: Option<usize>,
) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let n = g.n();
    let limit = limit.unwrap_or(usize::MAX);
    let mut indeg: Vec<usize> = (0..n).map(|v| g.inc(v).len()).collect();
    let mut used = vec![false; n];
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut out = Vec::new();
    // Frames: the candidate scanned next at each depth.
    let mut next_candidate: Vec<usize> = vec![0];
    while let Some(&start) = next_candidate.last() {
        if out.len() >= limit {
            break;
        }
        if order.len() == n {
            out.push(to_ids(&g, order.iter().copied()));
            next_candidate.pop();
            if let Some(v) = order.pop() {
                used[v] = false;
                for &u in g.out(v) {
                    indeg[u as usize] += 1;
                }
            }
            continue;
        }
        match (start..n).find(|&v| !used[v] && indeg[v] == 0) {
            Some(v) => {
                if let Some(top) = next_candidate.last_mut() {
                    *top = v + 1;
                }
                used[v] = true;
                order.push(v);
                for &u in g.out(v) {
                    indeg[u as usize] -= 1;
                }
                next_candidate.push(0);
            }
            None => {
                next_candidate.pop();
                if let Some(v) = order.pop() {
                    used[v] = false;
                    for &u in g.out(v) {
                        indeg[u as usize] += 1;
                    }
                }
            }
        }
    }
    if n == 0 && limit > 0 {
        return Ok(vec![Vec::new()]);
    }
    Ok(out)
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
    let mut edges = Vec::new();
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

/// [`lowest_common_ancestor`] of each pair, `((u, v), lca)` for the pairs that have one.
///
/// Auxiliary memory is one ancestor mask per endpoint that still has a pending use with a
/// different partner, released after its last use; an identity pair `(u, u)` is answered as `u`
/// without a mask, since the walk from any ancestor of `u` in a DAG stops at `u`.
pub fn all_pairs_lowest_common_ancestor(
    snapshot: &Snapshot,
    pairs: &[(&str, &str)],
) -> Result<Vec<(Edge, Arc<str>)>> {
    let g = snapshot.frozen();
    require_dag(&g)?;
    let resolved = pairs
        .iter()
        .map(|(u, v)| -> Result<(usize, usize)> { Ok((g.index(u)?, g.index(v)?)) })
        .collect::<Result<Vec<_>>>()?;
    // Remaining pairs (with distinct endpoints) that still need each endpoint's mask.
    let mut pending: std::collections::HashMap<usize, usize> = Default::default();
    for &(a, b) in resolved.iter().filter(|(a, b)| a != b) {
        *pending.entry(a).or_insert(0) += 1;
        *pending.entry(b).or_insert(0) += 1;
    }
    let mut cache: std::collections::HashMap<usize, Vec<bool>> = Default::default();
    let mut out = Vec::new();
    for &(a, b) in &resolved {
        if a == b {
            out.push(((g.id(a), g.id(b)), g.id(a)));
            continue;
        }
        for x in [a, b] {
            cache.entry(x).or_insert_with(|| ancestor_marks(&g, x));
        }
        if let Some(c) = lca(&g, &cache[&a], &cache[&b]) {
            out.push(((g.id(a), g.id(b)), g.id(c)));
        }
        for x in [a, b] {
            let left = pending.get_mut(&x).expect("endpoint has a pending use");
            *left -= 1;
            if *left == 0 {
                pending.remove(&x);
                cache.remove(&x);
            }
        }
    }
    Ok(out)
}

/// Moral graph of the ancestral set `keep`: arcs as undirected edges plus edges between the
/// parents of every node, as adjacency lists over all node indexes.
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
        for (i, &p) in parents.iter().enumerate() {
            for &q in &parents[i + 1..] {
                adj[p].push(q);
                adj[q].push(p);
            }
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    adj
}

/// Nodes reachable in `adj` from `from`, not expanding nodes of `stop` (which are reached and
/// included), restricted to `keep`.
fn closure(adj: &[Vec<usize>], from: &[usize], stop: &[bool], keep: &[bool]) -> Vec<bool> {
    let mut seen = vec![false; adj.len()];
    let mut stack: Vec<usize> = from.to_vec();
    for &x in from {
        seen[x] = true;
    }
    let mut start = vec![false; adj.len()];
    for &x in from {
        start[x] = true;
    }
    while let Some(x) = stack.pop() {
        if stop[x] && !start[x] {
            continue;
        }
        for &y in &adj[x] {
            if keep[y] && !seen[y] {
                seen[y] = true;
                stack.push(y);
            }
        }
    }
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
