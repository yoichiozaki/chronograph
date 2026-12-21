//! Spectral graph theory on dense matrices: Laplacian, normalized Laplacian and adjacency
//! spectra, algebraic connectivity and Fiedler vectors, spectral ordering, the Estrada index,
//! subgraph centrality, communicability, resistance distances, the effective graph resistance
//! and Kemeny's constant.
//!
//! Undirected graphs only. Eigen-decompositions use Householder tridiagonalization followed by
//! the implicit QL algorithm (`O(n^3)` time, `O(n^2)` memory; ported from the public-domain
//! JAMA translation of EISPACK's `tred2`/`tql2`), so these functions suit graphs with up to a
//! few thousand nodes. Resistance distances and the Kirchhoff index eliminate the grounded
//! Laplacian without subtractions instead (see [`resistance_distance`]), so their accuracy
//! does not depend on telling the zero eigenvalue from tiny positive ones, which rounding
//! defeats when resistances differ by many orders of magnitude. With `weighted`, edge
//! weights are strengths (resistances for the resistance-based measures, whose conductances
//! are their inverses).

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
    laplacian_of(&adjacency(g, weighted), g.n(), normalized)
}

/// The Laplacian of a dense symmetric `n x n` adjacency `a` (see [`laplacian`]). Each diagonal
/// entry sums the row's off-diagonal entries directly: adding a self-loop to the row sum and
/// subtracting it again would round the other entries away when the loop is large.
fn laplacian_of(a: &[f64], n: usize, normalized: bool) -> Vec<f64> {
    let mut l = vec![0.0; n * n];
    for i in 0..n {
        let mut off = 0.0;
        for j in 0..n {
            if i != j {
                off += a[i * n + j];
                l[i * n + j] = -a[i * n + j];
            }
        }
        l[i * n + i] = off;
    }
    if normalized {
        let s: Vec<f64> = (0..n)
            .map(|i| {
                let d: f64 = a[i * n..(i + 1) * n].iter().sum();
                if d > 0.0 { 1.0 / d.sqrt() } else { 0.0 }
            })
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
        let (_, vecs) = symmetric_eigen(&laplacian_of(&a, k, normalized), k);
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

/// `x * 2^e`, exact unless the result overflows (infinite) or underflows.
pub(crate) fn times_pow2(mut x: f64, mut e: i64) -> f64 {
    while e != 0 && x != 0.0 && x.is_finite() {
        let step = e.clamp(-1000, 1000);
        x *= f64::from_bits(((1023 + step) as u64) << 52);
        e -= step;
    }
    x
}

/// `exp(A)` of a nonnegative symmetric `k x k` matrix (row-major) whose positive entries are at
/// least 1 (an adjacency matrix), with every entry to a small relative error however small the
/// entry: as `(M, e)` with `exp(A) = M * 2^e`, `M` symmetric and its largest entry in
/// `[1/2, 1)`.
///
/// An eigen-decomposition `V exp(L) V^T` sums terms of both signs, so an entry far below the
/// largest one (`1 / 21!` between the ends of a 22-node path) drowns in cancellation and can
/// even come out negative. Here every operation adds nonnegative terms instead: a Taylor
/// polynomial of degree `m` of `A / N` (Horner's rule) raised to the power `N = 2^s` by `s`
/// squarings, each normalized by a power of two so that nothing overflows. `N` exceeds the
/// length of every walk that matters (`log2(k!) + 60` and `2e` times the largest row sum), so
/// truncating the series in each of the `N` factors drops a relative `2^-60` of the walks, and
/// the squarings multiply the rounding errors by at most `N`. Entries smaller than about
/// `2^-1000` times the largest one underflow. `O(m k nnz + s k^3)` time.
pub(crate) fn nonnegative_expm(a: &[f64], k: usize) -> (Vec<f64>, i64) {
    if k == 0 {
        return (Vec::new(), 0);
    }
    let rows: Vec<Vec<(usize, f64)>> = (0..k)
        .map(|p| {
            (0..k)
                .filter(|&q| a[p * k + q] > 0.0)
                .map(|q| (q, a[p * k + q]))
                .collect()
        })
        .collect();
    let largest_row = rows
        .iter()
        .map(|r| r.iter().map(|&(_, x)| x).sum::<f64>())
        .fold(0.0, f64::max);
    let log2_factorial = (2..=k).map(|i| (i as f64).log2()).sum::<f64>();
    let need = (2.0 * std::f64::consts::E * largest_row).max(log2_factorial + 60.0);
    let s = need.log2().ceil().max(0.0) as i32;
    let scale = 0.5f64.powi(s);
    // The smallest degree whose next Taylor term, 1 / (m + 1)!, is below 2^-(s + 60).
    let mut m = 1usize;
    let mut log2_next = 1.0f64; // log2((m + 1)!)
    while log2_next < f64::from(s) + 60.0 {
        m += 1;
        log2_next += ((m + 1) as f64).log2();
    }
    // Horner: H = I + (A / N) H / j for j = m, ..., 1, starting from H = I.
    let mut h = vec![0.0; k * k];
    for p in 0..k {
        h[p * k + p] = 1.0;
    }
    let mut next = vec![0.0; k * k];
    for j in (1..=m).rev() {
        next.iter_mut().for_each(|x| *x = 0.0);
        for p in 0..k {
            let out = &mut next[p * k..(p + 1) * k];
            for &(x, w) in &rows[p] {
                let f = w * scale / j as f64;
                for (o, &y) in out.iter_mut().zip(&h[x * k..(x + 1) * k]) {
                    *o += f * y;
                }
            }
            out[p] += 1.0;
        }
        std::mem::swap(&mut h, &mut next);
    }
    for p in 0..k {
        for q in p + 1..k {
            let x = 0.5 * (h[p * k + q] + h[q * k + p]);
            h[p * k + q] = x;
            h[q * k + p] = x;
        }
    }
    let mut e = 0i64;
    for _ in 0..s {
        // H is symmetric, so (H^2)[p][q] is the dot product of rows p and q.
        let mut largest = 0.0f64;
        for p in 0..k {
            for q in p..k {
                let x: f64 = h[p * k..(p + 1) * k]
                    .iter()
                    .zip(&h[q * k..(q + 1) * k])
                    .map(|(a, b)| a * b)
                    .sum();
                next[p * k + q] = x;
                next[q * k + p] = x;
                largest = largest.max(x);
            }
        }
        // Scale by the power of two that puts the largest entry into [1/2, 1).
        let shift = ((largest.to_bits() >> 52) & 0x7ff) as i64 - 1022;
        let factor = f64::from_bits(((1023 - shift) as u64) << 52);
        next.iter_mut().for_each(|x| *x *= factor);
        e = 2 * e + shift;
        std::mem::swap(&mut h, &mut next);
    }
    (h, e)
}

/// Communicability `exp(A)[u][v]` between all pairs (Estrada and Hatano), `A` the unweighted
/// adjacency matrix with a self-loop as 1. Every operation adds nonnegative terms (a Taylor
/// polynomial of `A / 2^s` raised to the power `2^s` by squaring, rather than an
/// eigen-decomposition whose terms cancel), so even the tiny values between distant nodes keep a
/// small relative error (`O(n^3 log n)`); values
/// below about `2^-1000` times the largest one underflow, and `Overflow` if a value exceeds
/// the largest `f64` (a largest adjacency eigenvalue above about 709).
pub fn communicability(snapshot: &Snapshot) -> Result<NodeMap<NodeMap<f64>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let n = g.n();
    let (m, e) = nonnegative_expm(&adjacency(&g, false), n);
    let values: Vec<f64> = m.iter().map(|&x| times_pow2(x, e)).collect();
    if values.iter().any(|x| x.is_infinite()) {
        return Err(Error::Overflow("communicability"));
    }
    Ok(to_map(
        &g,
        (0..n).map(|u| (u, to_map(&g, (0..n).map(|v| (v, values[u * n + v]))))),
    ))
}

/// Dense conductances of a connected undirected graph's edges (`1 / weight`, or 1), self-loops
/// dropped, with node `ground` removed: node `order[i]` becomes index `i`. Returns the `k x k`
/// conductances between the other nodes (row-major) and each one's conductance to `ground`.
/// `InvalidArgument` for a zero resistance (weight 0) when `weighted`.
fn grounded_conductances(
    g: &Frozen,
    weighted: bool,
    ground: usize,
    order: &[usize],
) -> Result<(Vec<f64>, Vec<f64>)> {
    let k = order.len();
    let mut pos = vec![usize::MAX; g.n()];
    for (i, &v) in order.iter().enumerate() {
        pos[v] = i;
    }
    let mut c = vec![0.0; k * k];
    let mut to_ground = vec![0.0; k];
    for (u, v, w) in g.edge_list() {
        if u == v {
            continue;
        }
        let x = if weighted {
            if w == 0 {
                return Err(Error::InvalidArgument(
                    "a zero resistance (weight 0) is not allowed".into(),
                ));
            }
            1.0 / w as f64
        } else {
            1.0
        };
        if u == ground {
            to_ground[pos[v]] += x;
        } else if v == ground {
            to_ground[pos[u]] += x;
        } else {
            let (i, j) = (pos[u], pos[v]);
            c[i * k + j] += x;
            c[j * k + i] += x;
        }
    }
    Ok((c, to_ground))
}

/// Gaussian elimination of a grounded Laplacian `diag(s) - C` (`s_i` the sum of node `i`'s
/// conductances, to `ground` included) in index order, without subtractions: each Schur
/// complement is again a grounded Laplacian, kept as its nonnegative conductances (the
/// star-mesh transform), and each pivot is recomputed as the sum of the conductances still
/// incident to its node, as the GTH algorithm does for Markov chains. Every quantity is a sum
/// of nonnegative terms, so the factorization `(I - N) D (I - N)^T` has a small relative error
/// however the weights are scaled or mixed, which no eigenvalue cutoff achieves. Returns the
/// pivots `D` and leaves `N` (`N_ip` for `i > p`, nonnegative) in the lower triangle of `c`.
/// The pivots are positive when the graph is connected. `O(k^3)` worst case.
fn grounded_elimination(c: &mut [f64], to_ground: &mut [f64]) -> Vec<f64> {
    let k = to_ground.len();
    let mut pivots = Vec::with_capacity(k);
    let mut later = Vec::new();
    for p in 0..k {
        later.clear();
        let mut d = to_ground[p];
        for j in p + 1..k {
            let x = c[p * k + j];
            if x > 0.0 {
                d += x;
                later.push(j);
            }
        }
        pivots.push(d);
        for &i in &later {
            let f = c[p * k + i] / d;
            c[i * k + p] = f;
            to_ground[i] += f * to_ground[p];
            for &j in &later {
                if j != i {
                    c[i * k + j] += f * c[p * k + j];
                }
            }
        }
    }
    pivots
}

/// Resistance distance between `u` and `v` (Klein and Randić): the effective resistance with a
/// unit resistor per edge, or edge weights as resistances when `weighted`. The network is
/// grounded at `v` and reduced to `u` by Gaussian elimination without subtractions (star-mesh
/// transforms whose pivots are sums of nonnegative conductances, `O(n^3)` worst case), whose
/// last pivot is the effective conductance: the result keeps a small relative error at any
/// weight scale. `NotConnected` for a disconnected graph.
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
    let order: Vec<usize> = (0..g.n())
        .filter(|&x| x != a && x != b)
        .chain([a])
        .collect();
    let (mut c, mut to_ground) = grounded_conductances(&g, weighted, b, &order)?;
    let pivots = grounded_elimination(&mut c, &mut to_ground);
    Ok(1.0 / pivots[order.len() - 1])
}

/// Effective graph resistance (Kirchhoff index): the sum of resistance distances over all
/// unordered pairs, `n * trace(M) - sum(M)` for the inverse `M` of the Laplacian grounded at
/// the node with the largest total conductance, computed from the subtraction-free elimination
/// of [`resistance_distance`] with nonnegative sums only (`O(n^3)`); infinite for a disconnected
/// graph.
pub fn effective_graph_resistance(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "the effective graph resistance")?;
    if weak_components(&g).len() > 1 {
        return Ok(f64::INFINITY);
    }
    let n = g.n();
    let strength = |x: usize| -> f64 {
        g.out(x)
            .iter()
            .zip(g.out_w(x))
            .filter(|&(&y, _)| y as usize != x)
            .map(|(_, &w)| {
                if weighted && w > 0 {
                    1.0 / w as f64
                } else {
                    1.0
                }
            })
            .sum()
    };
    let ground = (0..n)
        .map(|x| (x, strength(x)))
        .fold((0, f64::NEG_INFINITY), |best, (x, s)| {
            if s > best.1 { (x, s) } else { best }
        })
        .0;
    let order: Vec<usize> = (0..n).filter(|&x| x != ground).collect();
    let k = order.len();
    let (mut c, mut to_ground) = grounded_conductances(&g, weighted, ground, &order)?;
    let pivots = grounded_elimination(&mut c, &mut to_ground);
    // M = Y^T D^-1 Y with Y = (I - N)^-1, lower triangular and nonnegative: trace(M) sums the
    // squares of Y's entries and sum(M) the squares of its row sums, each over the pivots.
    let mut trace = 0.0;
    let mut row_sums = vec![0.0; k];
    let mut y = vec![0.0; k];
    for q in 0..k {
        y[q] = 1.0;
        for i in q + 1..k {
            let mut x = 0.0;
            for j in q..i {
                x += c[i * k + j] * y[j];
            }
            y[i] = x;
        }
        for l in q..k {
            trace += y[l] * y[l] / pivots[l];
            row_sums[l] += y[l];
        }
    }
    let total: f64 = (0..k).map(|l| row_sums[l] * row_sums[l] / pivots[l]).sum();
    Ok(n as f64 * trace - total)
}

/// Kemeny's constant: the expected number of steps of a random walk to a target drawn from
/// the stationary distribution, `sum 1 / (1 - lambda)` over all but the largest eigenvalue of
/// `D^-1/2 A D^-1/2` (weights as strengths when `weighted`). `NotConnected` unless the walk is
/// irreducible: the graph must be connected, by edges of positive weight when `weighted` (a
/// zero weight is a transition that never happens). A single node gives 0.
pub fn kemeny_constant(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "Kemeny's constant")?;
    if weak_components(&g).len() > 1 {
        return Err(not_connected(&g));
    }
    let n = g.n();
    if weighted && n > 1 {
        // Search the walk's support: edges of positive weight between distinct nodes.
        let mut seen = vec![false; n];
        let mut stack = vec![0];
        seen[0] = true;
        let mut count = 1;
        while let Some(v) = stack.pop() {
            for (&u, &w) in g.out(v).iter().zip(g.out_w(v)) {
                let u = u as usize;
                if w > 0 && !seen[u] {
                    seen[u] = true;
                    count += 1;
                    stack.push(u);
                }
            }
        }
        if count < n {
            return Err(Error::NotConnected(
                "the edges of positive weight do not connect the graph".into(),
            ));
        }
    }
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
