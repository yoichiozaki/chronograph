//! Graph polynomials: the Tutte polynomial by deletion–contraction and the chromatic polynomial
//! derived from it. Exponential time in the cyclomatic number `m - n + c`; meant for small
//! graphs (tens of edges).

use std::collections::BTreeMap;

use super::components::weak_components;
use super::require_undirected;
use crate::error::Result;
use crate::graph::Snapshot;

/// Bridges of a multigraph on nodes `0..n` (edge indexes), by Tarjan's lowlink with edge ids,
/// so parallel edges are never bridges.
fn bridges(n: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (i, &(u, v)) in edges.iter().enumerate() {
        adj[u].push((v, i));
        adj[v].push((u, i));
    }
    let mut is_bridge = vec![false; edges.len()];
    let mut disc = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut time = 0;
    for root in 0..n {
        if disc[root] != usize::MAX {
            continue;
        }
        // (node, parent edge, next adjacency position)
        let mut stack: Vec<(usize, usize, usize)> = vec![(root, usize::MAX, 0)];
        disc[root] = time;
        low[root] = time;
        time += 1;
        while let Some(&mut (v, parent, ref mut pos)) = stack.last_mut() {
            if *pos < adj[v].len() {
                let (u, e) = adj[v][*pos];
                *pos += 1;
                if e == parent {
                    continue;
                }
                if disc[u] == usize::MAX {
                    disc[u] = time;
                    low[u] = time;
                    time += 1;
                    stack.push((u, e, 0));
                } else {
                    low[v] = low[v].min(disc[u]);
                }
            } else {
                stack.pop();
                if let Some(&(p, _, _)) = stack.last() {
                    low[p] = low[p].min(low[v]);
                    if low[v] > disc[p] {
                        is_bridge[parent] = true;
                    }
                }
            }
        }
    }
    is_bridge
}

/// Relabels the endpoints of `edges` to `0..k` in order of first appearance; returns `k`.
fn compact(edges: &mut [(usize, usize)]) -> usize {
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    for e in edges.iter_mut() {
        let next = map.len();
        let u = *map.entry(e.0).or_insert(next);
        let next = map.len();
        let v = *map.entry(e.1).or_insert(next);
        *e = (u, v);
    }
    map.len()
}

/// The Tutte polynomial `T(x, y)` of an undirected multigraph given by its edges, as
/// `{(i, j): coefficient of x^i y^j}`.
fn tutte_of(edges: Vec<(usize, usize)>) -> BTreeMap<(u32, u32), u128> {
    let mut result: BTreeMap<(u32, u32), u128> = BTreeMap::new();
    // Each state (edges, a, b) stands for x^a y^b T(graph).
    type State = (Vec<(usize, usize)>, u32, u32);
    let mut stack: Vec<State> = vec![(edges, 0, 0)];
    while let Some((mut edges, mut a, mut b)) = stack.pop() {
        let before = edges.len();
        edges.retain(|&(u, v)| u != v);
        b += (before - edges.len()) as u32;
        if edges.is_empty() {
            *result.entry((a, b)).or_insert(0) += 1;
            continue;
        }
        let n = compact(&mut edges);
        let is_bridge = bridges(n, &edges);
        let count = is_bridge.iter().filter(|&&x| x).count();
        if count > 0 {
            // Contract every bridge: each contributes a factor x.
            let mut parent: Vec<usize> = (0..n).collect();
            fn find(p: &mut [usize], mut x: usize) -> usize {
                while p[x] != x {
                    p[x] = p[p[x]];
                    x = p[x];
                }
                x
            }
            for (i, &(u, v)) in edges.iter().enumerate() {
                if is_bridge[i] {
                    let (ru, rv) = (find(&mut parent, u), find(&mut parent, v));
                    parent[ru.max(rv)] = ru.min(rv);
                }
            }
            a += count as u32;
            let rest: Vec<(usize, usize)> = edges
                .iter()
                .enumerate()
                .filter(|&(i, _)| !is_bridge[i])
                .map(|(_, &(u, v))| (find(&mut parent, u), find(&mut parent, v)))
                .collect();
            stack.push((rest, a, b));
            continue;
        }
        // Deletion and contraction of the first edge (neither a loop nor a bridge).
        let (u, v) = edges[0];
        let deleted: Vec<(usize, usize)> = edges[1..].to_vec();
        let contracted: Vec<(usize, usize)> = edges[1..]
            .iter()
            .map(|&(p, q)| (if p == v { u } else { p }, if q == v { u } else { q }))
            .collect();
        stack.push((deleted, a, b));
        stack.push((contracted, a, b));
    }
    result
}

/// Tutte polynomial of an undirected graph (self-loops are loops; weights ignored) as
/// `{(i, j): coefficient of x^i y^j}` (nonzero terms only), by deletion–contraction as NetworkX's
/// `tutte_polynomial`, with loops and bridges factored out at every step. `T(1, 1)` counts the
/// spanning forests of maximal size, `T(2, 1)` the forests and `T(1, 2)` the connected
/// spanning subgraphs.
pub fn tutte_polynomial(snapshot: &Snapshot) -> Result<BTreeMap<(u32, u32), u128>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let edges: Vec<(usize, usize)> = g.edge_list().into_iter().map(|(u, v, _)| (u, v)).collect();
    Ok(tutte_of(edges))
}

/// Chromatic polynomial of an undirected graph as coefficients `[a_0, a_1, ...]` of
/// `P(k) = sum a_i k^i` (the number of proper colorings with `k` colors), from
/// `P(k) = (-1)^(n - c) k^c T(1 - k, 0)` for `n` nodes and `c` components. A self-loop makes it
/// zero. Weights are ignored.
pub fn chromatic_polynomial(snapshot: &Snapshot) -> Result<Vec<i128>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let c = weak_components(&g).len();
    let tutte = tutte_polynomial(snapshot)?;
    // T(1 - k, 0) = sum_i t_i0 (1 - k)^i, expanded with binomial coefficients.
    let mut t_of = vec![0i128; n + 1];
    for (&(i, j), &coef) in &tutte {
        if j == 0 {
            let i = i as usize;
            let mut binom = 1i128;
            for p in 0..=i {
                let sign = if p % 2 == 0 { 1 } else { -1 };
                t_of[p] += sign * binom * coef as i128;
                binom = binom * (i - p) as i128 / (p + 1) as i128;
            }
        }
    }
    let mut poly = vec![0i128; n + 1];
    for (p, &x) in t_of.iter().enumerate() {
        if x != 0 && p + c <= n {
            poly[p + c] += x;
        }
    }
    if (n - c) % 2 == 1 {
        poly.iter_mut().for_each(|x| *x = -*x);
    }
    while poly.len() > 1 && poly.last() == Some(&0) {
        poly.pop();
    }
    Ok(poly)
}
