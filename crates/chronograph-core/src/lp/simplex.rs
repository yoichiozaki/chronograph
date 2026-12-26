//! The bounded-variable primal simplex method, generic over `f64` (guidance) and [`Rational`]
//! (exact).
//!
//! Computational form: structural columns `x_0 … x_{n-1}` and one logical variable per row,
//! `s_i = a_i · x`, so that `A x - s = 0` and every condition is a bound on a variable (a row
//! `a_i · x ≤ b` is the bound `s_i ≤ b`). Nonbasic variables sit at a finite bound, or at zero
//! when free. Phase 1 minimizes the sum of the bound violations of the basic variables
//! (Wolfe's composite method, stopping at the first breakpoint), so it can start from any
//! basis, which is what the exact solve receives from the floating-point one; phase 2 minimizes
//! the costs.
//!
//! Pricing follows Dantzig's rule (largest reduced cost); after a run of degenerate pivots it
//! switches to Bland's rule (smallest index, ties in the ratio test to the smallest index) until
//! the objective moves again, which rules out cycling (Bland 1977). The floating-point engine
//! prices partially and uses Harris's two-pass ratio test with tolerances.
//!
//! The floating-point engine only ever proposes a basis ([`guide`]), so it may fail but must not
//! panic, run on for long or mislead: it stops at the first number that leaves the range of
//! `f64`, whose basis is then not used, and after a number of pivots that the size of the program
//! bounds.

use std::cmp::Ordering;

use super::lu::{Factor, Singular, factor};
use super::num::Num;
use crate::rational::Rational;

/// Consecutive degenerate pivots after which pricing switches to Bland's rule.
pub(crate) const ANTI_CYCLING_RUN: u32 = 25;

/// A linear program in computational form.
#[derive(Debug, Clone)]
pub(crate) struct Form<T> {
    pub(crate) m: usize,
    pub(crate) n: usize,
    /// Structural columns, compressed: column `j` is `index/value[start[j]..start[j + 1]]`.
    pub(crate) start: Vec<usize>,
    pub(crate) index: Vec<u32>,
    pub(crate) value: Vec<T>,
    /// Costs, lower and upper bounds of the `n + m` variables (logicals cost nothing).
    pub(crate) cost: Vec<T>,
    pub(crate) lower: Vec<Option<T>>,
    pub(crate) upper: Vec<Option<T>>,
}

impl<T: Num> Form<T> {
    /// `y · a_j` for variable `j` (a logical's column is `-e_i`).
    pub(crate) fn dot(&self, y: &[T], j: usize) -> T {
        if j >= self.n {
            return y[j - self.n].neg();
        }
        let mut s = T::zero();
        for e in self.start[j]..self.start[j + 1] {
            let yi = &y[self.index[e] as usize];
            if !yi.is_zero() {
                s.add_mul(&self.value[e], yi);
            }
        }
        s
    }

    /// The column of variable `j` as `(row, value)` pairs.
    pub(crate) fn column(&self, j: usize) -> Vec<(u32, T)> {
        if j >= self.n {
            return vec![((j - self.n) as u32, T::one().neg())];
        }
        (self.start[j]..self.start[j + 1])
            .map(|e| (self.index[e], self.value[e].clone()))
            .collect()
    }

    fn fixed(&self, j: usize) -> bool {
        matches!((&self.lower[j], &self.upper[j]), (Some(l), Some(u)) if l == u)
    }
}

impl Form<Rational> {
    /// The same program in `f64`, `None` if a number is beyond its range.
    fn to_f64(&self) -> Option<Form<f64>> {
        let number = |v: &Rational| Some(v.to_f64()).filter(|x| x.is_finite());
        let bound = |v: &Option<Rational>| match v {
            Some(v) => number(v).map(Some),
            None => Some(None),
        };
        Some(Form {
            m: self.m,
            n: self.n,
            start: self.start.clone(),
            index: self.index.clone(),
            value: self.value.iter().map(number).collect::<Option<_>>()?,
            cost: self.cost.iter().map(number).collect::<Option<_>>()?,
            lower: self.lower.iter().map(bound).collect::<Option<_>>()?,
            upper: self.upper.iter().map(bound).collect::<Option<_>>()?,
        })
    }
}

/// The place of a variable relative to the basis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Basic,
    Lower,
    Upper,
    /// Nonbasic at zero: a free variable.
    Zero,
}

/// A starting basis: the state of every structural variable and of every row's logical.
#[derive(Clone, Debug, Default)]
pub(crate) struct Hint {
    pub(crate) cols: Vec<State>,
    pub(crate) rows: Vec<State>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    One,
    Two,
}

/// How a phase ended.
#[derive(Debug)]
pub(crate) enum End<T> {
    /// No improving variable: optimal for the phase (in phase 1, feasible or infeasible).
    Optimal,
    /// Phase 2: variable `q` improves without limit in direction `dir` (`+1` or `-1`); `alpha`
    /// is its column in the basis.
    Unbounded { q: usize, dir: i8, alpha: Vec<T> },
    /// The pivot limit was reached, or rounding left the floating-point engine without a step.
    Stopped,
    /// Floating point only: a number left the range of `f64`, so the basis means nothing.
    Overflow,
}

/// Work counters.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Work {
    pub(crate) pivots: u64,
    pub(crate) degenerate: u64,
    pub(crate) bland: u64,
    pub(crate) refactors: u64,
    pub(crate) repairs: u64,
}

const PRIMAL_TOL: f64 = 1e-9;
const DUAL_TOL: f64 = 1e-9;
const PIVOT_TOL: f64 = 1e-9;

pub(crate) struct Simplex<'a, T: Num> {
    f: &'a Form<T>,
    basic: Vec<usize>,
    state: Vec<State>,
    x: Vec<T>,
    lu: Factor<T>,
    pub(crate) work: Work,
    degenerate_run: u32,
    bland: bool,
    cursor: usize,
}

/// Whether every value is a number (exact ones always are).
fn finite<T: Num>(values: &[T]) -> bool {
    T::EXACT || values.iter().all(|v| v.approx().is_finite())
}

fn bound_value<T: Num>(f: &Form<T>, j: usize, s: State) -> T {
    match s {
        State::Lower => f.lower[j].clone().expect("finite lower bound"),
        State::Upper => f.upper[j].clone().expect("finite upper bound"),
        State::Zero | State::Basic => T::zero(),
    }
}

/// The nonbasic state a variable can take: `preferred` if its bound is finite, else the other
/// bound, else zero.
fn nonbasic_state<T: Num>(f: &Form<T>, j: usize, preferred: State) -> State {
    let (lo, up) = (f.lower[j].is_some(), f.upper[j].is_some());
    match preferred {
        State::Upper if up => State::Upper,
        State::Lower if lo => State::Lower,
        _ if lo => State::Lower,
        _ if up => State::Upper,
        _ => State::Zero,
    }
}

impl<'a, T: Num> Simplex<'a, T> {
    /// A simplex state on `f` starting from `hint` (or the basis of logicals). Inconsistent
    /// hints are repaired: extra basic variables become nonbasic, missing ones are replaced by
    /// logicals, and a singular basis trades its dependent columns for logicals.
    pub(crate) fn new(f: &'a Form<T>, hint: Option<&Hint>) -> Self {
        let (m, n) = (f.m, f.n);
        let mut state: Vec<State> = Vec::with_capacity(n + m);
        let mut basic = Vec::with_capacity(m);
        match hint {
            Some(h) if h.cols.len() == n && h.rows.len() == m => {
                for (j, &s) in h.cols.iter().chain(&h.rows).enumerate() {
                    if s == State::Basic && basic.len() < m {
                        basic.push(j);
                        state.push(State::Basic);
                    } else {
                        let s = if s == State::Basic { State::Lower } else { s };
                        state.push(nonbasic_state(f, j, s));
                    }
                }
                // Too few basic variables: complete with logicals of rows not yet covered.
                if basic.len() < m {
                    for i in 0..m {
                        if basic.len() == m {
                            break;
                        }
                        if state[n + i] != State::Basic {
                            state[n + i] = State::Basic;
                            basic.push(n + i);
                        }
                    }
                }
            }
            _ => {
                for j in 0..n {
                    state.push(nonbasic_state(f, j, State::Lower));
                }
                for i in 0..m {
                    state.push(State::Basic);
                    basic.push(n + i);
                }
            }
        }
        let mut work = Work::default();
        let lu = Self::factor_repairing(f, &mut basic, &mut state, &mut work);
        let mut s = Simplex {
            f,
            basic,
            state,
            x: vec![T::zero(); n + m],
            lu,
            work,
            degenerate_run: 0,
            bland: false,
            cursor: 0,
        };
        s.recompute();
        s
    }

    fn factor_repairing(
        f: &Form<T>,
        basic: &mut [usize],
        state: &mut [State],
        work: &mut Work,
    ) -> Factor<T> {
        loop {
            let cols: Vec<Vec<(u32, T)>> = basic.iter().map(|&j| f.column(j)).collect();
            match factor(f.m, &cols) {
                Ok(lu) => {
                    work.refactors += 1;
                    return lu;
                }
                Err(Singular { rows, cols }) => {
                    work.repairs += 1;
                    for (r, pos) in rows.into_iter().zip(cols) {
                        let out = basic[pos];
                        state[out] = nonbasic_state(f, out, State::Lower);
                        basic[pos] = f.n + r;
                        state[f.n + r] = State::Basic;
                    }
                }
            }
        }
    }

    /// Basic values from the nonbasic ones: `B x_B = -Σ a_j x_j` over the nonbasic `j`.
    fn recompute(&mut self) {
        let (m, n) = (self.f.m, self.f.n);
        let mut rhs = vec![T::zero(); m];
        for j in 0..n + m {
            if self.state[j] == State::Basic {
                continue;
            }
            let v = bound_value(self.f, j, self.state[j]);
            if !v.is_zero() {
                for (r, a) in self.f.column(j) {
                    rhs[r as usize].sub_mul(&a, &v);
                }
            }
            self.x[j] = v;
        }
        let xb = self.lu.ftran(rhs);
        for (r, v) in xb.into_iter().enumerate() {
            self.x[self.basic[r]] = v;
        }
    }

    fn refactor(&mut self) {
        let mut work = self.work;
        self.lu = Self::factor_repairing(self.f, &mut self.basic, &mut self.state, &mut work);
        self.work = work;
        self.recompute();
    }

    /// The basis as a hint (to warm-start another solve).
    pub(crate) fn hint(&self) -> Hint {
        Hint {
            cols: self.state[..self.f.n].to_vec(),
            rows: self.state[self.f.n..].to_vec(),
        }
    }

    pub(crate) fn values(&self) -> &[T] {
        &self.x
    }

    pub(crate) fn basic(&self) -> &[usize] {
        &self.basic
    }

    pub(crate) fn state(&self, j: usize) -> State {
        self.state[j]
    }

    /// `-1` below the lower bound, `1` above the upper bound, `0` within them.
    fn violation(&self, j: usize) -> i8 {
        let x = &self.x[j];
        let tol = |b: &T| PRIMAL_TOL * (1.0 + b.approx().abs());
        if let Some(l) = &self.f.lower[j] {
            let below = if T::EXACT {
                x.cmp(l) == Ordering::Less
            } else {
                x.approx() < l.approx() - tol(l)
            };
            if below {
                return -1;
            }
        }
        if let Some(u) = &self.f.upper[j] {
            let above = if T::EXACT {
                x.cmp(u) == Ordering::Greater
            } else {
                x.approx() > u.approx() + tol(u)
            };
            if above {
                return 1;
            }
        }
        0
    }

    /// Whether some basic variable violates a bound.
    pub(crate) fn infeasible(&self) -> bool {
        self.basic.iter().any(|&j| self.violation(j) != 0)
    }

    fn phase_cost(&self, j: usize, phase: Phase) -> T {
        match phase {
            Phase::Two => self.f.cost[j].clone(),
            Phase::One => {
                if self.state[j] != State::Basic {
                    return T::zero();
                }
                match self.violation(j) {
                    -1 => T::one().neg(),
                    1 => T::one(),
                    _ => T::zero(),
                }
            }
        }
    }

    /// The duals of `phase`: `y^T B = c_B^T`.
    pub(crate) fn duals(&self, phase: Phase) -> Vec<T> {
        let cb: Vec<T> = self
            .basic
            .iter()
            .map(|&j| self.phase_cost(j, phase))
            .collect();
        self.lu.btran(cb)
    }

    /// The reduced cost of variable `j` under duals `y`.
    pub(crate) fn reduced_cost(&self, y: &[T], j: usize, phase: Phase) -> T {
        self.phase_cost(j, phase).sub(&self.f.dot(y, j))
    }

    /// Direction in which nonbasic `j` with reduced cost `d` improves the objective, if any.
    fn improving(&self, j: usize, d: &T) -> Option<i8> {
        let negative = if T::EXACT {
            d.sign() == Ordering::Less
        } else {
            d.approx() < -DUAL_TOL
        };
        let positive = if T::EXACT {
            d.sign() == Ordering::Greater
        } else {
            d.approx() > DUAL_TOL
        };
        match self.state[j] {
            State::Lower if negative => Some(1),
            State::Upper if positive => Some(-1),
            State::Zero if negative => Some(1),
            State::Zero if positive => Some(-1),
            _ => None,
        }
    }

    /// The entering variable and its direction, or `None` at optimality.
    fn price(&mut self, y: &[T], phase: Phase) -> Option<(usize, i8)> {
        let total = self.f.n + self.f.m;
        // Partial pricing saves time where steps make progress. After a degenerate one it only
        // prolongs the run, up to cycling, so all columns are read as the exact engine does.
        let chunk = if T::EXACT || total <= 2000 || self.degenerate_run > 0 {
            total
        } else {
            (total / 8).max(1000)
        };
        let mut best: Option<(usize, i8, T)> = None;
        let mut scanned = 0;
        // Bland's rule takes the smallest index of all.
        let mut j = if T::EXACT || self.bland {
            0
        } else {
            self.cursor % total.max(1)
        };
        while scanned < total {
            crate::cancel::poll();
            if self.state[j] != State::Basic && !self.f.fixed(j) {
                let d = self.reduced_cost(y, j, phase);
                if let Some(dir) = self.improving(j, &d) {
                    if self.bland {
                        best = Some((j, dir, d));
                        break;
                    }
                    let better = match &best {
                        None => true,
                        Some((bj, _, bd)) => match d.abs_cmp(bd) {
                            Ordering::Greater => true,
                            Ordering::Equal => j < *bj,
                            Ordering::Less => false,
                        },
                    };
                    if better {
                        best = Some((j, dir, d));
                    }
                }
            }
            scanned += 1;
            j += 1;
            if j == total {
                j = 0;
            }
            if !T::EXACT && scanned % chunk == 0 && best.is_some() {
                break;
            }
        }
        self.cursor = j;
        best.map(|(j, dir, _)| (j, dir))
    }

    /// The step length and what limits it: `None` for the entering variable's own opposite
    /// bound, `Some((position, to_upper))` for a basic variable reaching a bound. `None`
    /// overall when nothing limits the step.
    #[allow(clippy::type_complexity)]
    fn ratio(
        &self,
        q: usize,
        dir: i8,
        alpha: &[T],
        phase: Phase,
    ) -> Option<(T, Option<(usize, bool)>)> {
        // (ratio, limiting variable index, |alpha| for floats, position and side)
        let mut cands: Vec<(T, usize, f64, Option<(usize, bool)>)> = Vec::new();
        if let (Some(l), Some(u)) = (&self.f.lower[q], &self.f.upper[q]) {
            cands.push((u.sub(l), q, f64::INFINITY, None));
        }
        for (r, a) in alpha.iter().enumerate() {
            if a.is_zero() || (!T::EXACT && a.approx().abs() <= PIVOT_TOL) {
                continue;
            }
            let j = self.basic[r];
            // The basic variable changes by `-dir · a · t`.
            let up = (a.sign() == Ordering::Less) == (dir > 0);
            let rate_abs = if a.sign() == Ordering::Less {
                a.neg()
            } else {
                a.clone()
            };
            let xj = &self.x[j];
            let v = if phase == Phase::One {
                self.violation(j)
            } else {
                0
            };
            let target: Option<(&T, bool)> = match (v, up) {
                (0, true) => self.f.upper[j].as_ref().map(|u| (u, true)),
                (0, false) => self.f.lower[j].as_ref().map(|l| (l, false)),
                // Below its lower bound and rising: becomes feasible there and may leave.
                (-1, true) => self.f.lower[j].as_ref().map(|l| (l, false)),
                (1, false) => self.f.upper[j].as_ref().map(|u| (u, true)),
                _ => None,
            };
            if let Some((b, to_upper)) = target {
                let gap = if up { b.sub(xj) } else { xj.sub(b) };
                let gap = if !T::EXACT && gap.sign() == Ordering::Less {
                    T::zero()
                } else {
                    gap
                };
                cands.push((gap.div(&rate_abs), j, a.approx().abs(), Some((r, to_upper))));
            }
        }
        if cands.is_empty() {
            return None;
        }
        let pick = if T::EXACT {
            // The smallest ratio; ties to the smallest variable index (Bland).
            cands
                .iter()
                .min_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)))
                .expect("nonempty")
        } else {
            // Harris: the largest pivot among the ratios within the relaxed minimum, or under
            // Bland's rule the smallest index among those with a pivot worth dividing by.
            let relaxed = cands
                .iter()
                .map(|c| c.0.approx() + PRIMAL_TOL / c.2.max(PIVOT_TOL))
                .fold(f64::INFINITY, f64::min);
            let within = || cands.iter().filter(|c| c.0.approx() <= relaxed);
            let largest = within().map(|c| c.2).fold(0.0, f64::max);
            within()
                .filter(|c| c.2 == largest || (self.bland && c.2 >= 0.01 * largest))
                .min_by_key(|c| c.1)
                .unwrap_or(&cands[0])
        };
        Some((pick.0.clone(), pick.3))
    }

    /// Runs `phase` until it ends or `limit` pivots were made.
    pub(crate) fn run(&mut self, phase: Phase, limit: Option<u64>) -> End<T> {
        let start = self.work.pivots;
        loop {
            if !finite(&self.x) {
                return End::Overflow;
            }
            if phase == Phase::One && !self.infeasible() {
                return End::Optimal;
            }
            if limit.is_some_and(|l| self.work.pivots - start >= l) {
                return End::Stopped;
            }
            let y = self.duals(phase);
            if !finite(&y) {
                return End::Overflow;
            }
            let Some((q, dir)) = self.price(&y, phase) else {
                return End::Optimal;
            };
            let mut column = vec![T::zero(); self.f.m];
            for (r, a) in self.f.column(q) {
                column[r as usize] = a;
            }
            let alpha = self.lu.ftran(column);
            if !finite(&alpha) {
                return End::Overflow;
            }
            let Some((t, leave)) = self.ratio(q, dir, &alpha, phase) else {
                if phase == Phase::One {
                    // Impossible in exact arithmetic (the phase-1 objective is bounded).
                    return End::Stopped;
                }
                return End::Unbounded { q, dir, alpha };
            };
            if !finite(std::slice::from_ref(&t)) {
                return End::Overflow;
            }
            self.pivot(q, dir, &alpha, &t, leave);
        }
    }

    fn pivot(&mut self, q: usize, dir: i8, alpha: &[T], t: &T, leave: Option<(usize, bool)>) {
        self.work.pivots += 1;
        // The rule that selected this pivot; the step below decides the rule of the next one.
        if self.bland {
            self.work.bland += 1;
        }
        let degenerate = if T::EXACT {
            t.is_zero()
        } else {
            t.approx().abs() <= 1e-12
        };
        if degenerate {
            self.work.degenerate += 1;
            self.degenerate_run += 1;
            if self.degenerate_run >= ANTI_CYCLING_RUN {
                self.bland = true;
            }
        } else {
            self.degenerate_run = 0;
            self.bland = false;
        }
        if !t.is_zero() {
            let step = if dir > 0 { t.clone() } else { t.neg() };
            self.x[q] = self.x[q].add(&step);
            for (r, a) in alpha.iter().enumerate() {
                if !a.is_zero() {
                    let j = self.basic[r];
                    self.x[j].sub_mul(a, &step);
                }
            }
        }
        match leave {
            None => {
                let to = if dir > 0 { State::Upper } else { State::Lower };
                self.state[q] = to;
                self.x[q] = bound_value(self.f, q, to);
            }
            Some((r, to_upper)) => {
                let out = self.basic[r];
                let to = if to_upper { State::Upper } else { State::Lower };
                self.state[out] = to;
                self.x[out] = bound_value(self.f, out, to);
                self.basic[r] = q;
                self.state[q] = State::Basic;
                self.lu.update(r, alpha);
                if self.lu.wants_refactor() {
                    self.refactor();
                }
            }
        }
    }
}

/// What a floating-point solve found for the exact one.
#[derive(Debug, Default)]
pub(crate) struct Guide {
    /// The basis it ended with: a start for the exact simplex. `None` if the program or its solve
    /// left the range of `f64`.
    pub(crate) basis: Option<Hint>,
    /// The duals of that basis, if it is optimal in floating point.
    pub(crate) duals: Option<Vec<f64>>,
    pub(crate) work: Work,
}

/// Solves `form` in floating point, from the basis `start` or that of the logicals.
pub(crate) fn guide(form: &Form<Rational>, start: Option<&Hint>) -> Guide {
    let Some(float) = form.to_f64() else {
        return Guide::default();
    };
    // Far beyond what programs need, unless rounding keeps the simplex from ending. A small one
    // must not pay for 10,000 pivots, which cost more than solving it exactly.
    let size = (form.m + form.n) as u64;
    let limit = (200 * size).min(20 * size + 10_000);
    let mut s = Simplex::<f64>::new(&float, start);
    let mut end = s.run(Phase::One, Some(limit));
    let mut duals = None;
    if matches!(end, End::Optimal) && !s.infeasible() {
        end = s.run(Phase::Two, Some(limit - s.work.pivots));
        if matches!(end, End::Optimal) {
            duals = Some(s.duals(Phase::Two));
        }
    }
    Guide {
        basis: (!matches!(end, End::Overflow)).then(|| s.hint()),
        duals,
        work: s.work,
    }
}

trait AbsCmp {
    fn abs_cmp(&self, other: &Self) -> Ordering;
}

impl<T: Num> AbsCmp for T {
    fn abs_cmp(&self, other: &Self) -> Ordering {
        if T::EXACT {
            let a = if self.sign() == Ordering::Less {
                self.neg()
            } else {
                self.clone()
            };
            let b = if other.sign() == Ordering::Less {
                other.neg()
            } else {
                other.clone()
            };
            a.cmp(&b)
        } else {
            self.approx().abs().total_cmp(&other.approx().abs())
        }
    }
}
