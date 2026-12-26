//! Sparse LU factorization of a simplex basis, with product-form (eta) updates.
//!
//! Right-looking Gaussian elimination on a row-wise copy of the basis. Pivots are chosen in
//! this order: column singletons (the unit columns of the logical variables, which cost
//! nothing), row singletons (no fill-in), then the Markowitz rule `(r - 1)(c - 1)` among the
//! sparsest columns — with threshold partial pivoting for `f64` and the smallest operand
//! sizes for rationals. Every choice breaks ties by index, so factorizations are
//! deterministic. A basis change appends an eta column (the entering column in the current
//! basis) until the caller refactors.

use std::cmp::Ordering;

use super::num::Num;

/// The rows and columns (basis positions) left without a pivot: the basis is singular.
#[derive(Debug)]
pub(crate) struct Singular {
    pub(crate) rows: Vec<usize>,
    pub(crate) cols: Vec<usize>,
}

/// One basis change: the entering column expressed in the previous basis.
#[derive(Debug)]
struct Eta<T> {
    pos: u32,
    pivot: T,
    idx: Vec<u32>,
    val: Vec<T>,
}

/// `B = L U` up to row and column permutations, followed by eta updates.
#[derive(Debug)]
pub(crate) struct Factor<T> {
    m: usize,
    /// Pivot row, pivot column (basis position) and pivot value of each elimination step.
    prow: Vec<u32>,
    pcol: Vec<u32>,
    piv: Vec<T>,
    /// Row operations of each step: `row[i] -= l * row[prow]`.
    lstart: Vec<usize>,
    lidx: Vec<u32>,
    lval: Vec<T>,
    /// Off-diagonal entries of each step's pivot row (columns eliminated later).
    ustart: Vec<usize>,
    uidx: Vec<u32>,
    uval: Vec<T>,
    etas: Vec<Eta<T>>,
    eta_entries: usize,
}

impl<T: Num> Factor<T> {
    /// Whether the eta file has grown enough that refactoring pays.
    pub(crate) fn wants_refactor(&self) -> bool {
        let factor = self.lidx.len() + self.uidx.len() + self.m;
        self.etas.len() >= 96 || self.eta_entries > 2 * factor + 4 * self.m + 64
    }

    /// Solves `B x = b` for `b` indexed by row (consumed); `x` is indexed by basis position.
    pub(crate) fn ftran(&self, mut b: Vec<T>) -> Vec<T> {
        for k in 0..self.prow.len() {
            crate::cancel::poll();
            let xr = b[self.prow[k] as usize].clone();
            if xr.is_zero() {
                continue;
            }
            for e in self.lstart[k]..self.lstart[k + 1] {
                b[self.lidx[e] as usize].sub_mul(&self.lval[e], &xr);
            }
        }
        let mut x = vec![T::zero(); self.m];
        for k in (0..self.prow.len()).rev() {
            crate::cancel::poll();
            let mut s = std::mem::replace(&mut b[self.prow[k] as usize], T::zero());
            for e in self.ustart[k]..self.ustart[k + 1] {
                let xj = &x[self.uidx[e] as usize];
                if !xj.is_zero() {
                    s.sub_mul(&self.uval[e], xj);
                }
            }
            if !s.is_zero() {
                x[self.pcol[k] as usize] = s.div(&self.piv[k]);
            }
        }
        for eta in &self.etas {
            let p = eta.pos as usize;
            if x[p].is_zero() {
                continue;
            }
            let xp = x[p].div(&eta.pivot);
            for (i, a) in eta.idx.iter().zip(&eta.val) {
                x[*i as usize].sub_mul(a, &xp);
            }
            x[p] = xp;
        }
        x
    }

    /// Solves `y^T B = c^T` for `c` indexed by basis position (consumed); `y` is indexed by row.
    pub(crate) fn btran(&self, mut c: Vec<T>) -> Vec<T> {
        for eta in self.etas.iter().rev() {
            let p = eta.pos as usize;
            let mut s = c[p].clone();
            for (i, a) in eta.idx.iter().zip(&eta.val) {
                let ci = &c[*i as usize];
                if !ci.is_zero() {
                    s.sub_mul(a, ci);
                }
            }
            c[p] = if s.is_zero() { s } else { s.div(&eta.pivot) };
        }
        let mut y = vec![T::zero(); self.m];
        for k in 0..self.prow.len() {
            crate::cancel::poll();
            let w = std::mem::replace(&mut c[self.pcol[k] as usize], T::zero());
            if w.is_zero() {
                continue;
            }
            let z = w.div(&self.piv[k]);
            for e in self.ustart[k]..self.ustart[k + 1] {
                c[self.uidx[e] as usize].sub_mul(&self.uval[e], &z);
            }
            y[self.prow[k] as usize] = z;
        }
        for k in (0..self.prow.len()).rev() {
            crate::cancel::poll();
            let p = self.prow[k] as usize;
            let mut s = y[p].clone();
            for e in self.lstart[k]..self.lstart[k + 1] {
                let yi = &y[self.lidx[e] as usize];
                if !yi.is_zero() {
                    s.sub_mul(&self.lval[e], yi);
                }
            }
            y[p] = s;
        }
        y
    }

    /// Records that basis position `pos` now holds the column whose representation in the
    /// previous basis is `alpha` (the result of [`Factor::ftran`] on it).
    pub(crate) fn update(&mut self, pos: usize, alpha: &[T]) {
        let mut idx = Vec::new();
        let mut val = Vec::new();
        for (i, a) in alpha.iter().enumerate() {
            if i != pos && !a.is_zero() {
                idx.push(i as u32);
                val.push(a.clone());
            }
        }
        self.eta_entries += idx.len() + 1;
        self.etas.push(Eta {
            pos: pos as u32,
            pivot: alpha[pos].clone(),
            idx,
            val,
        });
    }
}

/// Factors the `m × m` matrix whose column `c` lists its nonzero entries `(row, value)`.
pub(crate) fn factor<T: Num>(m: usize, cols: &[Vec<(u32, T)>]) -> Result<Factor<T>, Singular> {
    let mut rows: Vec<Vec<(u32, T)>> = vec![Vec::new(); m];
    let mut colrows: Vec<Vec<u32>> = vec![Vec::new(); m];
    for (c, col) in cols.iter().enumerate() {
        for (r, v) in col {
            if !v.is_zero() {
                rows[*r as usize].push((c as u32, v.clone()));
                colrows[c].push(*r);
            }
        }
    }
    let mut rcount: Vec<usize> = rows.iter().map(Vec::len).collect();
    let mut ccount: Vec<usize> = colrows.iter().map(Vec::len).collect();
    let mut rdone = vec![false; m];
    let mut cdone = vec![false; m];
    let mut colq: Vec<u32> = (0..m as u32)
        .rev()
        .filter(|&c| ccount[c as usize] == 1)
        .collect();
    let mut rowq: Vec<u32> = (0..m as u32)
        .rev()
        .filter(|&r| rcount[r as usize] == 1)
        .collect();
    let mut f = Factor {
        m,
        prow: Vec::with_capacity(m),
        pcol: Vec::with_capacity(m),
        piv: Vec::with_capacity(m),
        lstart: vec![0],
        lidx: Vec::new(),
        lval: Vec::new(),
        ustart: vec![0],
        uidx: Vec::new(),
        uval: Vec::new(),
        etas: Vec::new(),
        eta_entries: 0,
    };
    let mut slot = vec![usize::MAX; m];
    let find = |row: &[(u32, T)], c: u32| row.iter().position(|(j, _)| *j == c);
    for _ in 0..m {
        crate::cancel::poll();
        // 1. A column singleton.
        let mut pick: Option<(usize, usize)> = None;
        while let Some(c) = colq.pop() {
            let c = c as usize;
            if cdone[c] || ccount[c] != 1 {
                continue;
            }
            let r = colrows[c]
                .iter()
                .map(|&r| r as usize)
                .find(|&r| !rdone[r])
                .expect("a column count matches its rows");
            pick = Some((r, c));
            break;
        }
        // 2. A row singleton.
        if pick.is_none() {
            while let Some(r) = rowq.pop() {
                let r = r as usize;
                if rdone[r] || rcount[r] != 1 {
                    continue;
                }
                pick = Some((r, rows[r][0].0 as usize));
                break;
            }
        }
        // 3. Markowitz among the sparsest columns.
        if pick.is_none() {
            pick = markowitz(&rows, &colrows, &rcount, &ccount, &rdone, &cdone);
        }
        let Some((r, c)) = pick else { break };
        // Eliminate column c with row r.
        let prow_entries = std::mem::take(&mut rows[r]);
        let k = find(&prow_entries, c as u32).expect("the pivot is in its row");
        let pv = prow_entries[k].1.clone();
        let others: Vec<(u32, T)> = prow_entries
            .into_iter()
            .enumerate()
            .filter(|(i, _)| *i != k)
            .map(|(_, e)| e)
            .collect();
        f.prow.push(r as u32);
        f.pcol.push(c as u32);
        f.piv.push(pv.clone());
        for (j, v) in &others {
            f.uidx.push(*j);
            f.uval.push(v.clone());
        }
        f.ustart.push(f.uidx.len());
        rdone[r] = true;
        cdone[c] = true;
        let targets: Vec<usize> = colrows[c]
            .iter()
            .map(|&i| i as usize)
            .filter(|&i| i != r && !rdone[i])
            .collect();
        for i in targets {
            let row = &mut rows[i];
            let Some(at) = find(row, c as u32) else {
                continue;
            };
            let (_, a) = row.swap_remove(at);
            rcount[i] -= 1;
            let mult = a.div(&pv);
            if !others.is_empty() {
                for (s, (j, _)) in row.iter().enumerate() {
                    slot[*j as usize] = s;
                }
                for (j, u) in &others {
                    let s = slot[*j as usize];
                    if s != usize::MAX {
                        row[s].1.sub_mul(&mult, u);
                    } else {
                        let mut v = T::zero();
                        v.sub_mul(&mult, u);
                        if !v.is_zero() {
                            row.push((*j, v));
                            slot[*j as usize] = row.len() - 1;
                            colrows[*j as usize].push(i as u32);
                            ccount[*j as usize] += 1;
                            rcount[i] += 1;
                        }
                    }
                }
                for (j, _) in row.iter() {
                    slot[*j as usize] = usize::MAX;
                }
                if row.iter().any(|(_, v)| v.is_zero()) {
                    let mut kept = Vec::with_capacity(row.len());
                    for (j, v) in row.drain(..) {
                        if v.is_zero() {
                            let j = j as usize;
                            ccount[j] -= 1;
                            rcount[i] -= 1;
                            colrows[j].retain(|&x| x as usize != i);
                            if ccount[j] == 1 {
                                colq.push(j as u32);
                            }
                        } else {
                            kept.push((j, v));
                        }
                    }
                    *row = kept;
                }
            }
            f.lidx.push(i as u32);
            f.lval.push(mult);
            if rcount[i] == 1 {
                rowq.push(i as u32);
            }
        }
        f.lstart.push(f.lidx.len());
        ccount[c] = 0;
        for (j, _) in &others {
            let j = *j as usize;
            ccount[j] -= 1;
            if ccount[j] == 1 {
                colq.push(j as u32);
            }
        }
    }
    if f.prow.len() < m {
        return Err(Singular {
            rows: (0..m).filter(|&r| !rdone[r]).collect(),
            cols: (0..m).filter(|&c| !cdone[c]).collect(),
        });
    }
    Ok(f)
}

/// The Markowitz pivot among the (up to) four sparsest active columns; `None` if every active
/// column is empty.
fn markowitz<T: Num>(
    rows: &[Vec<(u32, T)>],
    colrows: &[Vec<u32>],
    rcount: &[usize],
    ccount: &[usize],
    rdone: &[bool],
    cdone: &[bool],
) -> Option<(usize, usize)> {
    let mut cands: Vec<(usize, usize)> = Vec::new(); // (count, column)
    for c in 0..ccount.len() {
        if cdone[c] || ccount[c] == 0 {
            continue;
        }
        cands.push((ccount[c], c));
        if cands.len() > 4 {
            cands.sort_unstable();
            cands.pop();
        }
    }
    cands.sort_unstable();
    let mut best: Option<(usize, u64, usize, usize)> = None; // (cost, size, column, row)
    for &(count, c) in &cands {
        let entries: Vec<(usize, &T)> = colrows[c]
            .iter()
            .map(|&r| r as usize)
            .filter(|&r| !rdone[r])
            .filter_map(|r| {
                rows[r]
                    .iter()
                    .find(|(j, _)| *j as usize == c)
                    .map(|(_, v)| (r, v))
            })
            .collect();
        let threshold = if T::EXACT {
            0.0
        } else {
            0.1 * entries
                .iter()
                .map(|(_, v)| v.approx().abs())
                .fold(0.0, f64::max)
        };
        for (r, v) in entries {
            if v.is_zero() || (!T::EXACT && v.approx().abs() < threshold) {
                continue;
            }
            let cost = (rcount[r] - 1) * (count - 1);
            let key = (cost, v.size(), c, r);
            if best.as_ref().is_none_or(|b| key.cmp(b) == Ordering::Less) {
                best = Some(key);
            }
        }
    }
    best.map(|(_, _, c, r)| (r, c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::algorithms::rng::Rng;
    use crate::rational::Rational;

    fn dense_mul(cols: &[Vec<(u32, Rational)>], x: &[Rational]) -> Vec<Rational> {
        let mut out = vec![Rational::zero(); cols.len()];
        for (c, col) in cols.iter().enumerate() {
            for (r, v) in col {
                out[*r as usize] = &out[*r as usize] + &(v * &x[c]);
            }
        }
        out
    }

    fn dense_tmul(cols: &[Vec<(u32, Rational)>], y: &[Rational]) -> Vec<Rational> {
        cols.iter()
            .map(|col| {
                col.iter()
                    .fold(Rational::zero(), |s, (r, v)| &s + &(v * &y[*r as usize]))
            })
            .collect()
    }

    #[test]
    fn solves_random_sparse_systems_exactly_with_updates() {
        let mut rng = Rng::new(11);
        for trial in 0..60 {
            let m = 1 + rng.below(9) as usize;
            // A random sparse matrix made nonsingular by a permuted diagonal.
            let mut perm: Vec<usize> = (0..m).collect();
            rng.shuffle(&mut perm);
            let mut cols: Vec<Vec<(u32, Rational)>> = (0..m)
                .map(|c| {
                    let mut col = vec![(perm[c] as u32, Rational::from(rng.below(5) as i64 + 1))];
                    for r in 0..m {
                        if r != perm[c] && rng.below(3) == 0 {
                            col.push((r as u32, Rational::from(rng.below(7) as i64 - 3)));
                        }
                    }
                    col
                })
                .collect();
            let Ok(mut f) = factor(m, &cols) else {
                continue; // a random matrix can still be singular
            };
            for round in 0..4 {
                let b: Vec<Rational> = (0..m)
                    .map(|_| Rational::from(rng.below(11) as i64 - 5))
                    .collect();
                let x = f.ftran(b.clone());
                assert_eq!(dense_mul(&cols, &x), b, "trial {trial} round {round}");
                let c: Vec<Rational> = (0..m)
                    .map(|_| Rational::from(rng.below(11) as i64 - 5))
                    .collect();
                let y = f.btran(c.clone());
                assert_eq!(dense_tmul(&cols, &y), c, "trial {trial} round {round}");
                // Replace a column by a random one if the result stays nonsingular.
                let pos = rng.below(m as u64) as usize;
                let mut new: Vec<(u32, Rational)> = Vec::new();
                for r in 0..m {
                    if rng.below(2) == 0 {
                        new.push((r as u32, Rational::from(rng.below(5) as i64 - 2)));
                    }
                }
                let mut dense = vec![Rational::zero(); m];
                for (r, v) in &new {
                    dense[*r as usize] = v.clone();
                }
                let alpha = f.ftran(dense);
                if alpha[pos].is_zero() {
                    continue;
                }
                f.update(pos, &alpha);
                cols[pos] = new;
            }
        }
    }

    #[test]
    fn reports_the_rows_and_columns_of_a_singular_basis() {
        let one = Rational::one;
        let cols = vec![
            vec![(0, one()), (1, one())],
            vec![(0, one()), (1, one())],
            vec![(2, one())],
        ];
        let e = factor(3, &cols).unwrap_err();
        assert_eq!((e.rows.len(), e.cols.len()), (1, 1));
        let floats: Vec<Vec<(u32, f64)>> = vec![vec![(0, 2.0)], vec![(0, 1.0), (1, 4.0)]];
        let f = factor(2, &floats).unwrap();
        let x = f.ftran(vec![4.0, 8.0]);
        assert_eq!(x, vec![1.0, 2.0]);
    }
}
