//! Cliques: maximal clique enumeration (Bron–Kerbosch with Tomita pivoting over a degeneracy
//! order, Eppstein–Löffler–Strash) and exact maximum cliques by branch and bound with greedy
//! coloring bounds over bitsets (Tomita–Seki). Undirected graphs; self-loops are ignored.

use std::sync::Arc;

use super::frozen::Frozen;
use super::{NodeMap, require_undirected, to_groups, to_ids, to_map};
use crate::error::Result;
use crate::graph::Snapshot;

pub(crate) fn simple_adj(g: &Frozen) -> Vec<Vec<usize>> {
    (0..g.n())
        .map(|v| {
            g.out(v)
                .iter()
                .map(|&u| u as usize)
                .filter(|&u| u != v)
                .collect()
        })
        .collect()
}

/// Degeneracy ordering (repeatedly remove a node of minimum remaining degree; ties by index).
pub(crate) fn degeneracy_order(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    let mut deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let maxd = deg.iter().copied().max().unwrap_or(0);
    let mut buckets: Vec<std::collections::BTreeSet<usize>> = vec![Default::default(); maxd + 1];
    for v in 0..n {
        buckets[deg[v]].insert(v);
    }
    let mut removed = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let mut d: usize = 0;
    for _ in 0..n {
        d = d.saturating_sub(1);
        while buckets[d].is_empty() {
            d += 1;
        }
        let Some(v) = buckets[d].pop_first() else {
            break;
        };
        removed[v] = true;
        order.push(v);
        for &u in &adj[v] {
            if !removed[u] {
                buckets[deg[u]].remove(&u);
                deg[u] -= 1;
                buckets[deg[u]].insert(u);
            }
        }
    }
    order
}

/// Whether intersecting sorted slices of these lengths should binary-search the shorter one in
/// the longer one instead of merging them.
fn search_smaller(short: usize, long: usize) -> bool {
    short.saturating_mul(16) < long
}

/// Sorted intersection of two sorted slices.
fn intersect(a: &[usize], b: &[usize]) -> Vec<usize> {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if search_smaller(short.len(), long.len()) {
        return short
            .iter()
            .copied()
            .filter(|x| long.binary_search(x).is_ok())
            .collect();
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// Size of the intersection of two sorted slices.
fn intersection_size(a: &[usize], b: &[usize]) -> usize {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if search_smaller(short.len(), long.len()) {
        return short
            .iter()
            .filter(|x| long.binary_search(x).is_ok())
            .count();
    }
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                count += 1;
                i += 1;
                j += 1;
            }
        }
    }
    count
}

/// Bron–Kerbosch with Tomita pivoting; `r` the current clique, `p` candidates, `x` excluded
/// (sorted lists).
fn bron_kerbosch(
    adj: &[Vec<usize>],
    r: &mut Vec<usize>,
    p: Vec<usize>,
    mut x: Vec<usize>,
    out: &mut Vec<Vec<usize>>,
) {
    if p.is_empty() {
        if x.is_empty() {
            out.push(r.clone());
        }
        return;
    }
    // Pivot maximizing |P ∩ N(u)| over P ∪ X.
    let pivot = p
        .iter()
        .chain(&x)
        .copied()
        .max_by_key(|&u| (intersection_size(&p, &adj[u]), std::cmp::Reverse(u)))
        .unwrap_or(p[0]);
    let candidates: Vec<usize> = p
        .iter()
        .copied()
        .filter(|v| adj[pivot].binary_search(v).is_err())
        .collect();
    let mut p = p;
    for v in candidates {
        r.push(v);
        bron_kerbosch(adj, r, intersect(&p, &adj[v]), intersect(&x, &adj[v]), out);
        r.pop();
        if let Ok(i) = p.binary_search(&v) {
            p.remove(i);
        }
        let i = x.binary_search(&v).unwrap_or_else(|i| i);
        x.insert(i, v);
    }
}

fn maximal_cliques(g: &Frozen) -> Vec<Vec<usize>> {
    maximal_cliques_of(&simple_adj(g))
}

/// Maximal cliques of a simple graph given as sorted adjacency lists.
pub(crate) fn maximal_cliques_of(adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let order = degeneracy_order(adj);
    let mut pos = vec![0usize; adj.len()];
    for (i, &v) in order.iter().enumerate() {
        pos[v] = i;
    }
    let mut out = Vec::new();
    for &v in &order {
        let p: Vec<usize> = adj[v]
            .iter()
            .copied()
            .filter(|&u| pos[u] > pos[v])
            .collect();
        let x: Vec<usize> = adj[v]
            .iter()
            .copied()
            .filter(|&u| pos[u] < pos[v])
            .collect();
        bron_kerbosch(adj, &mut vec![v], p, x, &mut out);
    }
    out
}

/// Every maximal clique of an undirected graph, each sorted, sorted by members. Isolated nodes
/// are cliques of size 1. The number of maximal cliques can grow exponentially.
pub fn find_cliques(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(to_groups(&g, maximal_cliques(&g)))
}

/// Size of the largest maximal clique containing each node (1 for isolated nodes).
pub fn node_clique_number(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut best = vec![0usize; g.n()];
    for c in maximal_cliques(&g) {
        for &v in &c {
            best[v] = best[v].max(c.len());
        }
    }
    Ok(to_map(&g, best.into_iter().enumerate()))
}

/// Bitset rows of the adjacency of an undirected simple graph.
pub(crate) struct Bits {
    pub(crate) words: usize,
    pub(crate) rows: Vec<u64>,
}

impl Bits {
    pub(crate) fn from_adj(adj: &[Vec<usize>]) -> Self {
        let n = adj.len();
        let words = n.div_ceil(64).max(1);
        let mut rows = vec![0u64; n * words];
        for (v, list) in adj.iter().enumerate() {
            for &u in list {
                rows[v * words + u / 64] |= 1 << (u % 64);
            }
        }
        Bits { words, rows }
    }

    pub(crate) fn row(&self, v: usize) -> &[u64] {
        &self.rows[v * self.words..(v + 1) * self.words]
    }
}

fn first_one(set: &[u64]) -> Option<usize> {
    set.iter()
        .enumerate()
        .find(|&(_, &w)| w != 0)
        .map(|(i, &w)| i * 64 + w.trailing_zeros() as usize)
}

/// Maximum clique by branch and bound with greedy coloring bounds (Tomita–Seki MCQ).
pub(crate) fn max_clique_of(adj: &[Vec<usize>]) -> Vec<usize> {
    let n = adj.len();
    if n == 0 {
        return Vec::new();
    }
    let bits = Bits::from_adj(adj);
    let words = bits.words;
    // Initial order: by decreasing degree (ties by index) helps the coloring bound.
    let mut best: Vec<usize> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut all = vec![0u64; words];
    for v in 0..n {
        all[v / 64] |= 1 << (v % 64);
    }
    // Explicit stack of (candidate set, order with colors, next position).
    struct Frame {
        order: Vec<(usize, usize)>,
        pos: usize,
        set: Vec<u64>,
    }
    let color = |set: &[u64]| -> Vec<(usize, usize)> {
        // Greedy coloring of the candidate set; returns (vertex, color) by ascending color.
        let mut remaining = set.to_vec();
        let mut out = Vec::new();
        let mut k = 0;
        while remaining.iter().any(|&w| w != 0) {
            k += 1;
            let mut q = remaining.clone();
            while let Some(v) = first_one(&q) {
                q[v / 64] &= !(1 << (v % 64));
                remaining[v / 64] &= !(1 << (v % 64));
                for (a, b) in q.iter_mut().zip(bits.row(v)) {
                    *a &= !b;
                }
                out.push((v, k));
            }
        }
        out
    };
    let mut stack = vec![Frame {
        order: color(&all),
        pos: 0,
        set: all,
    }];
    while let Some(frame) = stack.last_mut() {
        if frame.pos == frame.order.len() {
            stack.pop();
            current.pop();
            continue;
        }
        // Process candidates from the highest color down.
        let idx = frame.order.len() - 1 - frame.pos;
        frame.pos += 1;
        let (v, c) = frame.order[idx];
        if current.len() + c <= best.len() {
            // Every remaining candidate has color <= c: prune the whole frame.
            frame.pos = frame.order.len();
            continue;
        }
        let mut next = frame.set.clone();
        frame.set[v / 64] &= !(1 << (v % 64));
        for (a, b) in next.iter_mut().zip(bits.row(v)) {
            *a &= b;
        }
        current.push(v);
        if next.iter().all(|&w| w == 0) {
            if current.len() > best.len() {
                best = current.clone();
            }
            current.pop();
            continue;
        }
        let order = color(&next);
        stack.push(Frame {
            order,
            pos: 0,
            set: next,
        });
    }
    best.sort_unstable();
    best
}

/// One maximum clique of an undirected graph (exact branch and bound; exponential in the worst
/// case), sorted. Empty for a graph without nodes.
pub fn max_clique(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(to_ids(&g, max_clique_of(&simple_adj(&g))))
}

/// Size of the largest clique (the clique number).
pub fn clique_number(snapshot: &Snapshot) -> Result<usize> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(max_clique_of(&simple_adj(&g)).len())
}
