//! Spectral graph theory on dense matrices: Laplacian, normalized Laplacian and adjacency
//! spectra, algebraic connectivity and Fiedler vectors, spectral ordering, the Estrada index,
//! subgraph centrality, communicability, resistance distances, the effective graph resistance
//! and Kemeny's constant.
//!
//! Undirected graphs only. Eigen-decompositions use Householder tridiagonalization followed by
//! the implicit QL algorithm (`O(n^3)` time, `O(n^2)` memory; ported from the public-domain
//! JAMA translation of EISPACK's `tred2`/`tql2`), so these functions suit graphs with up to a
//! few thousand nodes. With `weighted`, edge weights are strengths (resistances for the
//! resistance-based measures, whose conductances are their inverses).

use std::sync::Arc;

use super::components::weak_components;
use super::frozen::Frozen;
use super::{NodeMap, not_connected, require_nodes, require_undirected, to_ids, to_map};
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Eigenvalues (ascending) and eigenvectors (column `i` of the returned row-major `n x n`
/// matrix belongs to eigenvalue `i`) of a symmetric matrix given in row-major order.
pub(crate) fn symmetric_eigen(a: &[f64], n: usize) -> (Vec<f64>, Vec<f64>) {
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut v = a.to_vec();
    let mut d = vec![0.0f64; n];
    let mut e = vec![0.0f64; n];
    let idx = |r: usize, c: usize| r * n + c;
    // Householder reduction to tridiagonal form (tred2).
    for j in 0..n {
        d[j] = v[idx(n - 1, j)];
    }
    for i in (1..n).rev() {
        let mut scale = 0.0;
        let mut h = 0.0;
        for k in 0..i {
            scale += d[k].abs();
        }
        if scale == 0.0 {
            e[i] = d[i - 1];
            for j in 0..i {
                d[j] = v[idx(i - 1, j)];
                v[idx(i, j)] = 0.0;
                v[idx(j, i)] = 0.0;
            }
        } else {
            for k in 0..i {
                d[k] /= scale;
                h += d[k] * d[k];
            }
            let mut f = d[i - 1];
            let mut g = h.sqrt();
            if f > 0.0 {
                g = -g;
            }
            e[i] = scale * g;
            h -= f * g;
            d[i - 1] = f - g;
            for item in e.iter_mut().take(i) {
                *item = 0.0;
            }
            for j in 0..i {
                f = d[j];
                v[idx(j, i)] = f;
                g = e[j] + v[idx(j, j)] * f;
                for k in j + 1..i {
                    g += v[idx(k, j)] * d[k];
                    e[k] += v[idx(k, j)] * f;
                }
                e[j] = g;
            }
            f = 0.0;
            for j in 0..i {
                e[j] /= h;
                f += e[j] * d[j];
            }
            let hh = f / (h + h);
            for j in 0..i {
                e[j] -= hh * d[j];
            }
            for j in 0..i {
                f = d[j];
                g = e[j];
                for k in j..i {
                    v[idx(k, j)] -= f * e[k] + g * d[k];
                }
                d[j] = v[idx(i - 1, j)];
                v[idx(i, j)] = 0.0;
            }
        }
        d[i] = h;
    }
    for i in 0..n - 1 {
        v[idx(n - 1, i)] = v[idx(i, i)];
        v[idx(i, i)] = 1.0;
        let h = d[i + 1];
        if h != 0.0 {
            for k in 0..=i {
                d[k] = v[idx(k, i + 1)] / h;
            }
            for j in 0..=i {
                let mut g = 0.0;
                for k in 0..=i {
                    g += v[idx(k, i + 1)] * v[idx(k, j)];
                }
                for k in 0..=i {
                    v[idx(k, j)] -= g * d[k];
                }
            }
        }
        for k in 0..=i {
            v[idx(k, i + 1)] = 0.0;
        }
    }
    for j in 0..n {
        d[j] = v[idx(n - 1, j)];
        v[idx(n - 1, j)] = 0.0;
    }
    v[idx(n - 1, n - 1)] = 1.0;
    e[0] = 0.0;
    // Symmetric tridiagonal QL algorithm (tql2).
    for i in 1..n {
        e[i - 1] = e[i];
    }
    e[n - 1] = 0.0;
    let mut f = 0.0;
    let mut tst1 = 0.0f64;
    let eps = f64::EPSILON;
    for l in 0..n {
        tst1 = tst1.max(d[l].abs() + e[l].abs());
        let mut m = l;
        while m < n {
            if e[m].abs() <= eps * tst1 {
                break;
            }
            m += 1;
        }
        if m > l {
            let mut iterations = 0;
            loop {
                iterations += 1;
                let mut g = d[l];
                let mut p = (d[l + 1] - g) / (2.0 * e[l]);
                let mut r = p.hypot(1.0);
                if p < 0.0 {
                    r = -r;
                }
                d[l] = e[l] / (p + r);
                d[l + 1] = e[l] * (p + r);
                let dl1 = d[l + 1];
                let mut h = g - d[l];
                for item in d.iter_mut().skip(l + 2) {
                    *item -= h;
                }
                f += h;
                p = d[m];
                let mut c = 1.0;
                let mut c2 = c;
                let mut c3 = c;
                let el1 = e[l + 1];
                let mut s = 0.0;
                let mut s2 = 0.0;
                for i in (l..m).rev() {
                    c3 = c2;
                    c2 = c;
                    s2 = s;
                    g = c * e[i];
                    h = c * p;
                    r = p.hypot(e[i]);
                    e[i + 1] = s * r;
                    s = e[i] / r;
                    c = p / r;
                    p = c * d[i] - s * g;
                    d[i + 1] = h + s * (c * g + s * d[i]);
                    for k in 0..n {
                        h = v[idx(k, i + 1)];
                        v[idx(k, i + 1)] = s * v[idx(k, i)] + c * h;
                        v[idx(k, i)] = c * v[idx(k, i)] - s * h;
                    }
                }
                p = -s * s2 * c3 * el1 * e[l] / dl1;
                e[l] = s * p;
                d[l] = c * p;
                if e[l].abs() <= eps * tst1 || iterations > 200 {
                    break;
                }
            }
        }
        d[l] += f;
        e[l] = 0.0;
    }
    // Sort ascending with eigenvectors.
    for i in 0..n.saturating_sub(1) {
        let mut k = i;
        let mut p = d[i];
        for (j, &x) in d.iter().enumerate().skip(i + 1) {
            if x < p {
                k = j;
                p = x;
            }
        }
        if k != i {
            d[k] = d[i];
            d[i] = p;
            for j in 0..n {
                v.swap(idx(j, i), idx(j, k));
            }
        }
    }
    (d, v)
}

fn weight(weighted: bool, w: u64) -> f64 {
    if weighted { w as f64 } else { 1.0 }
}

/// Dense adjacency (self-loops on the diagonal) of an undirected graph.
fn adjacency(g: &Frozen, weighted: bool) -> Vec<f64> {
    let n = g.n();
    let mut a = vec![0.0; n * n];
    for (u, v, w) in g.edge_list() {
        let x = weight(weighted, w);
        a[u * n + v] = x;
        a[v * n + u] = x;
    }
    a
}

/// Laplacian `D - A` (self-loops cancel) or the normalized `D^-1/2 (D - A) D^-1/2` with `D`
/// the row sums of `A` (self-loops included), as NetworkX builds them.
fn laplacian(g: &Frozen, weighted: bool, normalized: bool) -> Vec<f64> {
    let n = g.n();
    let a = adjacency(g, weighted);
    let deg: Vec<f64> = (0..n).map(|i| a[i * n..(i + 1) * n].iter().sum()).collect();
    let mut l = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..n {
            l[i * n + j] = if i == j {
                deg[i] - a[i * n + i]
            } else {
                -a[i * n + j]
            };
        }
    }
    if normalized {
        let s: Vec<f64> = deg
            .iter()
            .map(|&d| if d > 0.0 { 1.0 / d.sqrt() } else { 0.0 })
            .collect();
        for i in 0..n {
            for j in 0..n {
                l[i * n + j] *= s[i] * s[j];
            }
        }
    }
    l
}

/// Eigenvalues of the Laplacian (normalized when `normalized`), ascending.
pub fn laplacian_spectrum(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<Vec<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(symmetric_eigen(&laplacian(&g, weighted, normalized), g.n()).0)
}

/// Eigenvalues of the adjacency matrix (self-loops on the diagonal), ascending.
pub fn adjacency_spectrum(snapshot: &Snapshot, weighted: bool) -> Result<Vec<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(symmetric_eigen(&adjacency(&g, weighted), g.n()).0)
}

/// Algebraic connectivity: the second smallest Laplacian eigenvalue (0 for a disconnected
/// graph). `InvalidArgument` for fewer than two nodes.
pub fn algebraic_connectivity(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    if g.n() < 2 {
        return Err(Error::InvalidArgument(
            "the algebraic connectivity needs at least two nodes".into(),
        ));
    }
    if weak_components(&g).len() > 1 {
        return Ok(0.0);
    }
    Ok(symmetric_eigen(&laplacian(&g, weighted, normalized), g.n()).0[1].max(0.0))
}

/// Unit eigenvector of the algebraic connectivity, signed so that its first nonzero entry (in
/// node ID order) is positive. `NotConnected` for a disconnected graph; not unique when the
/// eigenvalue is repeated.
pub fn fiedler_vector(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    if n < 2 {
        return Err(Error::InvalidArgument(
            "the Fiedler vector needs at least two nodes".into(),
        ));
    }
    if weak_components(&g).len() > 1 {
        return Err(not_connected(&g));
    }
    let (_, vecs) = symmetric_eigen(&laplacian(&g, weighted, normalized), n);
    let mut x: Vec<f64> = (0..n).map(|i| vecs[i * n + 1]).collect();
    if let Some(first) = x.iter().copied().find(|v| v.abs() > 1e-12)
        && first < 0.0
    {
        x.iter_mut().for_each(|v| *v = -*v);
    }
    Ok(to_map(&g, x.into_iter().enumerate()))
}

/// Spectral ordering: each connected component (in order of smallest node) ordered by
/// decreasing value of its Fiedler vector, signed as in [`fiedler_vector`] so that the order
/// starts at the end holding the component's first node in ID order (ties by ID); components
/// of at most two nodes keep ID order.
pub fn spectral_ordering(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut order = Vec::new();
    for comp in weak_components(&g) {
        if comp.len() <= 2 {
            order.extend(comp);
            continue;
        }
        let k = comp.len();
        let mut local = vec![usize::MAX; g.n()];
        for (i, &v) in comp.iter().enumerate() {
            local[v] = i;
        }
        let mut a = vec![0.0; k * k];
        for &u in &comp {
            for (&v, &w) in g.out(u).iter().zip(g.out_w(u)) {
                let (i, j) = (local[u], local[v as usize]);
                a[i * k + j] = weight(weighted, w);
            }
        }
        let deg: Vec<f64> = (0..k).map(|i| a[i * k..(i + 1) * k].iter().sum()).collect();
        let mut l = vec![0.0; k * k];
        for i in 0..k {
            for j in 0..k {
                l[i * k + j] = if i == j {
                    deg[i] - a[i * k + i]
                } else {
                    -a[i * k + j]
                };
                if normalized {
                    let s = |d: f64| if d > 0.0 { 1.0 / d.sqrt() } else { 0.0 };
                    l[i * k + j] *= s(deg[i]) * s(deg[j]);
                }
            }
        }
        let (_, vecs) = symmetric_eigen(&l, k);
        let mut x: Vec<f64> = (0..k).map(|i| vecs[i * k + 1]).collect();
        if let Some(first) = x.iter().copied().find(|v| v.abs() > 1e-12)
            && first < 0.0
        {
            x.iter_mut().for_each(|v| *v = -*v);
        }
        let mut idx: Vec<usize> = (0..k).collect();
        idx.sort_by(|&a, &b| x[b].total_cmp(&x[a]).then(a.cmp(&b)));
        order.extend(idx.into_iter().map(|i| comp[i]));
    }
    Ok(to_ids(&g, order))
}

/// Eigen-decomposition of the unweighted adjacency matrix with self-loops as 1 (as NetworkX's
/// communicability measures use it).
fn unit_adjacency_eigen(g: &Frozen) -> (Vec<f64>, Vec<f64>) {
    symmetric_eigen(&adjacency(g, false), g.n())
}

/// Subgraph centrality (Estrada): `sum_j v_j(i)^2 exp(lambda_j)` over the adjacency
/// eigenpairs, the weighted count of closed walks through each node.
pub fn subgraph_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let (vals, vecs) = unit_adjacency_eigen(&g);
    let expw: Vec<f64> = vals.iter().map(|x| x.exp()).collect();
    Ok(to_map(
        &g,
        (0..n).map(|i| (i, (0..n).map(|j| vecs[i * n + j].powi(2) * expw[j]).sum())),
    ))
}

/// Estrada index: `sum exp(lambda)` over the adjacency eigenvalues.
pub fn estrada_index(snapshot: &Snapshot) -> Result<f64> {
    Ok(subgraph_centrality(snapshot)?.values().sum())
}

/// Communicability `exp(A)[u][v]` between all pairs (Estrada and Hatano).
pub fn communicability(snapshot: &Snapshot) -> Result<NodeMap<NodeMap<f64>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let (vals, vecs) = unit_adjacency_eigen(&g);
    let expw: Vec<f64> = vals.iter().map(|x| x.exp()).collect();
    Ok(to_map(
        &g,
        (0..n).map(|u| {
            let row = to_map(
                &g,
                (0..n).map(|v| {
                    (
                        v,
                        (0..n)
                            .map(|j| vecs[u * n + j] * vecs[v * n + j] * expw[j])
                            .sum(),
                    )
                }),
            );
            (u, row)
        }),
    ))
}

/// Laplacian with conductances `1 / weight` (or 1), its eigenpairs.
fn conductance_eigen(g: &Frozen, weighted: bool) -> Result<(Vec<f64>, Vec<f64>)> {
    let n = g.n();
    let mut l = vec![0.0; n * n];
    for (u, v, w) in g.edge_list() {
        if u == v {
            continue;
        }
        let c = if weighted {
            if w == 0 {
                return Err(Error::InvalidArgument(
                    "a zero resistance (weight 0) is not allowed".into(),
                ));
            }
            1.0 / w as f64
        } else {
            1.0
        };
        l[u * n + v] -= c;
        l[v * n + u] -= c;
        l[u * n + u] += c;
        l[v * n + v] += c;
    }
    Ok(symmetric_eigen(&l, n))
}

/// Resistance distance between `u` and `v` (Klein and Randić): the effective resistance with a
/// unit resistor per edge, or edge weights as resistances when `weighted`. Computed from the
/// Laplacian pseudo-inverse. `NotConnected` for a disconnected graph.
pub fn resistance_distance(snapshot: &Snapshot, u: &str, v: &str, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let (a, b) = (g.index(u)?, g.index(v)?);
    if weak_components(&g).len() > 1 {
        return Err(not_connected(&g));
    }
    if a == b {
        return Ok(0.0);
    }
    let n = g.n();
    let (vals, vecs) = conductance_eigen(&g, weighted)?;
    let mut r = 0.0;
    for j in 1..n {
        let lam = vals[j];
        if lam > 1e-12 {
            let d = vecs[a * n + j] - vecs[b * n + j];
            r += d * d / lam;
        }
    }
    Ok(r)
}

/// Effective graph resistance (Kirchhoff index): the sum of resistance distances over all
/// unordered pairs, `n * sum(1 / lambda)` over the nonzero Laplacian eigenvalues; infinite for
/// a disconnected graph.
pub fn effective_graph_resistance(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "the effective graph resistance")?;
    if weak_components(&g).len() > 1 {
        return Ok(f64::INFINITY);
    }
    let n = g.n();
    let (vals, _) = conductance_eigen(&g, weighted)?;
    Ok(n as f64 * vals.iter().skip(1).map(|&l| 1.0 / l).sum::<f64>())
}

/// Kemeny's constant: the expected number of steps of a random walk to a target drawn from
/// the stationary distribution, `sum 1 / (1 - lambda)` over all but the largest eigenvalue of
/// `D^-1/2 A D^-1/2` (weights as strengths when `weighted`). `NotConnected` if disconnected.
pub fn kemeny_constant(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "Kemeny's constant")?;
    if weak_components(&g).len() > 1 {
        return Err(not_connected(&g));
    }
    let n = g.n();
    let a = adjacency(&g, weighted);
    let deg: Vec<f64> = (0..n).map(|i| a[i * n..(i + 1) * n].iter().sum()).collect();
    let mut h = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..n {
            let s = (deg[i] * deg[j]).sqrt();
            h[i * n + j] = if s > 0.0 { a[i * n + j] / s } else { 0.0 };
        }
    }
    let (vals, _) = symmetric_eigen(&h, n);
    Ok(vals[..n - 1].iter().map(|&l| 1.0 / (1.0 - l)).sum())
}
