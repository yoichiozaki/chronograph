//! Graph statistics and properties: density, degree histogram, assortativity, reciprocity,
//! regularity, completeness and self-loops.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use super::clustering::{DegreeKind, parse_degree, strength_of};
use super::frozen::Frozen;
use super::operators::{complement_edges, missing_pairs};
use super::portable::{exponent, pow2};
use super::{NodeMap, check_memory, require_directed, require_nodes, to_ids, to_map};
use crate::bigint::{BigInt, ratio_to_f64};
use crate::cancel::Large;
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

/// Pearson correlation of the pairs `(xs[i], ys[i])`, NaN when undefined (no pairs or zero
/// variance). Every coordinate is given by its differences from its first value.
///
/// These differences have to be taken before anything is rounded, or a large common offset hides
/// what distinguishes the values. After that no offset does harm: the first value is 0 and
/// another one the largest magnitude `D`, so the squared deviations add up to at least `D^2 / 2`,
/// and rounding errors relative to `D` remain small relative to them. A coordinate whose
/// differences are all 0 has zero variance.
///
/// The coefficient is invariant under positive scaling, so each coordinate is scaled by the power
/// of two of its largest magnitude: exact, and it keeps the squares and their product far from
/// overflow and underflow. The result is clamped to `[-1, 1]`.
fn pearson(xs: &[f64], ys: &[f64]) -> f64 {
    let top = |values: &[f64]| values.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    let (dx, dy) = (top(xs), top(ys));
    if dx == 0.0 || dy == 0.0 {
        return f64::NAN;
    }
    let (kx, ky) = (pow2_scale(dx), pow2_scale(dy));
    let n = xs.len() as f64;
    let mean = |values: &[f64], k: f64| values.iter().map(|x| x * k).sum::<f64>() / n;
    let (mx, my) = (mean(xs, kx), mean(ys, ky));
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in xs.iter().zip(ys) {
        let (dx, dy) = (x * kx - mx, y * ky - my);
        sxy += dx * dy;
        sxx += dx * dx;
        syy += dy * dy;
    }
    (sxy / (sxx * syy).sqrt()).clamp(-1.0, 1.0)
}

/// The power of two `2^-e` that scales a finite `top > 0` with binary exponent `e` into
/// `[1, 2)`, or as close as a normal power of two allows.
pub(super) fn pow2_scale(top: f64) -> f64 {
    pow2(-exponent(top).clamp(-1022, 1022))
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
    // Exact sums and differences: distinct degrees can be equal as floats.
    let degrees = |kind: DegreeKind| -> Vec<u128> {
        (0..g.n())
            .map(|v| strength_of(&g, v, kind, weighted))
            .collect()
    };
    let (dx, dy) = (degrees(kx), degrees(ky));
    let Some((u0, v0)) = arcs(&g).next() else {
        return Ok(f64::NAN);
    };
    let difference = |d: u128, first: u128| (d as i128 - first as i128) as f64;
    let xs: Vec<f64> = arcs(&g).map(|(u, _)| difference(dx[u], dx[u0])).collect();
    let ys: Vec<f64> = arcs(&g).map(|(_, v)| difference(dy[v], dy[v0])).collect();
    Ok(pearson(&xs, &ys))
}

/// Numeric assortativity: the Pearson correlation of `value(u)` and `value(v)` over the edges
/// (arcs as for [`degree_assortativity_coefficient`]) whose endpoints both have a value.
pub fn numeric_assortativity_coefficient(
    snapshot: &Snapshot,
    value: impl Fn(&str) -> Option<f64>,
) -> f64 {
    let g = snapshot.frozen();
    let values: Vec<Option<f64>> = g.ids.iter().map(|id| value(id)).collect();
    let (mut xs, mut ys): (Vec<f64>, Vec<f64>) = arcs(&g)
        .filter_map(|(u, v)| Some((values[u]?, values[v]?)))
        .unzip();
    subtract_first(&mut xs);
    subtract_first(&mut ys);
    pearson(&xs, &ys)
}

/// Numeric assortativity of integer measurements, subtracting the first source and
/// the first target separately before rounding either difference.
pub fn integer_assortativity_coefficient(
    snapshot: &Snapshot,
    values: &HashMap<String, BigInt>,
) -> f64 {
    let g = snapshot.frozen();
    let data: Vec<_> = g.ids.iter().map(|id| values.get(id.as_ref())).collect();
    let pairs = || arcs(&g).filter_map(|(u, v)| Some((data[u]?, data[v]?)));
    let Some((x0, y0)) = pairs().next() else {
        return f64::NAN;
    };
    // A large offset or a much larger range on the other axis must not erase small differences.
    let differences = || pairs().map(|(x, y)| (x - x0, y - y0));
    let (bx, by) = differences().fold((0, 0), |(bx, by), (x, y)| {
        (bx.max(x.bits()), by.max(y.bits()))
    });
    let scale = |bits: u64| BigInt::one().shl(bits.saturating_sub(1022));
    let (sx, sy) = (scale(bx), scale(by));
    let (xs, ys): (Vec<_>, Vec<_>) = differences()
        .map(|(x, y)| (ratio_to_f64(&x, &sx), ratio_to_f64(&y, &sy)))
        .unzip();
    pearson(&xs, &ys)
}

/// Replaces every value by its difference from the first one, or by half of that where the
/// difference of two finite values could overflow.
fn subtract_first(values: &mut [f64]) {
    let Some(&first) = values.first() else {
        return;
    };
    let half = if values.iter().any(|x| x.abs() > f64::MAX / 2.0) {
        0.5
    } else {
        1.0
    };
    for x in values {
        *x = *x * half - first * half;
    }
}

/// Attribute assortativity (Newman): `(sum_i e_ii - sum_i a_i b_i) / (1 - sum_i a_i b_i)` over
/// the categorical labels at the ends of the edges whose endpoints both have a label. NaN if
/// undefined. Only the diagonal and the two marginals of the mixing matrix are needed, so they
/// are counted directly: `O(n + m)` time and `O(k)` space for `k` labels. Numerator and
/// denominator are exact integers, so nothing cancels where nearly all labels agree.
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
    let (mut from, mut to) = (vec![0i128; k], vec![0i128; k]);
    let (mut same, mut total) = (0i128, 0i128);
    for (u, v) in arcs(&g) {
        if let (Some(a), Some(b)) = (labels[u], labels[v]) {
            from[a] += 1;
            to[b] += 1;
            same += i128::from(a == b);
            total += 1;
        }
    }
    // Both sides of the fraction times `total^2`; 0 / 0 is NaN.
    let joint: i128 = from.iter().zip(&to).map(|(a, b)| a * b).sum();
    (total * same - joint) as f64 / (total * total - joint) as f64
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
/// if directed), in ID order. `LimitExceeded` if there is no memory for so many.
pub fn non_edges(snapshot: &Snapshot) -> Result<Vec<(Arc<str>, Arc<str>)>> {
    let g = snapshot.frozen();
    let count = complement_edges(&g);
    check_memory(
        count * size_of::<(Arc<str>, Arc<str>)>() as u128,
        format_args!("a list of the {count} pairs without an edge"),
    )?;
    let mut out = Large::new(Vec::with_capacity(count as usize));
    for (u, v) in missing_pairs(&g) {
        out.push((g.id(u), g.id(v)));
    }
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;
    use crate::rational::Rational;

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
                (got - want).abs() <= 1e-12 || (got.is_nan() && want.is_nan()),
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
        // All but the first node of a path share a label. With t arcs the fraction is
        // (t (t - 2) - (t - 1)^2 - 1) / (t^2 - (t - 1)^2 - 1) = -1 / (t - 1).
        let path: Vec<(&str, &str)> = names.windows(2).map(|p| (&*p[0], &*p[1])).collect();
        let r =
            attribute_assortativity_coefficient(&snapshot(false, &path), |v| Some(v == names[0]));
        assert_eq!(r, -1.0 / (2 * path.len() - 1) as f64);
    }

    /// The correlation of exact pairs: every moment is a rational number.
    fn exact_correlation(pairs: &[(Rational, Rational)]) -> f64 {
        let zero = Rational::zero;
        let sum = |f: &dyn Fn(&(Rational, Rational)) -> Rational| {
            pairs.iter().fold(zero(), |s, p| &s + &f(p))
        };
        let n = Rational::from(pairs.len());
        let (sx, sy) = (sum(&|p| p.0.clone()), sum(&|p| p.1.clone()));
        let covariance = &(&n * &sum(&|p| &p.0 * &p.1)) - &(&sx * &sy);
        let vx = &(&n * &sum(&|p| &p.0 * &p.0)) - &(&sx * &sx);
        let vy = &(&n * &sum(&|p| &p.1 * &p.1)) - &(&sy * &sy);
        let variances = &vx * &vy;
        if variances.is_zero() {
            return f64::NAN;
        }
        let r = (&(&covariance * &covariance) / &variances).to_f64().sqrt();
        if covariance.is_negative() { -r } else { r }
    }

    fn assert_correlation(got: f64, pairs: &[(Rational, Rational)], what: &str) {
        let want = exact_correlation(pairs);
        assert!(
            (got - want).abs() <= 1e-14 || (got.is_nan() && want.is_nan()),
            "{what}: {got} vs {want}"
        );
    }

    #[test]
    fn integer_assortativity_scales_only_differences_on_the_same_axis() {
        let edge = snapshot(false, &[("a", "b")]);
        let arcs = snapshot(true, &[("a", "c"), ("b", "d")]);
        let n = BigInt::one().shl(2200);
        let values = HashMap::from([("a".into(), n.clone()), ("b".into(), &n + &BigInt::one())]);
        assert_eq!(integer_assortativity_coefficient(&edge, &values), -1.0);
        let values = HashMap::from([
            ("a".into(), BigInt::from(0i64)),
            ("b".into(), BigInt::one()),
            ("c".into(), BigInt::from(0i64)),
            ("d".into(), n),
        ]);
        assert_eq!(integer_assortativity_coefficient(&arcs, &values), 1.0);
        assert_eq!(integer_assortativity_coefficient(&edge, &values), -1.0);
    }

    /// Values with a large common offset were once rounded before they were centered: two adjacent
    /// floats at the ends of an edge gave 0 instead of -1.
    #[test]
    fn numeric_assortativity_does_not_depend_on_a_common_offset() {
        let edge = snapshot(false, &[("a", "b")]);
        for x in [
            0.0f64,
            1.0,
            1e-300,
            5e-324,
            2f64.powi(53),
            1e18,
            1e300,
            f64::MAX,
        ] {
            for y in [x.next_up(), x.next_down(), -x, 1.5 * x, 0.0] {
                if x != y && y.is_finite() {
                    let ends = |v: &str| Some(if v == "a" { x } else { y });
                    let r = numeric_assortativity_coefficient(&edge, ends);
                    assert_eq!(r, -1.0, "{x:e} {y:e}");
                }
            }
        }
        // Small graphs whose values share an offset, against exact moments.
        let mut rng = super::super::rng::Rng::new(309);
        for round in 0..600 {
            let directed = round % 2 == 0;
            let n = 2 + rng.below(6) as usize;
            let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let offset = [0.0, 1.0, -3e15, 2f64.powi(60), -1e300, 1e-310][rng.below(6) as usize];
            let step = [offset.abs().next_up() - offset.abs(), 1.0, 1e-200][rng.below(3) as usize];
            let values: Vec<f64> = (0..n)
                .map(|_| offset + step * rng.below(9) as f64)
                .collect();
            let mut edges = Vec::new();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    if rng.below(2) == 0 {
                        edges.push((names[u].as_str(), names[v].as_str()));
                    }
                }
            }
            if edges.is_empty() {
                continue;
            }
            let s = snapshot(directed, &edges);
            let at = |v: &str| values[v.parse::<usize>().unwrap()];
            let exact = |v: usize| Rational::from_f64(at(&s.frozen().ids[v])).unwrap();
            let pairs: Vec<_> = arcs(&s.frozen())
                .map(|(u, v)| (exact(u), exact(v)))
                .collect();
            let got = numeric_assortativity_coefficient(&s, |v| Some(at(v)));
            assert_correlation(got, &pairs, &format!("round {round}: {values:?}"));
        }
    }

    /// Weighted degrees are sums of `u64` weights: beyond the 53 bits of a float, distinct ones were
    /// once equal, which left the coefficient undefined.
    #[test]
    fn weighted_degree_assortativity_tells_large_degrees_apart() {
        for w in [1, 1 << 53, 1 << 63, u64::MAX - 1] {
            // Arcs of strength w and w + 1 at both ends.
            let mut g = Graph::directed();
            g.add_nodes(["a", "b", "c", "d"]).unwrap();
            g.add_edges([("a", "b", w), ("c", "d", w + 1)]).unwrap();
            let r = degree_assortativity_coefficient(&g.commit("two"), "out", "in", true).unwrap();
            assert_eq!(r, 1.0, "{w}");
            // Equal strengths have no variance, whatever they are made of.
            let mut g = Graph::directed();
            g.add_nodes(["a", "b", "c", "d"]).unwrap();
            g.add_edges([("a", "c", w), ("a", "d", 5), ("b", "c", 5), ("b", "d", w)])
                .unwrap();
            let r = degree_assortativity_coefficient(&g.commit("equal"), "out", "in", true);
            assert!(r.unwrap().is_nan(), "{w}");
        }
        let mut rng = super::super::rng::Rng::new(310);
        for round in 0..600 {
            let directed = round % 2 == 0;
            let n = 2 + rng.below(5) as usize;
            let names: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let mut g = Graph::new(directed);
            g.add_nodes(names.iter().map(String::as_str)).unwrap();
            let (mut out, mut into) = (vec![0u128; n], vec![0u128; n]);
            let mut ends = Vec::new();
            for u in 0..n {
                for v in if directed { 0 } else { u }..n {
                    if rng.below(2) == 0 {
                        let w = u64::MAX - rng.below(4);
                        g.add_edge(&names[u], &names[v], w).unwrap();
                        out[u] += u128::from(w);
                        into[v] += u128::from(w);
                        ends.push((u, v));
                        if !directed && u != v {
                            ends.push((v, u));
                        }
                    }
                }
            }
            if !directed {
                // A self-loop counts twice.
                for v in 0..n {
                    out[v] += into[v];
                }
                into.clone_from(&out);
            }
            let pairs: Vec<_> = ends
                .iter()
                .map(|&(u, v)| (Rational::from(out[u]), Rational::from(into[v])))
                .collect();
            let got = degree_assortativity_coefficient(&g.commit("random"), "out", "in", true);
            assert_correlation(got.unwrap(), &pairs, &format!("round {round}"));
        }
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

    /// Subnormal numbers and the largest ones get the nearest normal power of two.
    #[test]
    fn scales_are_exact_powers_of_two() {
        for (top, want) in [
            (f64::from_bits(1), 1022),
            (f64::MIN_POSITIVE, 1022),
            (2f64.powi(-1021), 1021),
            (0.75, 1),
            (1.0, 0),
            (3.0, -1),
            (2f64.powi(1022), -1022),
            (f64::MAX, -1022),
        ] {
            assert_eq!(
                pow2_scale(top).to_bits(),
                2f64.powi(want).to_bits(),
                "{top:e}"
            );
        }
    }
}
