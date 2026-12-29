//! Cliques: maximal clique enumeration (Bron–Kerbosch with Tomita pivoting over a degeneracy
//! order, Eppstein–Löffler–Strash) and exact maximum cliques by branch and bound with greedy
//! coloring bounds over bitsets (Tomita–Seki). Undirected graphs; self-loops are ignored.

use std::sync::Arc;

use super::frozen::Frozen;
use super::{Lists, NodeMap, check_dense, require_undirected, to_ids, to_map};
use crate::cancel::{self, Ticker};
use crate::error::Result;
use crate::graph::Snapshot;

/// The neighbors of every node without itself, ascending.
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
    let ticker = Ticker::new();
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
        ticker.tick_by(1 + adj[v].len() / 4);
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
pub(super) fn intersect(a: &[usize], b: &[usize], ticker: &Ticker) -> Vec<usize> {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    ticker.tick_by(1 + short.len() / 16);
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
pub(super) fn intersection_size(a: &[usize], b: &[usize], ticker: &Ticker) -> usize {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    ticker.tick_by(1 + short.len() / 16);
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

/// Whether two sorted slices share an element.
fn intersects(a: &[usize], b: &[usize]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if search_smaller(short.len(), long.len()) {
        return short.iter().any(|x| long.binary_search(x).is_ok());
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => return true,
        }
    }
    false
}

struct Frame {
    p: Vec<usize>,
    x: Vec<usize>,
    candidates: std::vec::IntoIter<usize>,
}

/// For a nonempty candidate set `p` and excluded set `x`, choose branches in ID
/// order or use the first pivot covering the most candidates (Tomita).
fn frame(
    adj: &[Vec<usize>],
    p: Vec<usize>,
    x: Vec<usize>,
    ordered: bool,
    ticker: &Ticker,
) -> Frame {
    if ordered {
        // Pivoting can skip the lexicographically first answer. Try every next ID,
        // unless an excluded vertex extends every possible completion.
        let candidates = if x
            .iter()
            .any(|&u| intersection_size(&p, &adj[u], ticker) == p.len())
        {
            Vec::new()
        } else if intersection_size(&p, &adj[p[0]], ticker) == p.len() - 1 {
            vec![p[0]] // Every maximal completion must include the first candidate.
        } else {
            p.clone()
        };
        return Frame {
            p,
            x,
            candidates: candidates.into_iter(),
        };
    }
    let (mut pivot, mut most) = (p[0], None);
    for (k, &u) in p.iter().chain(&x).enumerate() {
        let covered = intersection_size(&p, &adj[u], ticker);
        if most.is_none_or(|m| covered > m) {
            (pivot, most) = (u, Some(covered));
        }
        if covered == p.len() - usize::from(k < p.len()) {
            break;
        }
    }
    let candidates: Vec<usize> = p
        .iter()
        .copied()
        .filter(|v| adj[pivot].binary_search(v).is_err())
        .collect();
    Frame {
        p,
        x,
        candidates: candidates.into_iter(),
    }
}

/// A degeneracy ordering in `O(n + m)` (Batagelj–Zaversnik bucket sort; unlike
/// [`degeneracy_order`], ties are not broken by index).
pub(super) fn bucket_degeneracy_order(adj: &[Vec<usize>]) -> Vec<usize> {
    let ticker = Ticker::new();
    let n = adj.len();
    let mut deg: Vec<usize> = adj.iter().map(Vec::len).collect();
    let top = deg.iter().copied().max().unwrap_or(0);
    // bin[d] = first position of degree d in `vert`, which lists the nodes by current degree.
    let mut bin = vec![0usize; top + 1];
    for &d in &deg {
        bin[d] += 1;
    }
    let mut start = 0;
    for b in &mut bin {
        (*b, start) = (start, start + *b);
    }
    let mut pos = vec![0usize; n];
    let mut vert = vec![0usize; n];
    for v in 0..n {
        pos[v] = bin[deg[v]];
        vert[pos[v]] = v;
        bin[deg[v]] += 1;
    }
    for d in (1..=top).rev() {
        bin[d] = bin[d - 1];
    }
    bin[0] = 0;
    for i in 0..n {
        ticker.tick();
        let v = vert[i];
        for &u in &adj[v] {
            if deg[u] > deg[v] {
                let (du, pu) = (deg[u], pos[u]);
                let pw = bin[du];
                let w = vert[pw];
                if u != w {
                    (pos[u], vert[pu], pos[w], vert[pw]) = (pw, w, pu, u);
                }
                bin[du] += 1;
                deg[u] -= 1;
            }
        }
    }
    vert
}

#[cfg(test)]
thread_local! {
    /// Maximal cliques that [`visit_maximal_cliques`] found.
    pub(super) static VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Maximal cliques that [`find_cliques`] held.
    pub(super) static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Calls `visit` with each maximal clique of a simple graph given as sorted adjacency lists (in no
/// particular order), holding only one at a time. The first error of `visit` ends the search.
pub(crate) fn visit_maximal_cliques(
    adj: &[Vec<usize>],
    visit: &mut dyn FnMut(&[usize]) -> Result<()>,
) -> Result<()> {
    bron_kerbosch(adj, None, visit)
}

fn bron_kerbosch(
    adj: &[Vec<usize>],
    limit: Option<usize>,
    visit: &mut dyn FnMut(&[usize]) -> Result<()>,
) -> Result<()> {
    let ordered = limit.is_some();
    let mut remaining = limit;
    let mut visit = |c: &[usize]| -> Result<bool> {
        #[cfg(test)]
        VISITED.with(|n| n.set(n.get() + 1));
        visit(c)?;
        if let Some(n) = &mut remaining {
            *n -= 1;
        }
        Ok(remaining == Some(0))
    };
    let ticker = Ticker::new();
    let order = if ordered {
        (0..adj.len()).collect()
    } else {
        bucket_degeneracy_order(adj)
    };
    let mut pos = vec![0usize; adj.len()];
    for (i, &v) in order.iter().enumerate() {
        pos[v] = i;
    }
    for &v in &order {
        ticker.tick();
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
        let mut r = vec![v];
        if p.is_empty() {
            if x.is_empty() && visit(&r)? {
                return Ok(());
            }
            continue;
        }
        let mut stack = vec![frame(adj, p, x, ordered, &ticker)];
        while let Some(f) = stack.last_mut() {
            let Some(u) = f.candidates.next() else {
                stack.pop();
                r.pop();
                continue;
            };
            // Moving u from P to X before descending does not affect either
            // intersection: u is not its own neighbor.
            let i = f.p.partition_point(|&w| w < u);
            f.p.remove(i);
            f.x.insert(f.x.partition_point(|&w| w < u), u);
            let p = intersect(&f.p, &adj[u], &ticker);
            r.push(u);
            if p.is_empty() {
                if !intersects(&f.x, &adj[u]) && visit(&r)? {
                    return Ok(());
                }
                r.pop();
            } else {
                let x = intersect(&f.x, &adj[u], &ticker);
                stack.push(frame(adj, p, x, ordered, &ticker));
            }
        }
    }
    Ok(())
}

/// Every maximal clique of an undirected graph, each sorted, sorted by members. Isolated nodes
/// are cliques of size 1. The number of maximal cliques can grow exponentially; `LimitExceeded` when
/// there is no memory for the next one.
pub fn find_cliques(snapshot: &Snapshot) -> Result<Vec<Vec<Arc<str>>>> {
    find_cliques_with_limit(snapshot, None)
}

/// The first `limit` maximal cliques in sorted order, or all of them for `None`.
pub fn find_cliques_with_limit(
    snapshot: &Snapshot,
    limit: Option<usize>,
) -> Result<Vec<Vec<Arc<str>>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if limit == Some(0) {
        return Ok(Vec::new());
    }
    let mut out = Lists::new("maximal cliques");
    bron_kerbosch(&simple_adj(&g), limit, &mut |c| {
        #[cfg(test)]
        HELD.with(|n| n.set(n.get() + 1));
        let mut c = c.to_vec();
        if limit.is_none() {
            cancel::sort(&mut c);
        }
        out.push(c)
    })?;
    if limit.is_none() {
        cancel::sort(&mut out.lists);
    }
    out.ids(&g)
}

/// Size of the largest maximal clique containing each node (1 for isolated nodes).
pub fn node_clique_number(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut best = vec![0usize; g.n()];
    visit_maximal_cliques(&simple_adj(&g), &mut |c| {
        for &v in c {
            best[v] = best[v].max(c.len());
        }
        Ok(())
    })?;
    Ok(to_map(&g, best.into_iter().enumerate()))
}

/// Bitset rows of the adjacency of an undirected simple graph.
pub(crate) struct Bits {
    pub(crate) words: usize,
    pub(crate) rows: Vec<u64>,
}

impl Bits {
    pub(crate) fn from_adj(adj: &[Vec<usize>]) -> Result<Self> {
        let n = adj.len();
        let words = n.div_ceil(64).max(1);
        check_dense(n, words, size_of::<u64>())?;
        let mut rows = vec![0u64; n * words];
        let ticker = Ticker::new();
        for (v, list) in adj.iter().enumerate() {
            ticker.tick_by(1 + list.len());
            for &u in list {
                rows[v * words + u / 64] |= 1 << (u % 64);
            }
        }
        Ok(Bits { words, rows })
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
pub(crate) fn max_clique_of(adj: &[Vec<usize>]) -> Result<Vec<usize>> {
    let ticker = Ticker::new();
    let n = adj.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let bits = Bits::from_adj(adj)?;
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
                ticker.tick_by(1 + words / 32);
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
        ticker.tick();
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
    Ok(best)
}

/// One maximum clique of an undirected graph (exact branch and bound; exponential in the worst
/// case), sorted. Empty for a graph without nodes.
pub fn max_clique(snapshot: &Snapshot) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(to_ids(&g, max_clique_of(&simple_adj(&g))?))
}

/// Size of the largest clique (the clique number).
pub fn clique_number(snapshot: &Snapshot) -> Result<usize> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(max_clique_of(&simple_adj(&g))?.len())
}

#[cfg(test)]
mod tests {
    use super::super::generators::{complete_multipartite_graph, cycle_graph};
    use super::super::{could_be_isomorphic, disjoint_union, k_clique_communities};
    use super::*;

    /// What `f` returns, the maximal cliques that it found and those that it held.
    fn counted<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
        VISITED.with(|c| c.set(0));
        HELD.with(|c| c.set(0));
        let out = f();
        (out, VISITED.with(|c| c.get()), HELD.with(|c| c.get()))
    }

    #[test]
    fn only_requested_cliques_are_visited() {
        let s = complete_multipartite_graph(&[3; 30]).unwrap();
        assert_eq!(
            counted(|| find_cliques_with_limit(&s, Some(10)).unwrap().len()),
            (10, 10, 10)
        );
    }

    #[test]
    fn cliques_are_not_held_or_enumerated_without_need() {
        // One node of each of the 6 parts: 3^6 maximal cliques.
        let s = complete_multipartite_graph(&[3; 6]).unwrap();
        assert_eq!(counted(|| find_cliques(&s).unwrap().len()), (729, 729, 729));
        let same = counted(|| could_be_isomorphic(&s, &s).unwrap());
        assert_eq!(same, (true, 2 * 729, 0));
        let none = counted(|| k_clique_communities(&s, 7).unwrap().len());
        assert_eq!(none, (0, 0, 0));
        let all = counted(|| k_clique_communities(&s, 6).unwrap().len());
        assert_eq!(all, (1, 729, 0));
        // Equal degrees, different triangles.
        let triangles = disjoint_union(
            &cycle_graph(3, false).unwrap(),
            &cycle_graph(3, false).unwrap(),
        );
        let differ = counted(|| {
            could_be_isomorphic(&triangles.unwrap(), &cycle_graph(6, false).unwrap()).unwrap()
        });
        assert_eq!(differ, (false, 0, 0));
    }
}
