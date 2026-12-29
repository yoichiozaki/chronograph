//! Graph polynomials: the Tutte polynomial by deletion–contraction and the chromatic polynomial
//! derived from it. Each block (biconnected component) is expanded separately, in time
//! proportional to its number of spanning trees, and the block polynomials are multiplied; meant
//! for blocks of tens of edges.

use std::collections::BTreeMap;

use super::components::weak_components;
use super::require_undirected;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Bridges of a multigraph on nodes `0..n` (edge indexes), by Tarjan's lowlink with edge ids,
/// so parallel edges are never bridges.
fn bridges(n: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    let ticker = Ticker::new();
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (i, &(u, v)) in edges.iter().enumerate() {
        ticker.tick();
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
            ticker.tick();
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
    let ticker = Ticker::new();
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    for e in edges.iter_mut() {
        ticker.tick();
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
    let ticker = Ticker::new();
    let mut result: BTreeMap<(u32, u32), u128> = BTreeMap::new();
    // Each state (edges, a, b) stands for x^a y^b T(graph).
    type State = (Vec<(usize, usize)>, u32, u32);
    let mut stack: Vec<State> = vec![(edges, 0, 0)];
    while let Some((mut edges, mut a, mut b)) = stack.pop() {
        ticker.tick_by(1 + edges.len());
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

/// The edges of every block (biconnected component) of a multigraph on nodes `0..n`, each
/// loop in a block of its own (iterative Tarjan with an edge stack).
fn blocks(n: usize, edges: &[(usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    let ticker = Ticker::new();
    let mut out = Vec::new();
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (i, &(u, v)) in edges.iter().enumerate() {
        ticker.tick();
        if u == v {
            out.push(vec![(u, v)]);
        } else {
            adj[u].push((v, i));
            adj[v].push((u, i));
        }
    }
    let mut disc = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut time = 0;
    let mut pending: Vec<usize> = Vec::new();
    for root in 0..n {
        if disc[root] != usize::MAX {
            continue;
        }
        disc[root] = time;
        low[root] = time;
        time += 1;
        // (node, edge from its parent, next adjacency position)
        let mut stack: Vec<(usize, usize, usize)> = vec![(root, usize::MAX, 0)];
        while let Some(&mut (v, parent, ref mut pos)) = stack.last_mut() {
            ticker.tick();
            if *pos < adj[v].len() {
                let (u, e) = adj[v][*pos];
                *pos += 1;
                if e == parent {
                    continue;
                }
                if disc[u] == usize::MAX {
                    pending.push(e);
                    disc[u] = time;
                    low[u] = time;
                    time += 1;
                    stack.push((u, e, 0));
                } else if disc[u] < disc[v] {
                    pending.push(e);
                    low[v] = low[v].min(disc[u]);
                }
                continue;
            }
            stack.pop();
            if let Some(&(p, _, _)) = stack.last() {
                low[p] = low[p].min(low[v]);
                if low[v] >= disc[p] {
                    let mut block = Vec::new();
                    while let Some(e) = pending.pop() {
                        block.push(edges[e]);
                        if e == parent {
                            break;
                        }
                    }
                    out.push(block);
                }
            }
        }
    }
    out
}

/// The product of two polynomials in `x` and `y`; `Overflow(what)` if a coefficient exceeds
/// u128.
fn multiply(
    a: &BTreeMap<(u32, u32), u128>,
    b: &BTreeMap<(u32, u32), u128>,
    what: &'static str,
) -> Result<BTreeMap<(u32, u32), u128>> {
    let ticker = Ticker::new();
    let overflow = || Error::Overflow(what);
    let mut out: BTreeMap<(u32, u32), u128> = BTreeMap::new();
    for (&(i, j), &c) in a {
        for (&(k, l), &d) in b {
            ticker.tick();
            let term = c.checked_mul(d).ok_or_else(overflow)?;
            let entry = out.entry((i + k, j + l)).or_insert(0);
            *entry = entry.checked_add(term).ok_or_else(overflow)?;
        }
    }
    Ok(out)
}

/// The Tutte polynomial of the multigraph on nodes `0..n` given by `edges`, as the product of
/// those of its blocks; with `y_free` only its terms without `y`, `T(x, 0)`, the product of the
/// blocks' `T(x, 0)`. Every block polynomial has a nonzero term and no negative coefficient, so
/// a partial product exceeding u128 means the result does too: `Overflow(what)`.
fn tutte_product(
    n: usize,
    edges: &[(usize, usize)],
    y_free: bool,
    what: &'static str,
) -> Result<BTreeMap<(u32, u32), u128>> {
    let mut product = BTreeMap::from([((0, 0), 1u128)]);
    // Loops come first: with `y_free` a loop makes the product zero at once.
    for block in blocks(n, edges) {
        let mut factor = tutte_of(block);
        if y_free {
            factor.retain(|&(_, j), _| j == 0);
        }
        product = multiply(&product, &factor, what)?;
        if product.is_empty() {
            break;
        }
    }
    Ok(product)
}

/// Tutte polynomial of an undirected graph (self-loops are loops; weights ignored) as
/// `{(i, j): coefficient of x^i y^j}` (nonzero terms only), by deletion–contraction as NetworkX's
/// `tutte_polynomial`, with loops and bridges factored out at every step. The polynomial is the
/// product of those of the blocks (biconnected components, which include the components), so
/// each block is expanded on its own: `O(m log m)` work per spanning tree of each block
/// instead of per spanning tree of the graph. `T(1, 1)` counts the spanning forests of maximal
/// size, `T(2, 1)` the forests and `T(1, 2)` the connected spanning subgraphs. `Overflow` if a
/// coefficient exceeds u128.
pub fn tutte_polynomial(snapshot: &Snapshot) -> Result<BTreeMap<(u32, u32), u128>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let edges: Vec<(usize, usize)> = g.edge_list().into_iter().map(|(u, v, _)| (u, v)).collect();
    tutte_product(g.n(), &edges, false, "Tutte polynomial coefficient")
}

/// Chromatic polynomial of an undirected graph as coefficients `[a_0, a_1, ...]` of
/// `P(k) = sum a_i k^i` (the number of proper colorings with `k` colors), from
/// `P(k) = (-1)^(n - c) k^c T(1 - k, 0)` for `n` nodes and `c` components, where `T(x, 0)` is
/// the product of the blocks' (see [`tutte_polynomial`]). A self-loop makes it zero, as no color
/// differs from itself, while `is_proper_coloring` and the coloring functions ignore self-loops.
/// Weights are ignored. Exact; `Overflow` if a coefficient does not fit `i128`.
pub fn chromatic_polynomial(snapshot: &Snapshot) -> Result<Vec<i128>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let c = weak_components(&g).len();
    let edges: Vec<(usize, usize)> = g.edge_list().into_iter().map(|(u, v, _)| (u, v)).collect();
    // The coefficient of k^(i + c) is at least t_i0 in magnitude, so T(x, 0) exceeding u128
    // means the chromatic polynomial exceeds i128.
    let what = "chromatic polynomial coefficient";
    let tutte = tutte_product(n, &edges, true, what)?;
    let overflow = || Error::Overflow(what);
    // T(1 - k, 0) = sum_i t_i0 (1 - k)^i = sum_p (-1)^p k^p sum_i C(i, p) t_i0: for each p the
    // terms share one sign, so the magnitudes add up without cancellation.
    let mut magnitude = vec![0u128; n + 1];
    for (&(i, j), &coef) in &tutte {
        if j != 0 {
            continue;
        }
        let i = i as usize;
        let mut binom = 1u128;
        for p in 0..=i {
            let term = binom.checked_mul(coef).ok_or_else(overflow)?;
            magnitude[p] = magnitude[p].checked_add(term).ok_or_else(overflow)?;
            if p < i {
                // C(i, p + 1) = C(i, p) (i - p) / (p + 1); after cancelling the common factor
                // of C(i, p) and p + 1, the rest of p + 1 divides i - p.
                let d = (p + 1) as u128;
                let common = gcd(binom, d);
                binom = (binom / common)
                    .checked_mul((i - p) as u128 / (d / common))
                    .ok_or_else(overflow)?;
            }
        }
    }
    let mut poly = vec![0i128; n + 1];
    for (p, &x) in magnitude.iter().enumerate() {
        if x != 0 && p + c <= n {
            poly[p + c] = if (n - c + p) % 2 == 1 {
                0i128.checked_sub_unsigned(x)
            } else {
                i128::try_from(x).ok()
            }
            .ok_or_else(overflow)?;
        }
    }
    while poly.len() > 1 && poly.last() == Some(&0) {
        poly.pop();
    }
    Ok(poly)
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    fn path(n: usize) -> Snapshot {
        let names: Vec<String> = (0..n).map(|i| format!("{i:03}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges(names.windows(2).map(|w| (w[0].as_str(), w[1].as_str(), 1)))
            .unwrap();
        g.commit("path")
    }

    /// `(x^2 + x + y)^r`, the Tutte polynomial of `r` triangles joined at most at a node.
    fn triangles(r: usize) -> BTreeMap<(u32, u32), u128> {
        let one = BTreeMap::from([((2, 0), 1), ((1, 0), 1), ((0, 1), 1)]);
        (0..r).fold(BTreeMap::from([((0, 0), 1)]), |p, _| {
            multiply(&p, &one, "test").unwrap()
        })
    }

    fn snapshot(edges: &[(String, String)]) -> Snapshot {
        let mut names: Vec<&str> = edges
            .iter()
            .flat_map(|(u, v)| [u.as_str(), v.as_str()])
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut g = Graph::undirected();
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().map(|(u, v)| (u.as_str(), v.as_str(), 1)))
            .unwrap();
        g.commit("triangles")
    }

    #[test]
    fn tutte_polynomials_multiply_over_blocks() {
        // Disjoint triangles and a chain of triangles sharing nodes: 3^30 spanning trees, but
        // only three per block.
        for r in [1, 2, 5, 30] {
            let disjoint: Vec<(String, String)> = (0..r)
                .flat_map(|i| {
                    let t = |k: usize| format!("{i:02}{k}");
                    [(t(0), t(1)), (t(1), t(2)), (t(0), t(2))]
                })
                .collect();
            let chain: Vec<(String, String)> = (0..r)
                .flat_map(|i| {
                    let (a, b, c) = (
                        format!("{i:02}"),
                        format!("{i:02}m"),
                        format!("{:02}", i + 1),
                    );
                    [(a.clone(), b.clone()), (b, c.clone()), (a, c)]
                })
                .collect();
            for edges in [disjoint, chain] {
                assert_eq!(
                    tutte_polynomial(&snapshot(&edges)).unwrap(),
                    triangles(r),
                    "{r}"
                );
            }
        }
        // A cycle with a chord, a loop and a pendant edge: blocks of 2, 1, 1 cycles.
        let mut g = Graph::undirected();
        g.add_nodes(["a", "b", "c", "d", "e"]).unwrap();
        g.add_edges([
            ("a", "b", 1),
            ("b", "c", 1),
            ("c", "d", 1),
            ("a", "d", 1),
            ("a", "c", 1),
        ])
        .unwrap();
        g.add_edges([("d", "d", 1), ("d", "e", 1)]).unwrap();
        let s = g.commit("mixed");
        // T(diamond) = x^3 + 2x^2 + x + 2xy + y + y^2, times y (loop) and x (bridge).
        let diamond = BTreeMap::from([
            ((3, 0), 1),
            ((2, 0), 2),
            ((1, 0), 1),
            ((1, 1), 2),
            ((0, 1), 1),
            ((0, 2), 1),
        ]);
        let want = multiply(&diamond, &BTreeMap::from([((1, 1), 1)]), "test").unwrap();
        assert_eq!(tutte_polynomial(&s).unwrap(), want);
        assert_eq!(chromatic_polynomial(&s).unwrap(), vec![0]);
        // Coefficients of 100 disjoint triangles exceed u128.
        let many: Vec<(String, String)> = (0..100)
            .flat_map(|i| {
                let t = |k: usize| format!("{i:03}{k}");
                [(t(0), t(1)), (t(1), t(2)), (t(0), t(2))]
            })
            .collect();
        assert_eq!(
            tutte_polynomial(&snapshot(&many)).unwrap_err(),
            Error::Overflow("Tutte polynomial coefficient")
        );
    }

    #[test]
    fn block_products_match_the_whole_expansion() {
        // Random multigraphs with loops and parallel edges, against deletion–contraction of the
        // whole graph.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |k: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % k as u64) as usize
        };
        for _ in 0..300 {
            let n = 1 + next(7);
            let m = next(11);
            let edges: Vec<(usize, usize)> = (0..m).map(|_| (next(n), next(n))).collect();
            let whole = tutte_of(edges.clone());
            assert_eq!(tutte_product(n, &edges, false, "test").unwrap(), whole);
            let mut free = whole.clone();
            free.retain(|&(_, j), _| j == 0);
            assert_eq!(tutte_product(n, &edges, true, "test").unwrap(), free);
        }
    }

    #[test]
    fn chromatic_polynomials_multiply_over_blocks() {
        fn times(p: &[i128], q: &[i128]) -> Vec<i128> {
            let mut out = vec![0i128; p.len() + q.len() - 1];
            for (i, &a) in p.iter().enumerate() {
                for (j, &b) in q.iter().enumerate() {
                    out[i + j] += a * b;
                }
            }
            out
        }
        // 30 triangles in a chain: k (k - 1)^30 (k - 2)^30; disjoint: k^30 (k - 1)^30 (k - 2)^30.
        let factor = (0..30).fold(vec![1i128], |p, _| times(&p, &[2, -3, 1]));
        let chain: Vec<(String, String)> = (0..30)
            .flat_map(|i| {
                let (a, b, c) = (
                    format!("{i:02}"),
                    format!("{i:02}m"),
                    format!("{:02}", i + 1),
                );
                [(a.clone(), b.clone()), (b, c.clone()), (a, c)]
            })
            .collect();
        let disjoint: Vec<(String, String)> = (0..30)
            .flat_map(|i| {
                let t = |k: usize| format!("{i:02}{k}");
                [(t(0), t(1)), (t(1), t(2)), (t(0), t(2))]
            })
            .collect();
        let mut shifted = vec![0i128; 30];
        shifted.extend(&factor);
        assert_eq!(
            chromatic_polynomial(&snapshot(&chain)).unwrap(),
            times(&[0, 1], &factor)
        );
        assert_eq!(chromatic_polynomial(&snapshot(&disjoint)).unwrap(), shifted);
    }

    #[test]
    fn chromatic_coefficients_of_long_paths_are_exact() {
        // P(k) = k (k - 1)^(n - 1): the coefficient of k^i is (-1)^(n - i) C(n - 1, i - 1).
        let mut row = vec![1u128];
        for n in 1..=131usize {
            let got = chromatic_polynomial(&path(n)).unwrap();
            let want: Vec<i128> = std::iter::once(0)
                .chain(row.iter().enumerate().map(|(j, &b)| {
                    let b = i128::try_from(b).unwrap();
                    if (n - 1 - j) % 2 == 1 { -b } else { b }
                }))
                .collect();
            assert_eq!(got, want, "path of {n} nodes");
            assert_eq!(got.iter().sum::<i128>(), i128::from(n == 1), "P(1)");
            // Pascal's rule for the next row.
            row = std::iter::once(1)
                .chain(row.windows(2).map(|w| w[0] + w[1]))
                .chain(std::iter::once(1))
                .collect();
        }
        // C(131, 65) exceeds i128::MAX.
        assert_eq!(
            chromatic_polynomial(&path(132)).unwrap_err(),
            Error::Overflow("chromatic polynomial coefficient")
        );
    }
}
