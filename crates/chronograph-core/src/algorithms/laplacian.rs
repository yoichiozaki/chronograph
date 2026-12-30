//! Eigenpairs of graph Laplacians, each accurate relative to itself however different the
//! weights are.
//!
//! The matrix of a Laplacian `D - C` no longer holds a light edge next to a heavy one: the
//! diagonal entry of a node with edges of weight `2^60` and 1 rounds to `2^60`. So it is never
//! formed. Instead the network loses one node after the other, each replaced by conductances
//! between its neighbors (the star-mesh transform), and every diagonal entry is summed afresh from
//! the conductances left, as the algorithm of Grassmann, Taksar and Heyman does for Markov
//! chains. That adds, multiplies and divides nonnegative numbers only, so every entry of
//! the factor `G` with `D - C = G G^T` has a small relative error. The one-sided Jacobi method then
//! rotates the columns of `G` until they are orthogonal. They are the eigenvectors then, and
//! their squared lengths the eigenvalues, with small relative errors too, because
//! `G` is a well-conditioned matrix with scaled columns (Demmel and Veselić).
//!
//! The eigenvalue 0 of each component comes out exactly, as the column that does not exist.
//! About ten sweeps of `O(n^3)` time, `O(n^2)` memory.

use super::memory::dense;
use super::portable::dot;
use crate::cancel::Ticker;
use crate::error::{Error, Result};

/// The positive eigenvalues of a Laplacian, ascending, with their unit eigenvectors.
pub(super) struct Modes {
    pub(super) values: Vec<f64>,
    vectors: Vec<Vec<f64>>,
}

/// A unit eigenvector.
pub(super) struct Mode {
    pub(super) vector: Vec<f64>,
    /// Rounding errors move a coordinate by less than this.
    noise: f64,
}

/// Eigenpairs of `S (D - C) S` for symmetric nonnegative conductances `c` between `n` nodes
/// (row-major, the diagonal ignored), `D` the diagonal matrix of their row sums and `S` that of
/// `scale`, which is positive for every node with a conductance.
pub(super) fn modes(c: Vec<f64>, scale: &[f64]) -> Result<Modes> {
    let mut pairs = orthogonalized(factor(c, scale)?)?;
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut modes = Modes {
        values: Vec::with_capacity(pairs.len()),
        vectors: Vec::with_capacity(pairs.len()),
    };
    for (square, mut vector) in pairs {
        let length = square.sqrt();
        vector.iter_mut().for_each(|x| *x /= length);
        modes.values.push(square);
        modes.vectors.push(vector);
    }
    Ok(modes)
}

/// The columns of `G` with `S (D - C) S = G G^T`, one per node but the last of each component.
/// The pivot is the largest diagonal entry left, which keeps `G` well conditioned but for the
/// lengths of its columns.
fn factor(mut c: Vec<f64>, scale: &[f64]) -> Result<Vec<Vec<f64>>> {
    let ticker = Ticker::new();
    let n = scale.len();
    for i in 0..n {
        c[i * n + i] = 0.0;
    }
    let mut total: Vec<f64> = (0..n).map(|i| c[i * n..][..n].iter().sum()).collect();
    // The node at each position; those before `last` stay in the network.
    let mut node: Vec<usize> = (0..n).collect();
    let mut columns = Vec::new();
    for last in (0..n).rev() {
        let size = |i: usize| scale[node[i]] * scale[node[i]] * total[i];
        let pivot = (1..=last).fold(0, |best, i| if size(i) > size(best) { i } else { best });
        if size(pivot) <= 0.0 {
            break;
        }
        node.swap(pivot, last);
        total.swap(pivot, last);
        for j in 0..=last {
            c.swap(pivot * n + j, last * n + j);
        }
        for i in 0..=last {
            c.swap(i * n + pivot, i * n + last);
        }
        let diagonal = total[last];
        let root = diagonal.sqrt();
        let (rest, row) = c.split_at_mut(last * n);
        let row = &row[..last];
        let mut column = dense(1, n, 0.0)?;
        column[node[last]] = scale[node[last]] * root;
        for (i, &x) in row.iter().enumerate().filter(|&(_, &x)| x > 0.0) {
            ticker.tick_by(1 + last / 32);
            column[node[i]] = -(scale[node[i]] * x / root);
            let share = x / diagonal;
            let others = &mut rest[i * n..][..last];
            for (y, &z) in others.iter_mut().zip(row) {
                *y += share * z;
            }
            others[i] = 0.0;
            total[i] = others.iter().sum();
        }
        columns.push(column);
    }
    Ok(columns)
}

/// Rotates pairs of columns until all of them are orthogonal to each other. Returns each with its
/// squared length.
fn orthogonalized(columns: Vec<Vec<f64>>) -> Result<Vec<(f64, Vec<f64>)>> {
    let ticker = Ticker::new();
    const SWEEPS: u32 = 60;
    let n = columns.first().map_or(0, Vec::len);
    // Angles that rounding errors make.
    let tolerance = (n as f64).sqrt() * f64::EPSILON;
    let mut columns: Vec<(f64, Vec<f64>)> = columns.into_iter().map(|x| (0.0, x)).collect();
    for _ in 0..SWEEPS {
        for (square, x) in &mut columns {
            *square = dot(x, x);
        }
        // Long columns first: the order that converges fast for lengths of every size.
        columns.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut rotated = false;
        for i in 1..columns.len() {
            let (before, from) = columns.split_at_mut(i);
            let (a, x) = &mut before[i - 1];
            for (b, y) in from {
                ticker.tick_by(1 + n / 64);
                let product = dot(x, y);
                if product.abs() <= tolerance * (a.sqrt() * b.sqrt()) {
                    continue;
                }
                rotated = true;
                let ratio = (*b - *a) / (2.0 * product);
                let tan = 1f64.copysign(ratio) / (ratio.abs() + (1.0 + ratio * ratio).sqrt());
                let cos = 1.0 / (1.0 + tan * tan).sqrt();
                let sin = cos * tan;
                for (u, v) in x.iter_mut().zip(y) {
                    (*u, *v) = (cos * *u - sin * *v, sin * *u + cos * *v);
                }
                *a -= tan * product;
                *b += tan * product;
            }
        }
        if !rotated {
            return Ok(columns);
        }
    }
    Err(Error::NoConvergence(SWEEPS))
}

impl Modes {
    /// Eigenvectors of the `count` smallest positive eigenvalues (repeated ones count as often as
    /// they occur), or of all if there are fewer.
    ///
    /// They depend on the eigenspaces only, not on the vectors that the iteration happened to
    /// find. The sign of a vector makes its first nonzero coordinate positive. If an eigenvalue is
    /// repeated, the first vector is the projection of the first node onto its eigenspace, the
    /// second that of the next node onto what is left of the space, and so on; a node without a
    /// projection is passed over.
    pub(super) fn smallest(&self, count: usize) -> Vec<Mode> {
        let ticker = Ticker::new();
        let n = self.vectors.first().map_or(0, Vec::len);
        // Measured errors stay below n eps, relative for eigenvalues, and below n eps over the
        // relative gap to the next eigenvalue for coordinates.
        let rounding = 16.0 * n as f64 * f64::EPSILON;
        let gap = |i: usize| {
            let (a, b) = (self.values[i - 1], self.values[i]);
            (b - a) / (b + a)
        };
        let mut modes = Vec::new();
        let mut start = 0;
        while modes.len() < count && start < self.values.len() {
            let top = self.values[start] * (1.0 + rounding);
            let end = start + self.values[start..].partition_point(|&x| x <= top);
            let below = if start > 0 { gap(start) } else { 1.0 };
            let above = if end < self.values.len() {
                gap(end)
            } else {
                1.0
            };
            let noise = (rounding / below.min(above)).min(1e-8);
            let space = &self.vectors[start..end];
            start = end;
            if let [vector] = space {
                let first = vector.iter().find(|x| x.abs() > noise);
                let sign = first.map_or(1.0, |x| x.signum());
                // Adding 0 turns -0 into 0.
                let vector = vector.iter().map(|x| sign * x + 0.0).collect();
                modes.push(Mode { vector, noise });
                continue;
            }
            // Orthonormal directions in the coordinates of `space`.
            let mut chosen: Vec<Vec<f64>> = Vec::new();
            for node in 0..n {
                if modes.len() == count || chosen.len() == space.len() {
                    break;
                }
                ticker.tick_by(1 + (chosen.len() + 1) * space.len() / 32);
                let mut direction: Vec<f64> = space.iter().map(|x| x[node]).collect();
                // A short remainder can still contain rounding errors along earlier
                // directions. Project those out again before normalizing it.
                let mut length = dot(&direction, &direction).sqrt();
                for _ in 0..2 {
                    let before = length;
                    for other in &chosen {
                        let along = dot(&direction, other);
                        for (x, y) in direction.iter_mut().zip(other) {
                            *x -= along * y;
                        }
                    }
                    length = dot(&direction, &direction).sqrt();
                    if length >= before / 2.0 {
                        break;
                    }
                }
                if length <= noise {
                    continue;
                }
                direction.iter_mut().for_each(|x| *x /= length);
                let mut vector = vec![0.0; n];
                for (x, &part) in space.iter().zip(&direction) {
                    ticker.tick_by(1 + n / 32);
                    for (sum, x) in vector.iter_mut().zip(x) {
                        *sum += part * x;
                    }
                }
                modes.push(Mode {
                    vector,
                    noise: (noise / length).min(1e-8),
                });
                chosen.push(direction);
            }
        }
        modes
    }
}

impl Mode {
    /// The nodes by decreasing coordinate. Those whose coordinates follow each other within
    /// rounding errors are tied and keep their own order.
    pub(super) fn ranking(&self) -> Vec<usize> {
        let x = &self.vector;
        let mut order: Vec<usize> = (0..x.len()).collect();
        order.sort_by(|&a, &b| x[b].total_cmp(&x[a]).then(a.cmp(&b)));
        for tied in order.chunk_by_mut(|&a, &b| x[a] - x[b] <= self.noise) {
            tied.sort_unstable();
        }
        order
    }
}
