//! Cycles, Eulerian circuits and paths, and simple paths: one cycle by depth-first search,
//! all simple cycles (Johnson; Gupta and Suzumura when bounded), cycle bases (Paton; de Pina's
//! minimum basis), girth, Hierholzer's algorithm and simple path enumeration.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use super::frozen::{Frozen, NONE};
use super::{Edge, Lists, Path, check_dense, require_nodes, require_undirected, to_ids};
use crate::cancel::{self, Large, poll_by};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// One cycle found by depth-first search from `source` (or from every node in ID order) as its
/// edges in traversal order, `None` if there is none. In an undirected graph an edge is never
/// traversed back, so cycles have at least three edges unless one is a self-loop.
pub fn find_cycle(snapshot: &Snapshot, source: Option<&str>) -> Result<Option<Vec<Edge>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let starts: Vec<usize> = match source {
        Some(s) => vec![g.index(s)?],
        None => (0..n).collect(),
    };
    // 0 = unvisited, 1 = on the stack, 2 = finished.
    let mut state = vec![0u8; n];
    let mut parent = vec![usize::MAX; n];
    for s in starts {
        if state[s] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(s, 0)];
        state[s] = 1;
        while let Some(&(v, pos)) = stack.last() {
            let nbrs = g.out(v);
            if pos == nbrs.len() {
                state[v] = 2;
                stack.pop();
                continue;
            }
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let u = nbrs[pos] as usize;
            if !g.directed && u == parent[v] && u != v {
                continue;
            }
            if state[u] == 1 {
                // Back edge v -> u closes a cycle u ... v -> u.
                let mut nodes = vec![v];
                let mut x = v;
                while x != u {
                    x = parent[x];
                    nodes.push(x);
                }
                nodes.reverse();
                let mut edges: Vec<Edge> =
                    nodes.windows(2).map(|w| (g.id(w[0]), g.id(w[1]))).collect();
                edges.push((g.id(v), g.id(u)));
                return Ok(Some(edges));
            }
            if state[u] == 0 {
                state[u] = 1;
                parent[u] = v;
                stack.push((u, 0));
            }
        }
    }
    Ok(None)
}

/// Canonical form of a cycle: rotated to start at its smallest node; for undirected graphs
/// also oriented so the second node is smaller than the last.
fn canonical(mut cycle: Vec<usize>, directed: bool) -> Vec<usize> {
    if let Some(pos) = (0..cycle.len()).min_by_key(|&i| cycle[i]) {
        cycle.rotate_left(pos);
    }
    if !directed && cycle.len() > 2 && cycle[1] > cycle[cycle.len() - 1] {
        cycle[1..].reverse();
    }
    cycle
}

/// Scratch arrays of [`cyclic_parts`], indexed by node and reset after every call.
struct Split {
    index: Vec<u32>,
    low: Vec<u32>,
    on_stack: Vec<bool>,
}

/// The parts of the subgraph induced by `nodes` (marked in `member`) that hold its cycles of
/// at least two nodes, each sorted: the strongly connected components of at least two nodes,
/// or, in an undirected graph, the biconnected blocks of at least three nodes (several blocks
/// can share a cut node). `O(nodes + their edges)`.
fn cyclic_parts(
    g: &Frozen,
    nodes: &[usize],
    member: &[bool],
    split: &mut Split,
) -> Vec<Vec<usize>> {
    let Split {
        index,
        low,
        on_stack,
    } = split;
    let mut parts = Vec::new();
    let mut counter = 0u32;
    // Tarjan's stack of nodes (directed) or Hopcroft and Tarjan's stack of edges (undirected).
    let mut nodes_stack: Vec<usize> = Vec::new();
    let mut edges_stack: Vec<(usize, usize)> = Vec::new();
    for &root in nodes {
        if index[root] != NONE {
            continue;
        }
        index[root] = counter;
        low[root] = counter;
        counter += 1;
        if g.directed {
            nodes_stack.push(root);
            on_stack[root] = true;
        }
        let mut call: Vec<(usize, usize, usize)> = vec![(usize::MAX, root, 0)];
        while let Some(&(parent, v, pos)) = call.last() {
            let nbrs = g.out(v);
            if pos < nbrs.len() {
                if let Some(top) = call.last_mut() {
                    top.2 += 1;
                }
                let w = nbrs[pos] as usize;
                if !member[w] || w == v || (!g.directed && w == parent) {
                    continue;
                }
                if index[w] == NONE {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    if g.directed {
                        nodes_stack.push(w);
                        on_stack[w] = true;
                    } else {
                        edges_stack.push((v, w));
                    }
                    call.push((v, w, 0));
                } else if g.directed {
                    if on_stack[w] {
                        low[v] = low[v].min(index[w]);
                    }
                } else if index[w] < index[v] {
                    low[v] = low[v].min(index[w]);
                    edges_stack.push((v, w));
                }
                continue;
            }
            call.pop();
            if parent != usize::MAX {
                low[parent] = low[parent].min(low[v]);
            }
            if g.directed && low[v] == index[v] {
                let mut part = Vec::new();
                while let Some(w) = nodes_stack.pop() {
                    on_stack[w] = false;
                    part.push(w);
                    if w == v {
                        break;
                    }
                }
                if part.len() > 1 {
                    part.sort_unstable();
                    parts.push(part);
                }
            } else if !g.directed && parent != usize::MAX && low[v] >= index[parent] {
                let mut part = Vec::new();
                while let Some((a, b)) = edges_stack.pop() {
                    part.extend([a, b]);
                    if (a, b) == (parent, v) {
                        break;
                    }
                }
                // A block of one edge is a bridge.
                if part.len() > 2 {
                    part.sort_unstable();
                    part.dedup();
                    parts.push(part);
                }
            }
        }
    }
    for &v in nodes {
        index[v] = NONE;
    }
    parts
}

/// Every simple cycle as a node list starting at its smallest node, sorted: self-loops are
/// cycles of length 1, and in an undirected graph every other cycle has at least three nodes
/// and is reported once. The cycles are searched by smallest node `s` in ID order, each search
/// confined to the cyclic part of `s` (strongly connected component, or union of biconnected
/// blocks if undirected) in the graph without the smaller nodes, and parts are split again
/// after each search, so acyclic regions are never explored: Johnson's algorithm without a
/// bound (or with a `length_bound` of at least `n`), Gupta and Suzumura's bounded search (as
/// NetworkX) otherwise. At most `limit` cycles are collected. The number of cycles can grow
/// exponentially.
pub fn simple_cycles(
    snapshot: &Snapshot,
    length_bound: Option<usize>,
    limit: Option<usize>,
) -> Vec<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    let n = g.n();
    let limit = limit.unwrap_or(usize::MAX);
    let mut found = Large::new(Vec::new());
    if length_bound == Some(0) || limit == 0 {
        return Vec::new();
    }
    // A bound of at least n nodes bounds nothing.
    let bound = length_bound.filter(|&b| b < n);
    let keep = |cycle: Vec<usize>, found: &mut Vec<Vec<usize>>| -> bool {
        if !g.directed && cycle.len() == 2 {
            return found.len() < limit;
        }
        if !g.directed && cycle.len() > 2 && cycle[1] > cycle[cycle.len() - 1] {
            return found.len() < limit;
        }
        found.push(cycle);
        found.len() < limit
    };
    let mut split = Split {
        index: vec![NONE; n],
        low: vec![0; n],
        on_stack: vec![false; n],
    };
    let all: Vec<usize> = (0..n).collect();
    let mut member = vec![true; n];
    // Cyclic parts of the graph without the nodes searched so far, by smallest node.
    let mut pending: BinaryHeap<Reverse<(usize, Vec<usize>)>> =
        cyclic_parts(&g, &all, &member, &mut split)
            .into_iter()
            .map(|part| Reverse((part[0], part)))
            .collect();
    member.fill(false);
    let mut loops = (0..n).filter(|&v| g.has_self_loop(v)).peekable();
    let mut blocked = vec![false; n];
    let mut bset: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut lock = vec![0usize; n];
    let mut on_path = vec![false; n];
    'search: loop {
        let s = pending.peek().map_or(n, |Reverse((s, _))| *s);
        while let Some(v) = loops.next_if(|&v| v <= s) {
            if !keep(vec![v], &mut found) {
                break 'search;
            }
        }
        let mut region: Vec<usize> = Vec::new();
        while pending.peek().is_some_and(|Reverse((t, _))| *t == s) {
            if let Some(Reverse((_, part))) = pending.pop() {
                region.extend(part);
            }
        }
        if region.is_empty() {
            break;
        }
        region.sort_unstable();
        region.dedup();
        for &x in &region {
            member[x] = true;
        }
        let more = match bound {
            None => johnson(&g, s, &member, &mut blocked, &mut bset, &mut |c| {
                keep(c, &mut found)
            }),
            Some(b) => {
                let scratch = (&mut lock[..], &mut bset[..], &mut on_path[..]);
                bounded(&g, s, b, &region, &member, scratch, &mut |c| {
                    keep(c, &mut found)
                })
            }
        };
        if !more {
            break;
        }
        for &x in &region {
            blocked[x] = false;
            on_path[x] = false;
            bset[x].clear();
        }
        // The region is sorted, so `s` comes first.
        member[s] = false;
        for part in cyclic_parts(&g, &region[1..], &member, &mut split) {
            pending.push(Reverse((part[0], part)));
        }
        for &x in &region {
            member[x] = false;
        }
    }
    let mut cycles: Vec<Vec<usize>> = found
        .into_inner()
        .into_iter()
        .map(|c| canonical(c, g.directed))
        .collect();
    cycles.sort_unstable();
    cycles.dedup();
    cycles.into_iter().map(|c| to_ids(&g, c)).collect()
}
/// Johnson's search for the cycles through `s` within the `member` nodes, reporting each to
/// `emit` (which returns whether to go on); returns `false` once `emit` asked to stop.
fn johnson(
    g: &Frozen,
    s: usize,
    member: &[bool],
    blocked: &mut [bool],
    bset: &mut [Vec<usize>],
    emit: &mut dyn FnMut(Vec<usize>) -> bool,
) -> bool {
    let mut path = vec![s];
    let mut stack: Vec<(usize, usize, bool)> = vec![(s, 0, false)];
    blocked[s] = true;
    while let Some(&(v, pos, closed)) = stack.last() {
        let nbrs = g.out(v);
        if pos < nbrs.len() {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let w = nbrs[pos] as usize;
            if !member[w] || w == v {
                continue;
            }
            if w == s {
                if !emit(path.clone()) {
                    return false;
                }
                if let Some(top) = stack.last_mut() {
                    top.2 = true;
                }
            } else if !blocked[w] {
                blocked[w] = true;
                path.push(w);
                stack.push((w, 0, false));
            }
            continue;
        }
        stack.pop();
        path.pop();
        if closed {
            // Unblock v and, recursively, the nodes waiting on it.
            let mut todo = vec![v];
            while let Some(x) = todo.pop() {
                if blocked[x] {
                    blocked[x] = false;
                    todo.extend(std::mem::take(&mut bset[x]));
                }
            }
        } else {
            for &w in nbrs {
                let w = w as usize;
                if member[w] && !bset[w].contains(&v) {
                    bset[w].push(v);
                }
            }
        }
        if let Some(top) = stack.last_mut() {
            top.2 |= closed;
        }
    }
    true
}

/// Gupta and Suzumura's search for the cycles of at most `bound` nodes through `s` within the
/// `member` nodes (as NetworkX's `_bounded_cycle_search`): a path may enter `w` only while it
/// has fewer than `lock[w]` nodes, and locks are relaxed when a node turns out to reach `s` in
/// few enough steps, so no path is extended that cannot close in time. Reports to `emit` as
/// [`johnson`] does. The scratch arrays (locks, waiting lists, path flags) are indexed by node;
/// the waiting lists and path flags start empty for the region and are left for the caller to
/// clear.
fn bounded(
    g: &Frozen,
    s: usize,
    bound: usize,
    region: &[usize],
    member: &[bool],
    (lock, bset, on_path): (&mut [usize], &mut [Vec<usize>], &mut [bool]),
    emit: &mut dyn FnMut(Vec<usize>) -> bool,
) -> bool {
    for &x in region {
        lock[x] = bound;
    }
    lock[s] = 0;
    let mut path = vec![s];
    on_path[s] = true;
    let mut stack: Vec<(usize, usize)> = vec![(s, 0)];
    let mut blen: Vec<usize> = vec![bound];
    while let Some(&(v, pos)) = stack.last() {
        let nbrs = g.out(v);
        if pos < nbrs.len() {
            if let Some(top) = stack.last_mut() {
                top.1 += 1;
            }
            let w = nbrs[pos] as usize;
            if !member[w] || w == v {
                continue;
            }
            if w == s {
                if !emit(path.clone()) {
                    return false;
                }
                if let Some(last) = blen.last_mut() {
                    *last = 1;
                }
            } else if path.len() < lock[w] {
                path.push(w);
                on_path[w] = true;
                blen.push(bound);
                lock[w] = path.len();
                stack.push((w, 0));
            }
            continue;
        }
        stack.pop();
        path.pop();
        on_path[v] = false;
        let bl = blen.pop().unwrap_or(bound);
        if let Some(last) = blen.last_mut() {
            *last = (*last).min(bl);
        }
        if bl < bound {
            let mut relax = vec![(bl, v)];
            while let Some((bl, u)) = relax.pop() {
                if lock[u] < bound - bl + 1 {
                    lock[u] = bound - bl + 1;
                    relax.extend(
                        bset[u]
                            .iter()
                            .filter(|&&w| !on_path[w])
                            .map(|&w| (bl + 1, w)),
                    );
                }
            }
        } else {
            for &w in nbrs {
                let w = w as usize;
                if member[w] && !bset[w].contains(&v) {
                    bset[w].push(v);
                }
            }
        }
    }
    true
}

/// A cycle basis of an undirected graph (Paton's algorithm, as in NetworkX): every cycle is
/// a sum of basis cycles over GF(2). Each component is explored from `root` if given and in it,
/// otherwise from its largest node; self-loops are basis cycles of length 1.
pub fn cycle_basis(snapshot: &Snapshot, root: Option<&str>) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let mut root = root.map(|r| g.index(r)).transpose()?;
    let mut done = vec![false; n];
    let mut cycles = Large::new(Vec::new());
    let mut remaining = n;
    let mut used: Large<Vec<Option<Vec<usize>>>> = Large::new(vec![None; n]);
    let mut pred = vec![usize::MAX; n];
    while remaining > 0 {
        let r = match root.take() {
            Some(r) if !done[r] => r,
            _ => match (0..n).rev().find(|&v| !done[v]) {
                Some(r) => r,
                None => break,
            },
        };
        let mut stack = vec![r];
        pred[r] = r;
        used[r] = Some(Vec::new());
        let mut members = vec![r];
        while let Some(z) = stack.pop() {
            for &nbr in g.out(z) {
                let nbr = nbr as usize;
                if used[nbr].is_none() {
                    pred[nbr] = z;
                    stack.push(nbr);
                    used[nbr] = Some(vec![z]);
                    members.push(nbr);
                } else if nbr == z {
                    cycles.push(vec![z]);
                } else if !used[z].as_ref().is_some_and(|u| u.contains(&nbr)) {
                    let pn = used[nbr].clone().unwrap_or_default();
                    let mut cycle = vec![nbr, z];
                    let mut p = pred[z];
                    while !pn.contains(&p) {
                        g.tick_by(1 + pn.len() / 64);
                        cycle.push(p);
                        p = pred[p];
                    }
                    cycle.push(p);
                    cycles.push(cycle);
                    if let Some(u) = used[nbr].as_mut() {
                        u.push(z);
                    }
                }
            }
        }
        for v in members {
            if !done[v] {
                done[v] = true;
                remaining -= 1;
            }
        }
    }
    let cycles = cycles.into_inner().into_iter();
    Ok(cycles.map(|c| to_ids(&g, c)).collect())
}

/// Edge index of every adjacency entry of an undirected graph and the logical edge list.
fn edge_ids(g: &Frozen) -> (Vec<usize>, Vec<(usize, usize, u64)>) {
    let edges = g.edge_list();
    let mut id = vec![usize::MAX; g.entries()];
    for (k, &(u, v, _)) in edges.iter().enumerate() {
        for (a, b) in [(u, v), (v, u)] {
            if let Ok(i) = g.out(a).binary_search(&(b as u32)) {
                id[g.out_start(a) + i] = k;
            }
        }
    }
    (id, edges)
}

#[cfg(test)]
thread_local! {
    static PARITY_WORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn short_cycles_probe_only_their_own_edges() {
    for n in [24, 32] {
        let graph = super::generators::complete_graph(n, false).unwrap();
        PARITY_WORDS.set(0);
        let basis = minimum_cycle_basis(&graph, false).unwrap();
        let rank = (n - 1) * (n - 2) / 2;
        assert_eq!(basis.len(), rank);
        assert!(basis.iter().all(|cycle| cycle.len() == 3));
        assert_eq!(PARITY_WORDS.get(), 3 * rank * (rank - 1) / 2);
    }
}

/// A minimum-weight cycle basis of an undirected graph (de Pina's algorithm, as in NetworkX):
/// `m - n + c` cycles of least total weight (hops when unweighted) that form a basis. Cycles
/// start at their smallest node; the basis is sorted by cycle length, then nodes.
pub fn minimum_cycle_basis(snapshot: &Snapshot, weighted: bool) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let (entry_edge, edges) = edge_ids(&g);
    let m = edges.len();
    let words = m.div_ceil(64);
    // Spanning forest (BFS) to find the chords.
    let mut in_tree = vec![false; m];
    let mut seen = vec![false; n];
    for s in 0..n {
        if seen[s] {
            continue;
        }
        seen[s] = true;
        let mut queue = vec![s];
        let mut head = 0;
        while head < queue.len() {
            let x = queue[head];
            head += 1;
            for (i, &y) in g.out(x).iter().enumerate() {
                let y = y as usize;
                if !seen[y] {
                    seen[y] = true;
                    in_tree[entry_edge[g.out_start(x) + i]] = true;
                    queue.push(y);
                }
            }
        }
    }
    let chords: Vec<usize> = (0..m).filter(|&e| !in_tree[e]).collect();
    check_dense(chords.len(), words, size_of::<u64>())?;
    let witnesses = chords.iter().map(|&e| {
        g.tick_by(1 + words / 32);
        let mut v = vec![0u64; words];
        v[e / 64] |= 1 << (e % 64);
        v
    });
    let mut orth: Large<Vec<Vec<u64>>> = Large::new(cancel::collect(witnesses));
    let bit = |v: &[u64], e: usize| v[e / 64] >> (e % 64) & 1 == 1;
    let wt = |e: usize| if weighted { u128::from(edges[e].2) } else { 1 };
    let mut basis: Vec<(u128, Vec<usize>)> = Vec::new();
    while let Some(base) = orth.pop() {
        // Shortest path from x to its lifted copy x' in the graph where edges of `base`
        // switch layers: the cheapest cycle with odd intersection with `base`.
        let lifted = |x: usize, layer: usize| x + layer * n;
        let mut best: Option<(u128, usize)> = None;
        let mut best_pred: Vec<(usize, usize)> = Vec::new();
        g.tick_by(1 + m / 64);
        // The cheapest such cycle contains an edge of `base`, hence one of its endpoints.
        let mut starts: Vec<usize> = (0..m)
            .filter(|&e| bit(&base, e))
            .flat_map(|e| [edges[e].0, edges[e].1])
            .collect();
        starts.sort_unstable();
        starts.dedup();
        for x in starts {
            g.tick_by(1 + n / 16);
            let mut dist = vec![u128::MAX; 2 * n];
            let mut pred = vec![(usize::MAX, usize::MAX); 2 * n];
            let mut heap = std::collections::BinaryHeap::new();
            dist[lifted(x, 0)] = 0;
            heap.push(std::cmp::Reverse((0u128, lifted(x, 0))));
            let target = lifted(x, 1);
            while let Some(std::cmp::Reverse((d, node))) = heap.pop() {
                if d > dist[node] {
                    continue;
                }
                if node == target {
                    break;
                }
                let (v, layer) = (node % n, node / n);
                for (i, &u) in g.out(v).iter().enumerate() {
                    let e = entry_edge[g.out_start(v) + i];
                    let next_layer = if bit(&base, e) { 1 - layer } else { layer };
                    let to = lifted(u as usize, next_layer);
                    let nd = d + wt(e);
                    if nd < dist[to] {
                        dist[to] = nd;
                        pred[to] = (node, e);
                        heap.push(std::cmp::Reverse((nd, to)));
                    }
                }
            }
            if dist[target] != u128::MAX && best.is_none_or(|(b, _)| dist[target] < b) {
                best = Some((dist[target], x));
                best_pred = pred;
            }
        }
        let Some((_, x)) = best else { break };
        // Edges of the lifted path; edges used twice cancel.
        let mut count = vec![0u8; m];
        let mut node = x + n;
        while node != x {
            let (prev, e) = best_pred[node];
            count[e] ^= 1;
            node = prev;
        }
        let cycle_edges: Vec<usize> = (0..m).filter(|&e| count[e] == 1).collect();
        let cost: u128 = cycle_edges.iter().map(|&e| wt(e)).sum();
        basis.push((cost, cycle_order(&edges, &cycle_edges)));
        for o in orth.iter_mut() {
            g.tick_by(1 + cycle_edges.len() / 32);
            #[cfg(test)]
            PARITY_WORDS.set(PARITY_WORDS.get() + cycle_edges.len());
            let odd = cycle_edges
                .iter()
                .fold(false, |parity, &e| parity ^ bit(o, e));
            if odd {
                g.tick_by(1 + words / 32);
                for (a, b) in o.iter_mut().zip(&base) {
                    *a ^= b;
                }
            }
        }
    }
    let mut cycles: Vec<Vec<usize>> = basis
        .into_iter()
        .map(|(_, c)| canonical(c, false))
        .collect();
    cycles.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    Ok(cycles.into_iter().map(|c| to_ids(&g, c)).collect())
}

/// Nodes of a cycle given as a set of edges forming one cycle, in traversal order.
fn cycle_order(edges: &[(usize, usize, u64)], ids: &[usize]) -> Vec<usize> {
    if ids.len() == 1 {
        return vec![edges[ids[0]].0];
    }
    let mut remaining: Vec<(usize, usize)> =
        ids.iter().map(|&e| (edges[e].0, edges[e].1)).collect();
    let (start, mut cur) = remaining.swap_remove(0);
    let mut out = vec![start];
    while cur != start {
        poll_by(1 + remaining.len() / 64);
        out.push(cur);
        let Some(i) = remaining.iter().position(|&(a, b)| a == cur || b == cur) else {
            break;
        };
        let (a, b) = remaining.swap_remove(i);
        cur = if a == cur { b } else { a };
    }
    out
}

/// Length of a shortest cycle of an undirected graph (1 with a self-loop), `None` if acyclic.
pub fn girth(snapshot: &Snapshot) -> Result<Option<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    if (0..n).any(|v| g.has_self_loop(v)) {
        return Ok(Some(1));
    }
    let mut best = usize::MAX;
    let mut dist = vec![usize::MAX; n];
    let mut parent = vec![usize::MAX; n];
    let mut queue = Vec::with_capacity(n);
    for s in 0..n {
        queue.clear();
        queue.push(s);
        dist[s] = 0;
        parent[s] = usize::MAX;
        let mut head = 0;
        'bfs: while head < queue.len() {
            let x = queue[head];
            head += 1;
            if 2 * dist[x] + 1 >= best {
                break;
            }
            for &y in g.out(x) {
                let y = y as usize;
                if dist[y] == usize::MAX {
                    dist[y] = dist[x] + 1;
                    parent[y] = x;
                    queue.push(y);
                } else if parent[x] != y {
                    best = best.min(dist[x] + dist[y] + 1);
                    if best == 3 {
                        break 'bfs;
                    }
                }
            }
        }
        for &v in &queue {
            dist[v] = usize::MAX;
        }
    }
    Ok((best != usize::MAX).then_some(best))
}

// ---------------------------------------------------------------------------------------------
// Eulerian circuits and paths

fn connected_all(g: &Frozen) -> bool {
    super::components::weak_components(g).len() == 1
}

fn strongly_connected_all(g: &Frozen) -> bool {
    super::components::tarjan(g).len() == 1
}

/// Whether the graph has an Eulerian circuit: every node balanced (even degree, or in-degree
/// equal to out-degree) and the whole graph (strongly) connected. `InvalidArgument` without
/// nodes.
pub fn is_eulerian(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "Eulerian circuits")?;
    Ok(eulerian(&g))
}

fn eulerian(g: &Frozen) -> bool {
    if g.directed {
        (0..g.n()).all(|v| g.inc(v).len() == g.out(v).len()) && strongly_connected_all(g)
    } else {
        (0..g.n()).all(|v| g.degree(v).is_multiple_of(2)) && connected_all(g)
    }
}

/// The start node of an Eulerian path, `None` if the graph has none (`source` must be a valid
/// start if given).
fn path_start(g: &Frozen, source: Option<usize>) -> Option<usize> {
    if eulerian(g) {
        return Some(source.unwrap_or(0));
    }
    if g.directed {
        let (mut start, mut ends) = (None, 0);
        for v in 0..g.n() {
            let (i, o) = (g.inc(v).len() as i64, g.out(v).len() as i64);
            match o - i {
                0 => {}
                1 if start.is_none() => start = Some(v),
                -1 if ends == 0 => ends += 1,
                _ => return None,
            }
        }
        let start = start?;
        if source.is_some_and(|s| s != start) || !connected_all(g) {
            return None;
        }
        Some(start)
    } else {
        let odd: Vec<usize> = (0..g.n()).filter(|&v| g.degree(v) % 2 == 1).collect();
        if odd.len() != 2 || !connected_all(g) {
            return None;
        }
        match source {
            Some(s) if odd.contains(&s) => Some(s),
            Some(_) => None,
            None => Some(odd[0]),
        }
    }
}

/// Whether the graph has an Eulerian path (starting at `source` if given). `InvalidArgument`
/// without nodes.
pub fn has_eulerian_path(snapshot: &Snapshot, source: Option<&str>) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "Eulerian paths")?;
    let s = source.map(|s| g.index(s)).transpose()?;
    Ok(path_start(&g, s).is_some())
}

/// Whether the graph has an Eulerian path but no Eulerian circuit.
pub fn is_semieulerian(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "Eulerian paths")?;
    Ok(!eulerian(&g) && path_start(&g, None).is_some())
}

/// Hierholzer's algorithm from `start`, always taking the smallest unused edge.
fn hierholzer(g: &Frozen, start: usize) -> Vec<Edge> {
    let (entry_edge, edges) = if g.directed {
        ((0..g.entries()).collect(), Vec::new())
    } else {
        edge_ids(g)
    };
    let mut used = vec![false; if g.directed { g.entries() } else { edges.len() }];
    let mut next = vec![0usize; g.n()];
    let mut stack = vec![start];
    let mut walk = Vec::new();
    while let Some(&v) = stack.last() {
        let nbrs = g.out(v);
        let mut advanced = false;
        while next[v] < nbrs.len() {
            let i = next[v];
            next[v] += 1;
            let e = entry_edge[g.out_start(v) + i];
            if !used[e] {
                used[e] = true;
                stack.push(nbrs[i] as usize);
                advanced = true;
                break;
            }
        }
        if !advanced {
            walk.push(v);
            stack.pop();
        }
    }
    walk.reverse();
    walk.windows(2).map(|w| (g.id(w[0]), g.id(w[1]))).collect()
}

/// An Eulerian circuit from `source` (default: the smallest node) as edges in traversal
/// order, always continuing along the smallest unused edge. `InvalidArgument` if the graph is
/// not Eulerian.
pub fn eulerian_circuit(snapshot: &Snapshot, source: Option<&str>) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_nodes(&g, "Eulerian circuits")?;
    let s = source.map(|s| g.index(s)).transpose()?.unwrap_or(0);
    if !eulerian(&g) {
        return Err(Error::InvalidArgument("the graph is not Eulerian".into()));
    }
    Ok(hierholzer(&g, s))
}

/// An Eulerian path (from `source` if given and possible), as edges in traversal order.
/// `InvalidArgument` if there is none.
pub fn eulerian_path(snapshot: &Snapshot, source: Option<&str>) -> Result<Vec<Edge>> {
    let g = snapshot.frozen();
    require_nodes(&g, "Eulerian paths")?;
    let s = source.map(|s| g.index(s)).transpose()?;
    let start = path_start(&g, s)
        .ok_or_else(|| Error::InvalidArgument("the graph has no Eulerian path".into()))?;
    Ok(hierholzer(&g, start))
}

// ---------------------------------------------------------------------------------------------
// Simple paths

/// Every simple path from `source` to any of `targets` with at most `cutoff` edges (default
/// `n - 1`), in depth-first order with neighbors in ID order (NetworkX's order). A path to a
/// target continues past it only while other targets remain; `[source]` is reported when
/// `source` is a target. The number of paths can grow exponentially; `LimitExceeded` when there is
/// no memory for the next one.
///
/// A path continues through a neighbor only if a target off the path stays within the remaining
/// edges without revisiting the path (checked by reusable backward searches), so every partial
/// path leads to an output and each node of an output path costs `O(n + m)` at most.
pub fn all_simple_paths(
    snapshot: &Snapshot,
    source: &str,
    targets: &[&str],
    cutoff: Option<usize>,
) -> Result<Vec<Path>> {
    all_simple_paths_with_limit(snapshot, source, targets, cutoff, None)
}

/// Like [`all_simple_paths`], stopping after the first `limit` paths (`None` for all).
pub fn all_simple_paths_with_limit(
    snapshot: &Snapshot,
    source: &str,
    targets: &[&str],
    cutoff: Option<usize>,
    limit: Option<usize>,
) -> Result<Vec<Path>> {
    let g = snapshot.frozen();
    let n = g.n();
    let s = g.index(source)?;
    let mut is_target = vec![false; n];
    let mut target_list = Vec::new();
    for t in g.indexes(targets)? {
        if !is_target[t] {
            is_target[t] = true;
            target_list.push(t);
        }
    }
    let cutoff = cutoff.unwrap_or(n.saturating_sub(1));
    let limit = limit.unwrap_or(usize::MAX);
    if target_list.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut out = Lists::new("simple paths");
    if is_target[s] {
        out.push(vec![g.id(s)])?;
    }
    let mut visited_targets = usize::from(is_target[s]);
    if out.lists.len() == limit || cutoff == 0 || visited_targets == target_list.len() {
        return Ok(out.lists.into_inner());
    }
    let mut on_path = vec![false; n];
    let mut path = vec![s];
    on_path[s] = true;
    let mut pruner = Pruner::new(n);
    pruner.push(s);
    // Each frame is (start of its moves in `moves`, next move); the top frame's moves end
    // `moves`. A move is a neighbor off the path that is a target or leads to one, with whether
    // the path continues through it.
    let mut moves: Vec<(u32, bool)> = Vec::new();
    let left = target_list.len() - visited_targets;
    pruner.moves(
        &g,
        &path,
        &on_path,
        &is_target,
        &target_list,
        left,
        cutoff,
        &mut moves,
    );
    let mut frames: Vec<(usize, usize)> = vec![(0, 0)];
    while let Some(&mut (start, ref mut pos)) = frames.last_mut() {
        if *pos == moves.len() {
            moves.truncate(start);
            frames.pop();
            if let Some(x) = path.pop() {
                on_path[x] = false;
                visited_targets -= usize::from(is_target[x]);
                pruner.pop();
            }
            continue;
        }
        let (u, deeper) = moves[*pos];
        *pos += 1;
        let u = u as usize;
        if is_target[u] {
            let mut p = to_ids(&g, path.iter().copied());
            p.push(g.id(u));
            out.push(p)?;
            if out.lists.len() == limit {
                break;
            }
        }
        if deeper {
            on_path[u] = true;
            visited_targets += usize::from(is_target[u]);
            path.push(u);
            pruner.push(u);
            let start = moves.len();
            let left = target_list.len() - visited_targets;
            pruner.moves(
                &g,
                &path,
                &on_path,
                &is_target,
                &target_list,
                left,
                cutoff,
                &mut moves,
            );
            frames.push((start, start));
        }
    }
    Ok(out.lists.into_inner())
}

/// The reachability checks of [`all_simple_paths`], with marks stamped per search.
///
/// A breadth-first search backwards from the targets off the path gives every node it reaches a
/// witness: a path of `depth` edges to a target through nodes of smaller depth, all off the
/// path when it ran (`blocked` marks that path). The search is kept while the path changes: a
/// witness still avoids the current path if no node added to the path since, other than in
/// `blocked`, has a smaller depth (`trust` holds, per path node, the smallest depth of such a
/// node up to it). A new search runs only when a neighbor has no such witness, so a long run of
/// steps takes one search, not one per step.
struct Pruner {
    stamp: usize,
    /// Stamp of the kept backward search (0: none).
    search: usize,
    /// Reached by the kept search, at `depth`.
    back: Vec<usize>,
    depth: Vec<usize>,
    /// On the path when the kept search ran.
    blocked: Vec<usize>,
    trust: Vec<usize>,
    /// Neighbors a new backward search must settle.
    want: Vec<usize>,
    /// Reached by a forward search from a target neighbor, at `fdepth`.
    fwd: Vec<usize>,
    fdepth: Vec<usize>,
    queue: Vec<usize>,
}

impl Pruner {
    fn new(n: usize) -> Self {
        Self {
            stamp: 0,
            search: 0,
            back: vec![0; n],
            depth: vec![0; n],
            blocked: vec![0; n],
            trust: Vec::new(),
            want: vec![0; n],
            fwd: vec![0; n],
            fdepth: vec![0; n],
            queue: Vec::new(),
        }
    }

    /// Records that `y` joined the path.
    fn push(&mut self, y: usize) {
        let added =
            if self.search != 0 && self.back[y] == self.search && self.blocked[y] != self.search {
                self.depth[y]
            } else {
                usize::MAX
            };
        let trust = self.trust.last().map_or(added, |&t| t.min(added));
        self.trust.push(trust);
    }

    /// Records that the last node left the path.
    fn pop(&mut self) {
        self.trust.pop();
    }

    /// Whether the kept search witnesses a target within `budget` edges of `u` off the path.
    fn witnessed(&self, u: usize, budget: usize) -> bool {
        self.search != 0
            && self.back[u] == self.search
            && self.depth[u] <= budget
            && self.depth[u] <= self.trust[self.trust.len() - 1]
    }

    /// Appends the moves from the end of `path`, in neighbor order: every neighbor off the
    /// path that is a target (reported) or from which one of the `left` targets off the path
    /// is within the remaining `cutoff - |path|` edges avoiding the path (continued; a target
    /// neighbor continues if another target is). The kept search settles the non-target
    /// neighbors, after a new one if it does not witness all of them; each target neighbor
    /// takes a forward search, paid for by the path it reports.
    #[allow(clippy::too_many_arguments)]
    fn moves(
        &mut self,
        g: &Frozen,
        path: &[usize],
        on_path: &[bool],
        is_target: &[bool],
        targets: &[usize],
        left: usize,
        cutoff: usize,
        moves: &mut Vec<(u32, bool)>,
    ) {
        let budget = cutoff - path.len();
        let nbrs = g.out(path[path.len() - 1]);
        let stale = budget > 0
            && nbrs.iter().any(|&u| {
                let u = u as usize;
                !on_path[u] && !is_target[u] && !self.witnessed(u, budget)
            });
        if stale {
            self.research(g, path, on_path, is_target, targets, nbrs, budget);
        }
        for &u in nbrs {
            let ui = u as usize;
            if on_path[ui] {
                continue;
            }
            let deeper = budget > 0
                && if is_target[ui] {
                    left > 1 && self.reaches(g, ui, on_path, is_target, budget)
                } else {
                    self.witnessed(ui, budget)
                };
            if deeper || is_target[ui] {
                moves.push((u, deeper));
            }
        }
    }

    /// A new backward search from the targets off the path, avoiding the path, up to `budget`
    /// edges, stopped once every non-target neighbor in `nbrs` off the path is reached.
    #[allow(clippy::too_many_arguments)]
    fn research(
        &mut self,
        g: &Frozen,
        path: &[usize],
        on_path: &[bool],
        is_target: &[bool],
        targets: &[usize],
        nbrs: &[u32],
        budget: usize,
    ) {
        self.stamp += 1;
        let id = self.stamp;
        self.search = id;
        for &x in path {
            self.blocked[x] = id;
        }
        self.trust.fill(usize::MAX);
        let mut pending = 0;
        for &u in nbrs {
            let u = u as usize;
            if !on_path[u] && !is_target[u] && self.want[u] != id {
                self.want[u] = id;
                pending += 1;
            }
        }
        self.queue.clear();
        for &t in targets {
            if !on_path[t] {
                self.back[t] = id;
                self.depth[t] = 0;
                self.queue.push(t);
            }
        }
        let mut head = 0;
        while head < self.queue.len() && pending > 0 {
            let x = self.queue[head];
            head += 1;
            let d = self.depth[x] + 1;
            if d > budget {
                break;
            }
            for &y in g.inc(x) {
                let y = y as usize;
                if !on_path[y] && self.back[y] != id {
                    self.back[y] = id;
                    self.depth[y] = d;
                    self.queue.push(y);
                    pending -= usize::from(self.want[y] == id);
                }
            }
        }
    }

    /// Whether a target other than `u` is within `budget` edges of `u` avoiding the path.
    fn reaches(
        &mut self,
        g: &Frozen,
        u: usize,
        on_path: &[bool],
        is_target: &[bool],
        budget: usize,
    ) -> bool {
        self.stamp += 1;
        let stamp = self.stamp;
        self.fwd[u] = stamp;
        self.fdepth[u] = 0;
        self.queue.clear();
        self.queue.push(u);
        let mut head = 0;
        while head < self.queue.len() {
            let x = self.queue[head];
            head += 1;
            let d = self.fdepth[x] + 1;
            if d > budget {
                break;
            }
            for &y in g.out(x) {
                let y = y as usize;
                if on_path[y] || self.fwd[y] == stamp {
                    continue;
                }
                if is_target[y] {
                    return true;
                }
                self.fwd[y] = stamp;
                self.fdepth[y] = d;
                self.queue.push(y);
            }
        }
        false
    }
}

/// Whether `nodes` is a simple path: nonempty, existing, distinct nodes with consecutive nodes
/// adjacent (a single existing node is a path).
pub fn is_simple_path(snapshot: &Snapshot, nodes: &[&str]) -> bool {
    let g = snapshot.frozen();
    let Some(idx) = nodes
        .iter()
        .map(|id| g.find(id))
        .collect::<Option<Vec<usize>>>()
    else {
        return false;
    };
    if idx.is_empty() {
        return false;
    }
    let mut sorted = idx.clone();
    sorted.sort_unstable();
    sorted.dedup();
    sorted.len() == idx.len() && idx.windows(2).all(|w| g.has_edge(w[0], w[1]))
}
