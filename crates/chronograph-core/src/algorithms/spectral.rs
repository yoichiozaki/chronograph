//! Spectral graph theory on dense matrices: Laplacian, normalized Laplacian and adjacency
//! spectra, algebraic connectivity and Fiedler vectors, spectral ordering, the Estrada index,
//! subgraph centrality, communicability, resistance distances, the effective graph resistance
//! and Kemeny's constant.
//!
//! Undirected graphs only, with up to a few thousand nodes (`O(n^3)` time, `O(n^2)` memory).
//! With `weighted`, edge weights are strengths (resistances for the resistance-based measures,
//! whose conductances are their inverses). They are `u64`, so the light and the heavy edges of a
//! network can differ by nineteen orders of magnitude, and a method that adds and
//! subtracts them loses the light ones. The measures of the Laplacian use methods that never
//! subtract: its eigenpairs those of [`laplacian`](super::laplacian), the resistances and
//! Kemeny's constant the elimination described at [`resistance_distance`]. So their results have
//! small relative errors at every scale. The matrix exponential of an adjacency matrix has
//! only nonnegative terms as well. The adjacency spectrum has eigenvalues of both signs, and
//! errors relative to the largest of them (Householder tridiagonalization and the implicit QL
//! algorithm, ported from the public-domain JAMA translation of EISPACK's `tred2`/`tql2`).

use std::sync::Arc;

use super::components::weak_components;
use super::frozen::Frozen;
use super::laplacian::{Modes, modes};
use super::memory::{check_dense, square};
use super::portable::{dot, hypot, times_pow2};
use super::{NodeMap, not_connected, require_nodes, require_undirected, to_ids, to_map};
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;

/// Eigenvalues (ascending) of a symmetric matrix given in row-major order.
fn symmetric_eigenvalues(mut v: Vec<f64>, n: usize) -> Vec<f64> {
    let ticker = Ticker::new();
    if n == 0 {
        return Vec::new();
    }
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
                ticker.tick_by(1 + i / 16);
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
                ticker.tick_by(1 + i / 16);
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
    for (i, x) in d.iter_mut().enumerate() {
        *x = v[idx(i, i)];
    }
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
                ticker.tick_by(1 + n / 8);
                iterations += 1;
                let mut g = d[l];
                let mut p = (d[l + 1] - g) / (2.0 * e[l]);
                let mut r = hypot(p, 1.0);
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
                    r = hypot(p, e[i]);
                    e[i + 1] = s * r;
                    s = e[i] / r;
                    c = p / r;
                    p = c * d[i] - s * g;
                    d[i + 1] = h + s * (c * g + s * d[i]);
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
    d.sort_by(f64::total_cmp);
    d
}

fn weight(weighted: bool, w: u64) -> f64 {
    if weighted { w as f64 } else { 1.0 }
}

/// Dense adjacency (self-loops on the diagonal) of an undirected graph.
fn adjacency(g: &Frozen, weighted: bool) -> Result<Vec<f64>> {
    let n = g.n();
    let mut a = square(n, 0.0)?;
    for (u, v, w) in g.edge_list() {
        let x = weight(weighted, w);
        a[u * n + v] = x;
        a[v * n + u] = x;
    }
    Ok(a)
}

/// The rows and columns of [`adjacency`] that belong to `nodes` (ascending).
fn adjacency_among(g: &Frozen, nodes: &[usize], weighted: bool) -> Result<Vec<f64>> {
    let k = nodes.len();
    let mut a = square(k, 0.0)?;
    for (i, &u) in nodes.iter().enumerate() {
        for (&v, &w) in g.out(u).iter().zip(g.out_w(u)) {
            if let Ok(j) = nodes.binary_search(&(v as usize)) {
                a[i * k + j] = weight(weighted, w);
            }
        }
    }
    Ok(a)
}

/// Connected components, or with `weighted` those that the edges of positive weight make: an
/// edge of weight 0 contributes nothing to a weighted matrix. Members sorted, ordered by smallest
/// member; the arcs of a directed graph count as edges.
pub(super) fn linked_components(g: &Frozen, weighted: bool) -> Vec<Vec<usize>> {
    if !weighted {
        return weak_components(g);
    }
    let mut seen = vec![false; g.n()];
    let mut out = Vec::new();
    for start in 0..g.n() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut members = vec![start];
        let mut next = 0;
        while let Some(&v) = members.get(next) {
            next += 1;
            for (nbrs, weights) in [g.adj(v, false), g.adj(v, true)] {
                for (&u, &w) in nbrs.iter().zip(weights) {
                    if w > 0 && !seen[u as usize] {
                        seen[u as usize] = true;
                        members.push(u as usize);
                    }
                }
            }
        }
        members.sort_unstable();
        out.push(members);
    }
    out
}

/// `NotConnected` unless [`linked_components`] is one component.
fn require_linked(g: &Frozen, weighted: bool) -> Result<()> {
    if weak_components(g).len() > 1 {
        return Err(not_connected(g));
    }
    if weighted && linked_components(g, true).len() > 1 {
        return Err(Error::NotConnected(
            "the edges of positive weight do not connect the graph".into(),
        ));
    }
    Ok(())
}

/// The positive eigenvalues, with their eigenvectors, of the Laplacian `D - A` of a union of
/// [`linked_components`] (self-loops cancel), or of the normalized `D^-1/2 (D - A) D^-1/2` with
/// `D` the row sums of `A` (self-loops included), as NetworkX builds them.
fn laplacian_modes(g: &Frozen, nodes: &[usize], weighted: bool, normalized: bool) -> Result<Modes> {
    let k = nodes.len();
    // The factorization turns it into a second one.
    check_dense(k, k, 2 * size_of::<f64>())?;
    let a = adjacency_among(g, nodes, weighted)?;
    let scale: Vec<f64> = (0..k)
        .map(|i| {
            let degree: f64 = a[i * k..][..k].iter().sum();
            if normalized && degree > 0.0 {
                1.0 / degree.sqrt()
            } else {
                1.0
            }
        })
        .collect();
    modes(a, &scale)
}

/// Eigenvalues of the Laplacian (normalized when `normalized`), ascending: exactly 0 for each
/// component (that edges of positive weight make, when `weighted`), the others with a small
/// relative error.
pub fn laplacian_spectrum(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<Vec<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut values = Vec::with_capacity(g.n());
    for component in linked_components(&g, weighted) {
        values.push(0.0);
        values.extend(laplacian_modes(&g, &component, weighted, normalized)?.values);
    }
    values.sort_by(f64::total_cmp);
    Ok(values)
}

/// Eigenvalues of the adjacency matrix (self-loops on the diagonal), ascending.
pub fn adjacency_spectrum(snapshot: &Snapshot, weighted: bool) -> Result<Vec<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    Ok(symmetric_eigenvalues(adjacency(&g, weighted)?, g.n()))
}

/// Algebraic connectivity: the second smallest Laplacian eigenvalue, with a small relative error.
/// 0 for a disconnected graph, and when `weighted` for one that the edges of positive weight do
/// not connect. `InvalidArgument` for fewer than two nodes.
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
    match &linked_components(&g, weighted)[..] {
        [all] => Ok(laplacian_modes(&g, all, weighted, normalized)?.values[0]),
        _ => Ok(0.0),
    }
}

/// Unit eigenvector of the algebraic connectivity, signed so that its first nonzero entry (in
/// node ID order) is positive. If the eigenvalue is repeated, the vector is the normalized
/// projection onto its eigenspace of the first node that has one. `NotConnected` for a
/// disconnected graph, and when `weighted` for one that the edges of positive weight do not
/// connect.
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
    require_linked(&g, weighted)?;
    let all: Vec<usize> = (0..n).collect();
    let modes = laplacian_modes(&g, &all, weighted, normalized)?.smallest(1);
    let vector = modes.into_iter().flat_map(|mode| mode.vector);
    Ok(to_map(&g, vector.enumerate()))
}

/// Spectral ordering: each connected component (in order of smallest node; made by the edges of
/// positive weight when `weighted`) ordered by decreasing value of its Fiedler vector, chosen as
/// in [`fiedler_vector`] so that the order starts at the end holding the component's first node
/// in ID order. Values that follow each other within rounding errors are tied and keep ID
/// order: `16 n eps` over the relative gap between the eigenvalue and the next one, at most
/// `1e-8`. Components of at most two nodes keep ID order.
pub fn spectral_ordering(
    snapshot: &Snapshot,
    weighted: bool,
    normalized: bool,
) -> Result<Vec<Arc<str>>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let mut order = Vec::new();
    for component in linked_components(&g, weighted) {
        if component.len() <= 2 {
            order.extend(component);
            continue;
        }
        let modes = laplacian_modes(&g, &component, weighted, normalized)?;
        for mode in modes.smallest(1) {
            order.extend(mode.ranking().into_iter().map(|i| component[i]));
        }
    }
    Ok(to_ids(&g, order))
}

/// The diagonal of `exp(A)` for the unweighted adjacency matrix with self-loops as 1 (as
/// NetworkX's communicability measures use it), infinite where it exceeds the largest `f64`.
fn closed_walks(g: &Frozen) -> Result<Vec<f64>> {
    let mut out = vec![0.0; g.n()];
    // Component by component: the walks of a dense one do not drown those of the others.
    for nodes in weak_components(g) {
        // exp(A) is the square of the symmetric exp(A / 2), so its diagonal sums the squares of
        // the rows.
        check_dense(nodes.len(), nodes.len(), 3 * size_of::<f64>())?;
        let a = adjacency_among(g, &nodes, false)?;
        let (half, e) = nonnegative_expm_root(&a, nodes.len(), 1)?;
        for (row, &v) in half.chunks_exact(nodes.len()).zip(&nodes) {
            out[v] = times_pow2(dot(row, row), 2 * e);
        }
    }
    Ok(out)
}

/// Subgraph centrality (Estrada): the diagonal of `exp(A)`, the weighted count of closed walks
/// through each node (`A` as for [`communicability`], and computed as there). `Overflow` if a
/// value exceeds the largest `f64`, which takes an adjacency eigenvalue above about 709.
pub fn subgraph_centrality(snapshot: &Snapshot) -> Result<NodeMap<f64>> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let walks = closed_walks(&g)?;
    if walks.iter().any(|x| x.is_infinite()) {
        return Err(Error::Overflow("subgraph centrality"));
    }
    Ok(to_map(&g, walks.into_iter().enumerate()))
}

/// Estrada index: `sum exp(lambda)` over the adjacency eigenvalues, which is the sum of the
/// [`subgraph_centrality`] of all nodes. `Overflow` if it exceeds the largest `f64`.
pub fn estrada_index(snapshot: &Snapshot) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    let total = closed_walks(&g)?.iter().fold(0.0, |sum, x| sum + x);
    if total.is_infinite() {
        return Err(Error::Overflow("Estrada index"));
    }
    Ok(total)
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
pub(crate) fn nonnegative_expm(a: &[f64], k: usize) -> Result<(Vec<f64>, i64)> {
    nonnegative_expm_root(a, k, 0)
}

/// [`nonnegative_expm`] without its last `halvings` squarings (at most 5): `exp(A / 2^halvings)`.
fn nonnegative_expm_root(a: &[f64], k: usize, halvings: u32) -> Result<(Vec<f64>, i64)> {
    let ticker = Ticker::new();
    if k == 0 {
        return Ok((Vec::new(), 0));
    }
    let rows: Vec<Vec<(usize, f64)>> = (0..k)
        .map(|p| {
            ticker.tick_by(1 + k / 32);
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
    // log2(k!), rounded up: the factorial is at most 2^log2_factorial.
    let (mut factorial, mut log2_factorial) = (1.0, 0);
    for i in 2..=k {
        factorial *= i as f64;
        while factorial > 1.0 {
            factorial /= 2.0;
            log2_factorial += 1;
        }
    }
    let need = (2.0 * std::f64::consts::E * largest_row).max(f64::from(log2_factorial) + 60.0);
    let mut s = 0;
    while times_pow2(1.0, s) < need {
        s += 1;
    }
    let scale = times_pow2(1.0, -s);
    // The smallest degree whose next Taylor term, 1 / (m + 1)!, is below 2^-(s + 60).
    let mut m = 1usize;
    let mut next_factorial = 2.0; // (m + 1)!
    while next_factorial < times_pow2(1.0, s + 60) {
        m += 1;
        next_factorial *= (m + 1) as f64;
    }
    // Horner: H = I + (A / N) H / j for j = m, ..., 1, starting from H = I. Every H is a
    // polynomial in A and symmetric, so half of it is computed.
    let mut h = square(k, 0.0)?;
    for p in 0..k {
        h[p * k + p] = 1.0;
    }
    let mut next = square(k, 0.0)?;
    for j in (1..=m).rev() {
        for p in 0..k {
            let (above, row) = next.split_at_mut(p * k);
            for q in 0..p {
                row[q] = above[q * k + p];
            }
            let out = &mut row[p..k];
            out.fill(0.0);
            ticker.tick_by(1 + rows[p].len() * k / 64);
            for &(x, w) in &rows[p] {
                let f = w * scale / j as f64;
                for (o, &y) in out.iter_mut().zip(&h[x * k + p..(x + 1) * k]) {
                    *o += f * y;
                }
            }
            out[0] += 1.0;
        }
        std::mem::swap(&mut h, &mut next);
    }
    let mut e = 0i64;
    for _ in i64::from(halvings)..s {
        // (H^2)[p][q] is the dot product of rows p and q, for a few rows q at a time that stay in
        // the cache.
        const ROWS: usize = 32;
        let mut largest = 0.0f64;
        for start in (0..k).step_by(ROWS) {
            let end = k.min(start + ROWS);
            for p in 0..end {
                ticker.tick_by(1 + (end - start) * k / 128);
                for q in p.max(start)..end {
                    let x = dot(&h[p * k..(p + 1) * k], &h[q * k..(q + 1) * k]);
                    next[p * k + q] = x;
                    next[q * k + p] = x;
                    largest = largest.max(x);
                }
            }
        }
        // Scale by the power of two that puts the largest entry into [1/2, 1).
        let shift = ((largest.to_bits() >> 52) & 0x7ff) as i64 - 1022;
        let factor = f64::from_bits(((1023 - shift) as u64) << 52);
        next.iter_mut().for_each(|x| *x *= factor);
        e = 2 * e + shift;
        std::mem::swap(&mut h, &mut next);
    }
    Ok((h, e))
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
    check_dense(n, n, 3 * size_of::<f64>())?;
    let (mut values, e) = nonnegative_expm(&adjacency(&g, false)?, n)?;
    values.iter_mut().for_each(|x| *x = times_pow2(*x, e));
    if values.iter().any(|x| x.is_infinite()) {
        return Err(Error::Overflow("communicability"));
    }
    Ok(to_map(
        &g,
        (0..n).map(|u| (u, to_map(&g, (0..n).map(|v| (v, values[u * n + v]))))),
    ))
}

/// The conductance of an edge by its weight: the inverse of the resistance that the weight is, or
/// 1 unless `weighted`. `InvalidArgument` if some edge has no resistance (weight 0).
fn conductances_of_resistors(g: &Frozen, weighted: bool) -> Result<impl Fn(u64) -> f64> {
    if weighted && g.edge_list().iter().any(|&(u, v, w)| u != v && w == 0) {
        return Err(Error::InvalidArgument(
            "a zero resistance (weight 0) is not allowed".into(),
        ));
    }
    Ok(move |w| if weighted { 1.0 / w as f64 } else { 1.0 })
}

/// Dense conductances of a connected undirected graph's edges (`conductance` of their weights),
/// self-loops dropped, with node `ground` removed: node `order[i]` becomes index `i`. Returns the
/// `k x k` conductances between the other nodes (row-major) and each one's conductance to
/// `ground`.
fn grounded_conductances(
    g: &Frozen,
    conductance: impl Fn(u64) -> f64,
    ground: usize,
    order: &[usize],
) -> Result<(Vec<f64>, Vec<f64>)> {
    let k = order.len();
    let mut pos = vec![usize::MAX; g.n()];
    for (i, &v) in order.iter().enumerate() {
        pos[v] = i;
    }
    let mut c = square(k, 0.0)?;
    let mut to_ground = vec![0.0; k];
    for (u, v, w) in g.edge_list() {
        if u == v {
            continue;
        }
        let x = conductance(w);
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
    let ticker = Ticker::new();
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
        ticker.tick_by(1 + k / 32);
        for &i in &later {
            ticker.tick_by(1 + later.len() / 16);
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
    let conductance = conductances_of_resistors(&g, weighted)?;
    let (mut c, mut to_ground) = grounded_conductances(&g, conductance, b, &order)?;
    let pivots = grounded_elimination(&mut c, &mut to_ground);
    Ok(1.0 / pivots[order.len() - 1])
}

/// `sum a_i a_j R_ij` over the unordered pairs of nodes of a connected network, `R` the
/// resistance distances for the given conductances and `a` nonnegative factors.
///
/// With `M` the inverse of the Laplacian grounded at a node, `R_ij = M_ii + M_jj - 2 M_ij`, so the
/// sum is `sum(a) sum_i(a_i M_ii) - a^T M a`. Both terms are sums of nonnegative numbers from
/// the subtraction-free elimination of [`resistance_distance`], and the second is at most
/// `1 - a_ground / sum(a)` of the first: `ground` must have one of the largest factors, so that
/// their difference loses a factor of `n` in accuracy at worst. `O(n^3)`.
fn resistance_sum(
    g: &Frozen,
    conductance: impl Fn(u64) -> f64,
    a: &[f64],
    ground: usize,
) -> Result<f64> {
    let ticker = Ticker::new();
    let order: Vec<usize> = (0..g.n()).filter(|&x| x != ground).collect();
    let k = order.len();
    let (mut c, mut to_ground) = grounded_conductances(g, conductance, ground, &order)?;
    let pivots = grounded_elimination(&mut c, &mut to_ground);
    // M = Y^T D^-1 Y with Y = (I - N)^-1, lower triangular and nonnegative: the first term sums
    // the squares of Y's entries and a^T M a the squares of its row sums, each over the pivots.
    let mut diagonal = 0.0;
    let mut row_sums = vec![0.0; k];
    let mut y = vec![0.0; k];
    for q in 0..k {
        let factor = a[order[q]];
        y[q] = 1.0;
        for i in q + 1..k {
            ticker.tick_by(1 + (i - q) / 32);
            let mut x = 0.0;
            for j in q..i {
                x += c[i * k + j] * y[j];
            }
            y[i] = x;
        }
        for l in q..k {
            diagonal += factor * y[l] * y[l] / pivots[l];
            row_sums[l] += factor * y[l];
        }
    }
    let total: f64 = (0..k).map(|l| row_sums[l] * row_sums[l] / pivots[l]).sum();
    Ok(a.iter().sum::<f64>() * diagonal - total)
}

/// The first position of the largest number.
fn largest(x: &[f64]) -> usize {
    (1..x.len()).fold(0, |best, i| if x[i] > x[best] { i } else { best })
}

/// Effective graph resistance (Kirchhoff index): the sum of resistance distances over all
/// unordered pairs, with a small relative error at any weight scale (one subtraction-free
/// elimination, `O(n^3)`); infinite for a disconnected graph.
pub fn effective_graph_resistance(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "the effective graph resistance")?;
    if weak_components(&g).len() > 1 {
        return Ok(f64::INFINITY);
    }
    let n = g.n();
    let conductance = conductances_of_resistors(&g, weighted)?;
    let strength: Vec<f64> = (0..n)
        .map(|x| {
            let edges = g.out(x).iter().zip(g.out_w(x));
            let others = edges.filter(|&(&y, _)| y as usize != x);
            others.map(|(_, &w)| conductance(w)).sum()
        })
        .collect();
    let ones = vec![1.0; n];
    resistance_sum(&g, conductance, &ones, largest(&strength))
}

/// Kemeny's constant: the expected number of steps of a random walk to a target drawn from
/// the stationary distribution, `sum 1 / (1 - lambda)` over all but the largest eigenvalue of
/// `D^-1/2 A D^-1/2` (weights as strengths when `weighted`). `NotConnected` unless the walk is
/// irreducible: the graph must be connected, by edges of positive weight when `weighted` (a
/// zero weight is a transition that never happens). A single node gives 0.
///
/// An eigenvalue close to 1 cannot be told from 1 in floating point, as in a walk that seldom
/// leaves its heavy self-loops, so no eigenvalue is computed. A walk from `i` to `j` and back takes
/// `sum(d) R_ij` steps on average, with `d` the total weights of the nodes and `R` the
/// resistance distances for the weights as conductances; so the constant is
/// `sum_{i<j} d_i d_j R_ij / sum(d)`, which the elimination of [`resistance_distance`] gives with a
/// small relative error at any weight scale. `O(n^3)`.
pub fn kemeny_constant(snapshot: &Snapshot, weighted: bool) -> Result<f64> {
    let g = snapshot.frozen();
    require_undirected(&g)?;
    require_nodes(&g, "Kemeny's constant")?;
    require_linked(&g, weighted)?;
    if g.n() == 1 {
        return Ok(0.0);
    }
    let d: Vec<f64> = (0..g.n())
        .map(|v| {
            if weighted {
                g.out_w(v).iter().map(|&w| u128::from(w)).sum::<u128>() as f64
            } else {
                g.out(v).len() as f64
            }
        })
        .collect();
    let steps = resistance_sum(&g, |w| weight(weighted, w), &d, largest(&d))?;
    Ok(steps / d.iter().sum::<f64>())
}
