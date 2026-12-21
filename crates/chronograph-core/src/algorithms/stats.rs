//! Graph statistics and properties: density, degree histogram, assortativity, reciprocity,
//! regularity, completeness and self-loops.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use super::clustering::{DegreeKind, degree_of, parse_degree};
use super::frozen::Frozen;
use super::{NodeMap, require_directed, require_nodes, to_ids, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Edge density: `m / (n (n - 1))`, doubled if undirected (self-loops count as edges); 0 for
/// fewer than two nodes or no edges.
pub fn density(snapshot: &Snapshot) -> f64 {
    let g = snapshot.frozen();
    let (n, m) = (g.n() as f64, g.edges as f64);
    if m == 0.0 || n <= 1.0 {
        return 0.0;
    }
    let d = m / (n * (n - 1.0));
    if g.directed { d } else { 2.0 * d }
}

/// `histogram[d]` = number of nodes of degree `d` (degrees as in the module conventions).
pub fn degree_histogram(snapshot: &Snapshot) -> Vec<usize> {
    let g = snapshot.frozen();
    let mut hist = Vec::new();
    for v in 0..g.n() {
        let d = g.degree(v);
        if hist.len() <= d {
            hist.resize(d + 1, 0);
        }
        hist[d] += 1;
    }
    hist
}

/// Pearson correlation of the pairs, NaN when undefined (no pairs or zero variance).
fn pearson(pairs: &[(f64, f64)]) -> f64 {
    let n = pairs.len() as f64;
    if pairs.is_empty() {
        return f64::NAN;
    }
    let (mx, my) = (
        pairs.iter().map(|p| p.0).sum::<f64>() / n,
        pairs.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for &(x, y) in pairs {
        sxy += (x - mx) * (y - my);
        sxx += (x - mx) * (x - mx);
        syy += (y - my) * (y - my);
    }
    sxy / (sxx * syy).sqrt()
}

/// The arcs whose endpoint values an assortativity coefficient correlates: every arc of a
/// directed graph, both orientations of every undirected edge (a self-loop once).
fn arcs(g: &Frozen) -> impl Iterator<Item = (usize, usize)> + '_ {
    (0..g.n()).flat_map(move |u| g.out(u).iter().map(move |&v| (u, v as usize)))
}

/// Degree assortativity (Newman): the Pearson correlation of the degrees at the two ends of
/// every edge. For directed graphs `x` and `y` choose the source and target degrees (`"in"` or
/// `"out"`); weighted degrees when `weighted`. NaN if undefined.
pub fn degree_assortativity_coefficient(
    snapshot: &Snapshot,
    x: &str,
    y: &str,
    weighted: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    let (kx, ky) = if g.directed {
        let (a, b) = (parse_degree(x)?, parse_degree(y)?);
        if a == DegreeKind::Both || b == DegreeKind::Both {
            return Err(Error::InvalidArgument(
                "x and y must be \"in\" or \"out\"".into(),
            ));
        }
        (a, b)
    } else {
        (DegreeKind::Both, DegreeKind::Both)
    };
    let dx: Vec<f64> = (0..g.n()).map(|v| degree_of(&g, v, kx, weighted)).collect();
    let dy: Vec<f64> = (0..g.n()).map(|v| degree_of(&g, v, ky, weighted)).collect();
    let pairs: Vec<(f64, f64)> = arcs(&g).map(|(u, v)| (dx[u], dy[v])).collect();
    Ok(pearson(&pairs))
}

/// Numeric assortativity: the Pearson correlation of `value(u)` and `value(v)` over the edges
/// (arcs as for [`degree_assortativity_coefficient`]) whose endpoints both have a value.
pub fn numeric_assortativity_coefficient(
    snapshot: &Snapshot,
    value: impl Fn(&str) -> Option<f64>,
) -> f64 {
    let g = snapshot.frozen();
    let values: Vec<Option<f64>> = g.ids.iter().map(|id| value(id)).collect();
    let pairs: Vec<(f64, f64)> = arcs(&g)
        .filter_map(|(u, v)| Some((values[u]?, values[v]?)))
        .collect();
    pearson(&pairs)
}

/// Attribute assortativity (Newman): `(sum_i e_ii - sum_i a_i b_i) / (1 - sum_i a_i b_i)` over
/// the categorical labels at the ends of the edges whose endpoints both have a label. NaN if
/// undefined.
pub fn attribute_assortativity_coefficient<L: Eq + Hash>(
    snapshot: &Snapshot,
    label: impl Fn(&str) -> Option<L>,
) -> f64 {
    let g = snapshot.frozen();
    let mut index: HashMap<L, usize> = HashMap::new();
    let labels: Vec<Option<usize>> = g
        .ids
        .iter()
        .map(|id| {
            label(id).map(|l| {
                let next = index.len();
                *index.entry(l).or_insert(next)
            })
        })
        .collect();
    let k = index.len();
    let mut mix = vec![0.0f64; k * k];
    let mut total = 0.0;
    for (u, v) in arcs(&g) {
        if let (Some(a), Some(b)) = (labels[u], labels[v]) {
            mix[a * k + b] += 1.0;
            total += 1.0;
        }
    }
    if total == 0.0 {
        return f64::NAN;
    }
    let trace: f64 = (0..k).map(|i| mix[i * k + i]).sum::<f64>() / total;
    let ab: f64 = (0..k)
        .map(|i| {
            let row: f64 = (0..k).map(|j| mix[i * k + j]).sum::<f64>() / total;
            let col: f64 = (0..k).map(|j| mix[j * k + i]).sum::<f64>() / total;
            row * col
        })
        .sum();
    (trace - ab) / (1.0 - ab)
}

/// Overall reciprocity of a directed graph: the fraction of arcs whose reverse arc also exists
/// (self-loops are never reciprocated). `InvalidArgument` without edges.
pub fn overall_reciprocity(snapshot: &Snapshot) -> Result<f64> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    if g.edges == 0 {
        return Err(Error::InvalidArgument(
            "reciprocity is not defined for graphs without edges".into(),
        ));
    }
    let mutual = (0..g.n())
        .flat_map(|u| g.out(u).iter().map(move |&v| (u, v as usize)))
        .filter(|&(u, v)| u != v && g.has_edge(v, u))
        .count();
    Ok(mutual as f64 / g.edges as f64)
}

/// Reciprocity of every node of a directed graph: `2 |pred ∩ succ| / (|pred| + |succ|)`, `None`
/// for a node without edges. As in NetworkX, a self-loop counts as a reciprocated pair.
pub fn reciprocity(snapshot: &Snapshot) -> Result<NodeMap<Option<f64>>> {
    let g = snapshot.frozen();
    require_directed(&g)?;
    Ok(to_map(
        &g,
        (0..g.n()).map(|v| {
            let (p, s) = (g.inc(v), g.out(v));
            let total = p.len() + s.len();
            if total == 0 {
                return (v, None);
            }
            let both = p.iter().filter(|x| s.binary_search(x).is_ok()).count();
            (v, Some(2.0 * both as f64 / total as f64))
        }),
    ))
}

/// Whether every node has the same degree (in- and out-degree separately if directed).
/// `InvalidArgument` without nodes.
pub fn is_regular(snapshot: &Snapshot) -> Result<bool> {
    let g = snapshot.frozen();
    require_nodes(&g, "regularity")?;
    if g.directed {
        let (i0, o0) = (g.inc(0).len(), g.out(0).len());
        Ok((0..g.n()).all(|v| g.inc(v).len() == i0 && g.out(v).len() == o0))
    } else {
        let d0 = g.degree(0);
        Ok((0..g.n()).all(|v| g.degree(v) == d0))
    }
}

/// Whether every node of an undirected graph has degree `k`.
pub fn is_k_regular(snapshot: &Snapshot, k: usize) -> Result<bool> {
    let g = snapshot.frozen();
    super::require_undirected(&g)?;
    Ok((0..g.n()).all(|v| g.degree(v) == k))
}

/// Whether every pair of distinct nodes is adjacent (in both directions if directed);
/// self-loops are irrelevant. True for graphs with fewer than two nodes.
pub fn is_complete(snapshot: &Snapshot) -> bool {
    let g = snapshot.frozen();
    let n = g.n();
    (0..n).all(|v| {
        let others = g.out(v).len() - usize::from(g.has_self_loop(v));
        others == n - 1
    })
}

/// Whether the graph has no edges.
pub fn is_empty(snapshot: &Snapshot) -> bool {
    snapshot.frozen().edges == 0
}

/// Number of self-loops.
pub fn number_of_selfloops(snapshot: &Snapshot) -> usize {
    let g = snapshot.frozen();
    (0..g.n()).filter(|&v| g.has_self_loop(v)).count()
}

/// Nodes with a self-loop, sorted.
pub fn nodes_with_selfloops(snapshot: &Snapshot) -> Vec<Arc<str>> {
    let g = snapshot.frozen();
    to_ids(&g, (0..g.n()).filter(|&v| g.has_self_loop(v)))
}

/// Pairs of distinct nodes that are not adjacent (`u < v` if undirected, every ordered pair
/// if directed), in ID order.
pub fn non_edges(snapshot: &Snapshot) -> Vec<(Arc<str>, Arc<str>)> {
    let g = snapshot.frozen();
    let mut out = Vec::new();
    for u in 0..g.n() {
        let start = if g.directed { 0 } else { u + 1 };
        for v in start..g.n() {
            if u != v && !g.has_edge(u, v) {
                out.push((g.id(u), g.id(v)));
            }
        }
    }
    out
}
