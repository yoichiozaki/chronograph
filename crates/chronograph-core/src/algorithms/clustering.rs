//! Clustering: triangles, local clustering (unweighted, weighted and directed variants),
//! average clustering, transitivity, square clustering, generalized degree and the rich-club
//! coefficient.
//!
//! Self-loops never close triangles or squares and are excluded from the neighbor sets these
//! measures use. Definitions follow NetworkX: the weighted variant is the geometric mean of
//! normalized triangle weights (Onnela et al.), the directed one counts all directed triangles
//! (Fagiolo).

use std::collections::BTreeMap;

use super::frozen::Frozen;
use super::portable::cbrt;
use super::{NodeMap, require_undirected, to_map};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Neighbor lists without self-loops (incident nodes if undirected; in- and out-neighbors
/// merged if directed).
fn plain_neighbors(g: &Frozen, v: usize) -> Vec<u32> {
    let mut nbrs = g.both(v);
    nbrs.retain(|&u| u as usize != v);
    nbrs
}

/// Size of the intersection of two ascending slices.
fn common(a: &[u32], b: &[u32]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                n += 1;
                i += 1;
                j += 1;
            }
        }
    }
    n
}

/// Calls `f(a, b, c)` once per triangle of an undirected graph given its loop-free neighbor
/// lists, from the corner of lowest rank (degree, then index) — the "forward" algorithm of
/// Schank and Wagner (2005), `O(m sqrt(m))` time.
fn for_each_triangle(adj: &[Vec<u32>], mut f: impl FnMut(usize, usize, usize)) {
    let n = adj.len();
    let rank = |v: usize| (adj[v].len(), v);
    let ticker = Ticker::new();
    let forward: Vec<Vec<u32>> = (0..n)
        .map(|v| {
            ticker.tick_by(1 + adj[v].len() / 16);
            adj[v]
                .iter()
                .copied()
                .filter(|&u| rank(u as usize) > rank(v))
                .collect()
        })
        .collect();
    let mut mark = vec![false; n];
    for a in 0..n {
        ticker.tick();
        for &b in &forward[a] {
            mark[b as usize] = true;
        }
        for &b in &forward[a] {
            ticker.tick();
            for &c in &forward[b as usize] {
                if mark[c as usize] {
                    f(a, b as usize, c as usize);
                }
            }
        }
        for &b in &forward[a] {
            mark[b as usize] = false;
        }
    }
}

/// Triangles through every node of an undirected graph (self-loops ignored).
fn triangle_counts(g: &Frozen) -> Vec<usize> {
    let adj: Vec<Vec<u32>> = (0..g.n()).map(|v| plain_neighbors(g, v)).collect();
    let mut t = vec![0usize; g.n()];
    for_each_triangle(&adj, |a, b, c| {
        t[a] += 1;
        t[b] += 1;
        t[c] += 1;
    });
    t
}

/// Number of triangles through every node of an undirected graph.
pub fn triangles(snapshot: &Snapshot) -> Result<NodeMap<usize>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(to_map(&g, triangle_counts(&g).into_iter().enumerate()))
}

fn max_weight(g: &Frozen) -> f64 {
    let m = g
        .edge_list()
        .into_iter()
        .map(|(_, _, w)| w)
        .max()
        .unwrap_or(1);
    if m == 0 { 1.0 } else { m as f64 }
}

/// Local clustering coefficient of every node.
///
/// * Undirected, unweighted: the fraction of pairs of neighbors that are adjacent.
/// * Undirected, weighted: the geometric mean of the edge weights of each triangle, normalized
///   by the largest weight in the graph, summed and divided by `d (d - 1)`.
/// * Directed: all directed triangles over `2 (d_tot (d_tot - 1) - 2 d_bi)` (Fagiolo), with
///   the same weight normalization when weighted.
pub fn clustering(snapshot: &Snapshot, weighted: bool) -> NodeMap<f64> {
    let g = snapshot.frozen();
    let values = if g.directed {
        directed_clustering(&g, weighted)
    } else {
        undirected_clustering(&g, weighted)
    };
    to_map(&g, values.into_iter().enumerate())
}

fn undirected_clustering(g: &Frozen, weighted: bool) -> Vec<f64> {
    let n = g.n();
    let adj: Vec<Vec<u32>> = (0..n).map(|v| plain_neighbors(g, v)).collect();
    let mut t = vec![0.0f64; n];
    if weighted {
        let top = max_weight(g);
        let wt = |u: usize, v: usize| g.weight(u, v).unwrap_or(1) as f64 / top;
        // Corner `v` of a triangle adds the cube root of its edge-weight product.
        let mut add = |v: usize, x: usize, y: usize| {
            let (u, w) = if x < y { (x, y) } else { (y, x) };
            t[v] += cbrt(wt(v, u) * wt(u, w) * wt(w, v));
        };
        for_each_triangle(&adj, |a, b, c| {
            add(a, b, c);
            add(b, a, c);
            add(c, a, b);
        });
    } else {
        for_each_triangle(&adj, |a, b, c| {
            t[a] += 1.0;
            t[b] += 1.0;
            t[c] += 1.0;
        });
    }
    (0..n)
        .map(|v| {
            let d = adj[v].len();
            let t = 2.0 * t[v];
            if d < 2 || t == 0.0 {
                0.0
            } else {
                // The product need not fit the 32-bit `usize` of WebAssembly.
                t / (d as f64 * (d - 1) as f64)
            }
        })
        .collect()
}

fn directed_clustering(g: &Frozen, weighted: bool) -> Vec<f64> {
    let n = g.n();
    let strip = |list: &[u32], v: usize| -> Vec<u32> {
        list.iter().copied().filter(|&u| u as usize != v).collect()
    };
    let succ: Vec<Vec<u32>> = (0..n).map(|v| strip(g.out(v), v)).collect();
    let pred: Vec<Vec<u32>> = (0..n).map(|v| strip(g.inc(v), v)).collect();
    let top = max_weight(g);
    // Weight of arc a -> b, normalized (0 if absent).
    let w = |a: usize, b: usize| g.weight(a, b).map_or(0.0, |x| x as f64 / top);
    (0..n)
        .map(|i| {
            let t = if weighted {
                weighted_directed_triangles(i, &pred, &succ, &w)
            } else {
                // k ranges over (pred_i ∩ pred_j) + (pred_i ∩ succ_j) + (succ_i ∩ pred_j) +
                // (succ_i ∩ succ_j) for every in- or out-neighbor j, with multiplicity.
                let mut t = 0usize;
                for &j in pred[i].iter().chain(&succ[i]) {
                    g.tick_by(1 + (pred[i].len() + succ[i].len()) / 16);
                    let j = j as usize;
                    t += common(&pred[i], &pred[j])
                        + common(&pred[i], &succ[j])
                        + common(&succ[i], &pred[j])
                        + common(&succ[i], &succ[j]);
                }
                t as f64
            };
            let total = (pred[i].len() + succ[i].len()) as f64;
            let both = common(&pred[i], &succ[i]) as f64;
            if t == 0.0 {
                0.0
            } else {
                t / ((total * (total - 1.0) - 2.0 * both) * 2.0)
            }
        })
        .collect()
}

/// Weighted directed triangle sum of NetworkX's `_directed_weighted_triangles_and_degree_iter`:
/// for every neighbor `j` of `i` and every `k` in the four predecessor/successor intersections,
/// the cube root of the product of the three arc weights in the orientations of that term.
fn weighted_directed_triangles(
    i: usize,
    pred: &[Vec<u32>],
    succ: &[Vec<u32>],
    w: &dyn Fn(usize, usize) -> f64,
) -> f64 {
    let ticker = Ticker::new();
    let has = |list: &[u32], x: usize| list.binary_search(&(x as u32)).is_ok();
    let mut t = 0.0;
    for &j in &pred[i] {
        ticker.tick_by(1 + pred[i].len() + succ[i].len());
        let j = j as usize;
        for &k in &pred[i] {
            let k = k as usize;
            if has(&pred[j], k) {
                t += cbrt(w(j, i) * w(k, i) * w(k, j));
            }
            if has(&succ[j], k) {
                t += cbrt(w(j, i) * w(k, i) * w(j, k));
            }
        }
        for &k in &succ[i] {
            let k = k as usize;
            if has(&pred[j], k) {
                t += cbrt(w(j, i) * w(i, k) * w(k, j));
            }
            if has(&succ[j], k) {
                t += cbrt(w(j, i) * w(i, k) * w(j, k));
            }
        }
    }
    for &j in &succ[i] {
        ticker.tick_by(1 + pred[i].len() + succ[i].len());
        let j = j as usize;
        for &k in &pred[i] {
            let k = k as usize;
            if has(&pred[j], k) {
                t += cbrt(w(i, j) * w(k, i) * w(k, j));
            }
            if has(&succ[j], k) {
                t += cbrt(w(i, j) * w(k, i) * w(j, k));
            }
        }
        for &k in &succ[i] {
            let k = k as usize;
            if has(&pred[j], k) {
                t += cbrt(w(i, j) * w(i, k) * w(k, j));
            }
            if has(&succ[j], k) {
                t += cbrt(w(i, j) * w(i, k) * w(j, k));
            }
        }
    }
    t
}

/// Mean clustering coefficient; with `count_zeros = false`, over nodes with a nonzero
/// coefficient only. `InvalidArgument` when no node is averaged.
pub fn average_clustering(snapshot: &Snapshot, weighted: bool, count_zeros: bool) -> Result<f64> {
    let values: Vec<f64> = clustering(snapshot, weighted)
        .into_values()
        .filter(|&c| count_zeros || c.abs() > 0.0)
        .collect();
    if values.is_empty() {
        return Err(Error::InvalidArgument(
            "the average clustering of no nodes is undefined".into(),
        ));
    }
    Ok(values.iter().sum::<f64>() / values.len() as f64)
}

/// Transitivity: three times the number of triangles over the number of connected triples
/// (0 without triangles). Undirected graphs only.
pub fn transitivity(snapshot: &Snapshot) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let t = triangle_counts(&g);
    let (mut tri, mut triads) = (0u64, 0u64);
    for v in 0..g.n() {
        let d = plain_neighbors(&g, v).len() as u64;
        tri += 2 * t[v] as u64;
        triads += d * d.saturating_sub(1);
    }
    Ok(if tri == 0 {
        0.0
    } else {
        tri as f64 / triads as f64
    })
}

/// Square clustering (Lind, González and Herrmann): the fraction of possible squares through
/// each node that exist. Undirected graphs only; self-loops ignored.
pub fn square_clustering(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let shares = square_shares(snapshot)?.into_iter();
    let shares = shares.map(|share| share.unwrap_or(0.0));
    Ok(to_map(&snapshot.frozen(), shares.enumerate()))
}

/// The values of [`square_clustering`], None where no square is possible.
pub(super) fn square_shares(snapshot: &Snapshot) -> Result<Vec<Option<f64>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let adj: Vec<Vec<u32>> = (0..n).map(|v| plain_neighbors(&g, v)).collect();
    let mut mark = vec![false; n];
    let values = (0..n).map(|v| {
        let nv = &adj[v];
        let dm1 = nv.len() as i64 - 1;
        if dm1 <= 0 {
            return None;
        }
        let mut uw_degrees = 0i64;
        let uw_count = nv.len() as i64 * dm1;
        let (mut triangles, mut squares) = (0i64, 0i64);
        for &u in nv {
            g.tick_by(1 + nv.len() / 32);
            let nu = &adj[u as usize];
            uw_degrees += nu.len() as i64 * dm1;
            let p2 = common(nu, nv) as i64;
            triangles += p2;
            squares += p2 * (p2 - 1);
        }
        let mut two_hop = Vec::new();
        for &u in nv {
            mark[u as usize] = true;
        }
        mark[v] = true;
        for &u in nv {
            for &x in &adj[u as usize] {
                if !mark[x as usize] {
                    mark[x as usize] = true;
                    two_hop.push(x);
                }
            }
        }
        for &x in &two_hop {
            g.tick_by(1 + nv.len() / 32);
            let p2 = common(nv, &adj[x as usize]) as i64;
            squares += p2 * (p2 - 1);
        }
        for &x in two_hop.iter().chain(nv) {
            mark[x as usize] = false;
        }
        mark[v] = false;
        squares /= 2;
        let potential = uw_degrees - uw_count - triangles - squares;
        (potential > 0).then(|| squares as f64 / potential as f64)
    });
    Ok(values.collect())
}

/// Generalized degree: for every node, how many of its edges lie in `k` triangles, as
/// `{k: count}`. Undirected graphs only; self-loops ignored.
pub fn generalized_degree(snapshot: &Snapshot) -> Result<NodeMap<BTreeMap<usize, usize>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let adj: Vec<Vec<u32>> = (0..g.n()).map(|v| plain_neighbors(&g, v)).collect();
    Ok(to_map(
        &g,
        (0..g.n()).map(|v| {
            let mut counts = BTreeMap::new();
            for &u in &adj[v] {
                g.tick_by(1 + adj[v].len() / 32);
                *counts.entry(common(&adj[v], &adj[u as usize])).or_insert(0) += 1;
            }
            (v, counts)
        }),
    ))
}

/// Unnormalized rich-club coefficient `phi(k) = 2 E_k / (N_k (N_k - 1))` for every degree `k`
/// with at least two nodes of degree above `k`, where `N_k` counts those nodes and `E_k` the
/// edges among them. Undirected graphs without self-loops only.
pub fn rich_club_coefficient(snapshot: &Snapshot) -> Result<BTreeMap<usize, f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if (0..g.n()).any(|v| g.has_self_loop(v)) {
        return Err(Error::InvalidArgument(
            "the rich-club coefficient is not defined for graphs with self-loops".into(),
        ));
    }
    let edges = g.edge_list();
    let mut out = BTreeMap::new();
    if edges.is_empty() {
        return Ok(out);
    }
    let deg: Vec<usize> = (0..g.n()).map(|v| g.degree(v)).collect();
    let max = deg.iter().copied().max().unwrap_or(0);
    // Edges keyed by the smaller endpoint degree: an edge is among the nodes of degree > k
    // iff its smaller endpoint degree exceeds k.
    let mut by_min = vec![0usize; max + 1];
    let mut hist = vec![0usize; max + 1];
    for &d in &deg {
        hist[d] += 1;
    }
    for &(u, v, _) in &edges {
        by_min[deg[u].min(deg[v])] += 1;
    }
    let (mut nodes_above, mut edges_above) = (g.n(), edges.len());
    for k in 0..=max {
        nodes_above -= hist[k];
        edges_above -= by_min[k];
        if nodes_above <= 1 {
            break;
        }
        out.insert(
            k,
            2.0 * edges_above as f64 / (nodes_above as f64 * (nodes_above - 1) as f64),
        );
    }
    Ok(out)
}

/// Mean degree of each node's neighbors, NetworkX's `average_neighbor_degree`. `source` and
/// `target` select the degrees of directed graphs (`"in"`, `"out"` or `"in+out"`; undirected
/// graphs accept only `"out"`); with `weighted`, neighbor degrees are weighted by the edge
/// weight and divided by the weighted source degree.
pub fn average_neighbor_degree(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    let (src, tgt) = if g.directed {
        (parse_degree(source)?, parse_degree(target)?)
    } else {
        if source != "out" || target != "out" {
            return Err(Error::InvalidArgument(
                "source and target must be \"out\" for undirected graphs".into(),
            ));
        }
        (DegreeKind::Both, DegreeKind::Both)
    };
    let n = g.n();
    let degree = |v| {
        g.tick();
        degree_of(&g, v, tgt, false)
    };
    let tdeg: Vec<f64> = (0..n).map(degree).collect();
    let values = (0..n).map(|v| {
        let d = degree_of(&g, v, src, weighted);
        if d == 0.0 {
            return (v, 0.0);
        }
        let mut sum = 0.0;
        let mut add = |list: &[u32], ws: &[u64]| {
            for (&u, &w) in list.iter().zip(ws) {
                sum += if weighted { w as f64 } else { 1.0 } * tdeg[u as usize];
            }
        };
        if !g.directed {
            add(g.out(v), g.out_w(v));
        } else {
            if matches!(src, DegreeKind::Out | DegreeKind::Both) {
                add(g.out(v), g.out_w(v));
            }
            if matches!(src, DegreeKind::In | DegreeKind::Both) {
                add(g.inc(v), g.inc_w(v));
            }
        }
        (v, sum / d)
    });
    Ok(to_map(&g, values))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DegreeKind {
    In,
    Out,
    Both,
}

pub(crate) fn parse_degree(s: &str) -> Result<DegreeKind> {
    match s {
        "in" => Ok(DegreeKind::In),
        "out" => Ok(DegreeKind::Out),
        "in+out" => Ok(DegreeKind::Both),
        other => Err(Error::InvalidArgument(format!(
            "degree kind must be \"in\", \"out\" or \"in+out\", not {other:?}"
        ))),
    }
}

/// Degree of the given kind, weighted (sum of weights, an undirected self-loop counted twice)
/// or not, exactly.
pub(crate) fn strength_of(g: &Frozen, v: usize, kind: DegreeKind, weighted: bool) -> u128 {
    let sum = |ws: &[u64]| -> u128 {
        if weighted {
            ws.iter().map(|&w| u128::from(w)).sum()
        } else {
            ws.len() as u128
        }
    };
    if !g.directed {
        let base = sum(g.out_w(v));
        return match g.weight(v, v) {
            Some(w) => base + if weighted { u128::from(w) } else { 1 },
            None => base,
        };
    }
    match kind {
        DegreeKind::In => sum(g.inc_w(v)),
        DegreeKind::Out => sum(g.out_w(v)),
        DegreeKind::Both => sum(g.inc_w(v)) + sum(g.out_w(v)),
    }
}

/// [`strength_of`] as the nearest `f64`.
fn degree_of(g: &Frozen, v: usize, kind: DegreeKind, weighted: bool) -> f64 {
    strength_of(g, v, kind, weighted) as f64
}

/// Average degree connectivity `k_nn(k)`: for every source degree `k`, the mean target degree
/// of the neighbors of nodes with degree `k` (NetworkX's `average_degree_connectivity`). Degree
/// kinds as for [`average_neighbor_degree`] (undirected graphs accept only `"in+out"`); as in
/// NetworkX, the neighbors of a directed node for `"in+out"` are its successors.
pub fn average_degree_connectivity(
    snapshot: &Snapshot,
    source: &str,
    target: &str,
    weighted: bool,
) -> Result<BTreeMap<usize, f64>> {
    let g = snapshot.frozen();
    let (src, tgt) = if g.directed {
        (parse_degree(source)?, parse_degree(target)?)
    } else {
        if source != "in+out" || target != "in+out" {
            return Err(Error::InvalidArgument(
                "source and target must be \"in+out\" for undirected graphs".into(),
            ));
        }
        (DegreeKind::Both, DegreeKind::Both)
    };
    let n = g.n();
    let mut sums: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for v in 0..n {
        let k = degree_of(&g, v, src, false) as usize;
        let (list, ws) = if g.directed && src == DegreeKind::In {
            (g.inc(v), g.inc_w(v))
        } else {
            (g.out(v), g.out_w(v))
        };
        let s: f64 = list
            .iter()
            .zip(ws)
            .map(|(&u, &w)| {
                g.tick();
                let d = degree_of(&g, u as usize, tgt, false);
                if weighted { w as f64 * d } else { d }
            })
            .sum();
        let entry = sums.entry(k).or_insert((0.0, 0.0));
        entry.0 += s;
        entry.1 += degree_of(&g, v, src, weighted);
    }
    Ok(sums
        .into_iter()
        .map(|(k, (s, norm))| (k, if norm == 0.0 { s } else { s / norm }))
        .collect())
}
