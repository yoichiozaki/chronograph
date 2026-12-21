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
///
/// A coordinate whose values are all equal has zero variance, however its mean rounds. The
/// coefficient is invariant under positive scaling, so each coordinate is first scaled by the
/// power of two of its largest magnitude: exact, and it keeps the squares and their product
/// far from overflow and underflow. The result is clamped to `[-1, 1]`.
fn pearson(pairs: &[(f64, f64)]) -> f64 {
    let Some(&(x0, y0)) = pairs.first() else {
        return f64::NAN;
    };
    if pairs.iter().all(|p| p.0 == x0) || pairs.iter().all(|p| p.1 == y0) {
        return f64::NAN;
    }
    let scale = |top: f64| {
        if top > 0.0 && top.is_finite() {
            pow2_scale(top)
        } else {
            1.0
        }
    };
    let (kx, ky) = (
        scale(pairs.iter().fold(0.0f64, |m, p| m.max(p.0.abs()))),
        scale(pairs.iter().fold(0.0f64, |m, p| m.max(p.1.abs()))),
    );
    let n = pairs.len() as f64;
    let (mx, my) = (
        pairs.iter().map(|p| p.0 * kx).sum::<f64>() / n,
        pairs.iter().map(|p| p.1 * ky).sum::<f64>() / n,
    );
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for &(x, y) in pairs {
        let (dx, dy) = (x * kx - mx, y * ky - my);
        sxy += dx * dy;
        sxx += dx * dx;
        syy += dy * dy;
    }
    (sxy / (sxx * syy).sqrt()).clamp(-1.0, 1.0)
}

/// The power of two `2^-e` that scales a finite `top > 0` with binary exponent `e` into
/// `[1, 2)`, or as close as a normal power of two allows.
fn pow2_scale(top: f64) -> f64 {
    let bits = top.to_bits();
    let e = match ((bits >> 52) & 0x7ff) as i64 {
        0 => -1011 - i64::from((bits & ((1 << 52) - 1)).leading_zeros()),
        e => e - 1023,
    };
    f64::from_bits(((1023 - e.clamp(-1022, 1022)) as u64) << 52)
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
/// undefined. Only the diagonal and the two marginals of the mixing matrix are needed, so they
/// are counted directly: `O(n + m)` time and `O(k)` space for `k` labels.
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
    let (mut from, mut to) = (vec![0u64; k], vec![0u64; k]);
    let (mut same, mut total) = (0u64, 0u64);
    for (u, v) in arcs(&g) {
        if let (Some(a), Some(b)) = (labels[u], labels[v]) {
            from[a] += 1;
            to[b] += 1;
            same += u64::from(a == b);
            total += 1;
        }
    }
    if total == 0 {
        return f64::NAN;
    }
    let total = total as f64;
    let trace = same as f64 / total;
    let ab: f64 = (0..k)
        .map(|i| (from[i] as f64 / total) * (to[i] as f64 / total))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;

    fn snapshot(directed: bool, edges: &[(&str, &str)]) -> Snapshot {
        let mut g = Graph::new(directed);
        let mut names: Vec<&str> = edges.iter().flat_map(|&(u, v)| [u, v]).collect();
        names.sort_unstable();
        names.dedup();
        g.add_nodes(names).unwrap();
        g.add_edges(edges.iter().map(|&(u, v)| (u, v, 1))).unwrap();
        g.commit("test")
    }

    #[test]
    fn attribute_assortativity_counts_marginals_without_a_matrix() {
        // The former dense mixing matrix, as the reference.
        fn dense(s: &Snapshot, label: &dyn Fn(&str) -> Option<usize>) -> f64 {
            let g = s.frozen();
            let labels: Vec<Option<usize>> = g.ids.iter().map(|id| label(id)).collect();
            let k = labels.iter().flatten().max().map_or(0, |&m| m + 1);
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
        let mut rng = super::super::rng::Rng::new(52);
        for round in 0..300 {
            let directed = round % 2 == 0;
            let n = 1 + rng.below(8) as usize;
            let names: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    if rng.below(3) == 0 {
                        edges.push((names[u].as_str(), names[v].as_str()));
                    }
                }
            }
            let mut g = Graph::new(directed);
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            g.add_edges(edges.iter().map(|&(u, v)| (u, v, 1))).unwrap();
            let s = g.commit("labels");
            // Labels in first-appearance order by ID, some nodes unlabeled.
            let raw: Vec<Option<u64>> = (0..n)
                .map(|_| (rng.below(4) != 0).then(|| rng.below(3)))
                .collect();
            let mut order = Vec::new();
            for l in raw.iter().flatten() {
                if !order.contains(l) {
                    order.push(*l);
                }
            }
            let at = |v: &str| raw[v[1..].parse::<usize>().unwrap()];
            let got = attribute_assortativity_coefficient(&s, at);
            let want = dense(&s, &|v| {
                at(v).map(|l| order.iter().position(|&x| x == l).unwrap())
            });
            assert!(
                got == want || (got.is_nan() && want.is_nan()),
                "{got} vs {want}"
            );
        }
        // Many distinct labels on a sparse graph: linear, not quadratic, storage.
        let n = 50_000;
        let names: Vec<String> = (0..n).map(|i| format!("{i:05}")).collect();
        let mut g = Graph::undirected();
        g.add_nodes(names.iter().map(String::as_str)).unwrap();
        g.add_edges([("00000", "00001", 1), ("00002", "00003", 1)])
            .unwrap();
        let s = g.commit("sparse");
        let r = attribute_assortativity_coefficient(&s, |v| Some(v.to_string()));
        assert!((r - (-1.0 / 3.0)).abs() < 1e-12, "{r}");
    }

    #[test]
    fn numeric_assortativity_is_scale_free_and_nan_for_constants() {
        let triangle = snapshot(true, &[("a", "b"), ("b", "c"), ("c", "a")]);
        for c in [0.1, 1e300, -3.0, 0.0] {
            assert!(numeric_assortativity_coefficient(&triangle, |_| Some(c)).is_nan());
        }
        let pair = snapshot(true, &[("a", "b"), ("b", "a")]);
        for x in [1.0, 1e100, 1e-100, 1e300, 1e-310, f64::MAX] {
            let r =
                numeric_assortativity_coefficient(&pair, |v| Some(if v == "a" { x } else { -x }));
            assert_eq!(r, -1.0, "{x}");
        }
        // Translation and rescaling leave the coefficient unchanged (up to rounding).
        let path = snapshot(false, &[("a", "b"), ("b", "c"), ("c", "d"), ("a", "c")]);
        let base = |v: &str| (v.as_bytes()[0] - b'a') as f64;
        let r = numeric_assortativity_coefficient(&path, |v| Some(base(v)));
        assert!(r.is_finite() && (-1.0..=1.0).contains(&r));
        for (scale, shift) in [(1e150, 0.0), (1e-150, 0.0), (2.0, 1e3), (1e-300, 1e-300)] {
            let s = numeric_assortativity_coefficient(&path, |v| Some(base(v) * scale + shift));
            assert!((s - r).abs() <= 1e-9, "{scale} {shift}: {s} vs {r}");
        }
    }
}
