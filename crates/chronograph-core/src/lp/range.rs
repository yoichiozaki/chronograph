//! How far one number of a program can move before the basis of its solution stops being optimal.
//!
//! The values of a basis are linear in the right-hand sides, and its reduced costs in the costs. So
//! each condition of optimality, a bound of a basic variable or the sign of a reduced cost, holds on
//! one side of a point, and the range is what all of them leave.

use std::cmp::Ordering;

use super::form::{Form, Var, variables};
use super::lift::Lifting;
use super::lu::{Column, Factor, SparseVec};
use super::{BasisState, LpBasis};
use crate::cancel::Ticker;
use crate::rational::Rational;

/// The lowest and the highest value, `None` where there is no end.
pub(super) type Range = (Option<Rational>, Option<Rational>);

/// The systems of a basis: by lifting, or in rational numbers if the basis is singular modulo its prime.
enum System<'a> {
    Lifted(Lifting<'a>),
    Factored(Vec<Var>, Factor<Rational>),
}

impl<'a> System<'a> {
    /// `None` if the basis is singular.
    fn new(form: &'a Form<Rational>, basis: &'a LpBasis) -> Option<Self> {
        match Lifting::new(form, basis) {
            Some(lifting) => Some(System::Lifted(lifting)),
            None => Self::factored(form, basis),
        }
    }

    fn factored(form: &Form<Rational>, basis: &LpBasis) -> Option<Self> {
        let head: Vec<Var> = states(form, basis)
            .filter(|(_, s)| *s == BasisState::Basic)
            .map(|(v, _)| v)
            .collect();
        let m = form.sizes()[1];
        if head.len() != m {
            return None;
        }
        let column = |v: &Var| match v.side() {
            0 => {
                let (rows, values) = form.column(v.index());
                Column::Structural(rows, values)
            }
            _ => Column::Logical(v.index() as u32),
        };
        let columns: Vec<Column<'_, Rational>> = head.iter().map(column).collect();
        let mut lu = Factor::new(m);
        let row_of = lu.factorize(&columns).ok()?;
        let mut by_row = head.clone();
        for (v, r) in head.into_iter().zip(row_of) {
            by_row[r as usize] = v;
        }
        Some(System::Factored(by_row, lu))
    }

    /// The basic variable of every row.
    fn head(&self) -> &[Var] {
        match self {
            System::Lifted(lifting) => lifting.head(),
            System::Factored(head, _) => head,
        }
    }

    /// The `x` with `B x = b`, by row, or the `y` with `y B = b` if `transposed`.
    fn solve(&mut self, b: Vec<Rational>, transposed: bool) -> Vec<Rational> {
        match self {
            System::Lifted(lifting) => lifting.solve_unscaled(b, transposed),
            System::Factored(_, lu) => {
                let mut x = SparseVec::new(b.len());
                for (i, b) in (0u32..).zip(b).filter(|(_, b)| !b.is_zero()) {
                    x.insert(i, b);
                }
                if transposed {
                    lu.btran(&mut x, None);
                } else {
                    lu.ftran(&mut x, None);
                }
                x.val
            }
        }
    }
}

/// All variables with their states.
fn states<'a>(
    form: &Form<Rational>,
    basis: &'a LpBasis,
) -> impl Iterator<Item = (Var, BasisState)> + use<'a> {
    let states = basis.variables.iter().chain(&basis.constraints);
    variables(form.sizes()).zip(states.copied())
}

/// The numbers `t` around 0 that satisfy all conditions seen so far.
#[derive(Default)]
struct Interval(Range);

impl Interval {
    /// `t` stays on this side of `end`: below it if `above` is false.
    fn limit(&mut self, end: Rational, above: bool) {
        let (now, further) = if above {
            (&mut self.0.0, Ordering::Greater)
        } else {
            (&mut self.0.1, Ordering::Less)
        };
        if now.as_ref().is_none_or(|now| end.cmp(now) == further) {
            *now = Some(end);
        }
    }

    /// The same around `x`.
    fn around(self, x: &Rational) -> Range {
        let (lower, upper) = self.0;
        (lower.map(|t| x + &t), upper.map(|t| x + &t))
    }
}

/// An optimal basis of a minimization with its solution.
pub(super) struct Optimum<'a> {
    form: &'a Form<Rational>,
    basis: &'a LpBasis,
    system: System<'a>,
    /// The values of the basic variables, by row.
    values: Vec<Rational>,
    duals: Vec<Rational>,
}

impl<'a> Optimum<'a> {
    /// `None` if the basis does not fit the program or is not optimal for it.
    pub(super) fn new(form: &'a Form<Rational>, basis: &'a LpBasis) -> Option<Self> {
        let [n, m] = form.sizes();
        if [basis.variables.len(), basis.constraints.len()] != [n, m] {
            return None;
        }
        let mut system = System::new(form, basis)?;
        let ticker = Ticker::new();
        let mut b = vec![Rational::zero(); m];
        for (v, s) in states(form, basis) {
            let there = match s {
                BasisState::Basic => continue,
                BasisState::Lower => form.lower[v].is_some(),
                BasisState::Upper => form.upper[v].is_some(),
                BasisState::Free => form.lower[v].is_none() && form.upper[v].is_none(),
            };
            if !there {
                return None;
            }
            let Some(x) = form.bound(v, s).filter(|x| !x.is_zero()) else {
                continue;
            };
            if v.side() == 0 {
                let (rows, values) = form.column(v.index());
                for (&i, a) in rows.iter().zip(values) {
                    ticker.tick();
                    b[i as usize] = &b[i as usize] - &(a * x);
                }
            } else {
                b[v.index()] = &b[v.index()] + x;
            }
        }
        let values = system.solve(b, false);
        let costs = system.head().iter().map(|v| form.cost[*v].clone());
        let costs = costs.collect();
        let duals = system.solve(costs, true);
        let optimum = Optimum {
            form,
            basis,
            system,
            values,
            duals,
        };
        optimum.is_optimal().then_some(optimum)
    }

    fn is_optimal(&self) -> bool {
        let form = self.form;
        let feasible = self.system.head().iter().zip(&self.values).all(|(&v, x)| {
            form.lower[v].as_ref().is_none_or(|l| l <= x)
                && form.upper[v].as_ref().is_none_or(|u| x <= u)
        });
        let ticker = Ticker::new();
        feasible
            && self.nonbasic().all(|(v, s)| {
                ticker.tick();
                let sign = self.reduced_cost(v).signum();
                match s {
                    _ if form.is_fixed(v) => true,
                    BasisState::Lower => sign != Ordering::Less,
                    BasisState::Upper => sign != Ordering::Greater,
                    BasisState::Free | BasisState::Basic => sign == Ordering::Equal,
                }
            })
    }

    fn nonbasic(&self) -> impl Iterator<Item = (Var, BasisState)> + use<'a> {
        states(self.form, self.basis).filter(|(_, s)| *s != BasisState::Basic)
    }

    /// `y` times the column of a variable.
    fn price(&self, y: &[Rational], v: Var) -> Rational {
        if v.side() == 0 {
            self.form.dot(y, v.index())
        } else {
            -&y[v.index()]
        }
    }

    fn reduced_cost(&self, v: Var) -> Rational {
        &self.form.cost[v] - &self.price(&self.duals, v)
    }

    /// The row of a basic variable.
    fn row(&self, v: Var) -> Option<usize> {
        self.system.head().iter().position(|&h| h == v)
    }

    fn unit(&self, i: usize) -> Vec<Rational> {
        let mut unit = vec![Rational::zero(); self.values.len()];
        unit[i] = Rational::one();
        unit
    }

    /// The right-hand sides of row `i` for which the basis is optimal.
    pub(super) fn rhs(mut self, i: usize) -> Range {
        let v = Var::logical(i);
        let form = self.form;
        if let Some(r) = self.row(v) {
            // The solution stays as it is, on the right side of the bound.
            let x = &self.values[r];
            let side = |b: &Option<Rational>| b.is_some().then(|| x.clone());
            return (side(&form.upper[v]), side(&form.lower[v]));
        }
        let unit = self.unit(i);
        let rates = self.system.solve(unit, false);
        let mut range = Interval::default();
        for ((&v, x), rate) in self.system.head().iter().zip(&self.values).zip(&rates) {
            if rate.is_zero() {
                continue;
            }
            for (bound, upper) in [(&form.lower[v], false), (&form.upper[v], true)] {
                if let Some(b) = bound {
                    range.limit(&(b - x) / rate, rate.is_negative() == upper);
                }
            }
        }
        let rhs = form.lower[v].as_ref().or(form.upper[v].as_ref());
        range.around(rhs.expect("a constraint has a right-hand side"))
    }

    /// The costs of structural variable `j` for which the basis is optimal.
    pub(super) fn cost(mut self, j: usize) -> Range {
        let q = Var::structural(j);
        let mut range = Interval::default();
        if let Some(r) = self.row(q) {
            let unit = self.unit(r);
            let row = self.system.solve(unit, true);
            let ticker = Ticker::new();
            for (v, s) in self.nonbasic() {
                ticker.tick();
                let rate = self.price(&row, v);
                if rate.is_zero() || self.form.is_fixed(v) {
                    continue;
                }
                // The reduced cost falls by the rate.
                let end = &self.reduced_cost(v) / &rate;
                match s {
                    BasisState::Lower => range.limit(end, rate.is_negative()),
                    BasisState::Upper => range.limit(end, rate.is_positive()),
                    BasisState::Free | BasisState::Basic => {
                        range.limit(end.clone(), false);
                        range.limit(end, true);
                    }
                }
            }
        } else if !self.form.is_fixed(q) {
            let end = -&self.reduced_cost(q);
            let state = self.basis.variables[j];
            if state != BasisState::Upper {
                range.limit(end.clone(), true);
            }
            if state != BasisState::Lower {
                range.limit(end, false);
            }
        }
        range.around(&self.form.cost[q])
    }
}

#[cfg(test)]
mod tests {
    use super::super::{LinearProgram, Relation};
    use super::*;

    /// Coefficients that are multiples of the prime make every basis singular modulo it.
    #[test]
    fn a_basis_that_cannot_be_lifted_has_the_same_ranges() {
        let r = |v: i64| Rational::from(v);
        let program = |unit: i64| {
            let mut lp = LinearProgram::maximize();
            let x = lp.add_variable(r(3), Some(r(0)), Some(r(3))).unwrap();
            let y = lp.add_variable(r(2), Some(r(0)), None).unwrap();
            for (a, b) in [(1, 4), (3, 9)] {
                let row = [(x, r(unit)), (y, &r(unit) * &r(a))];
                let rhs = &r(unit) * &r(b);
                lp.add_constraint(row, Relation::LessEqual, rhs).unwrap();
            }
            lp
        };
        let prime = (1i64 << 62) - 57;
        let (plain, large) = (program(1), program(prime));
        let (s, t) = (plain.solve().unwrap(), large.solve().unwrap());
        assert_eq!(s.basis(), t.basis());
        assert!(Lifting::new(&large.form(), t.basis()).is_none());
        for i in 0..2 {
            let times = |x: Option<Rational>| x.map(|x| &x * &r(prime));
            let (lower, upper) = s.rhs_range(&plain, i).unwrap();
            assert_eq!(t.rhs_range(&large, i), Ok((times(lower), times(upper))));
            assert_eq!(t.cost_range(&large, i), s.cost_range(&plain, i));
        }
    }
}
