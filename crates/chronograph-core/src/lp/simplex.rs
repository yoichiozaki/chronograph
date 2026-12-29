//! The bounded-variable simplex methods, primal and dual, generic over `f64` (guidance) and
//! [`Rational`] (exact), on the computational form of [`super::form`].
//!
//! [`Simplex::solve`] can start from any basis. While a basic variable violates a bound, the *dual*
//! method repairs that. It needs reduced costs of the right sign, so a variable whose reduced cost
//! has the wrong one moves to its other bound or, for the time being, gets another cost. From the
//! feasible basis that this ends with, the *primal* method minimizes the costs as they are. After a
//! change of right-hand sides or bounds the last optimal basis still has the right signs, and the
//! dual method alone leads to the new optimum; after a change of costs or with new columns it is
//! still feasible, and the primal method alone does.
//!
//! **Pricing.** Both methods want the steepest edge. The dual method knows it: the lengths of the
//! rows of the inverse can be updated from pivot to pivot (Forrest and Goldfarb 1992). The primal
//! method estimates it by devex weights (Harris 1973). The exact dual method, which only corrects
//! what rounding got wrong, saves itself the update and takes the largest infeasibility.
//!
//! **Degeneracy.** In floating point the dual method works with costs that are changed a little at
//! random (from a fixed seed), which breaks the ties that it would stall on; the primal method
//! corrects the few signs that are wrong for the true costs. In either arithmetic and method, a run
//! of degenerate pivots leads to Bland's rule (smallest index, ties in the ratio test to the smallest
//! index) until the objective moves again, which rules out cycling (Bland 1977). So both end on exact
//! numbers, and with them the solve.
//!
//! The floating-point engine only ever proposes a basis ([`guide`]), so it may fail but must not
//! panic, run on for long or mislead: it gives up a basis whose numbers left the range of `f64`, and
//! stops after a number of pivots that the size of the program bounds.

use std::cmp::Ordering;

use super::form::{Form, PerVar, Var, variables};
use super::lift::Claim;
use super::lu::{Column, Entries, Factor, Lists, SparseVec};
use super::num::Num;
use super::{BasisState as State, LpBasis};
use crate::algorithms::rng::Rng;
use crate::cancel;
use crate::error::{Error, Result};
use crate::rational::Rational;

/// Consecutive degenerate pivots after which pricing switches to Bland's rule.
pub(crate) const ANTI_CYCLING_RUN: u32 = 25;

const PRIMAL_TOL: f64 = 1e-9;
const DUAL_TOL: f64 = 1e-9;
/// The smallest entry to pivot on in `f64`, if there is nothing against it.
pub(crate) const PIVOT_TOL: f64 = 1e-9;
/// Size of the changes to the costs that keep the dual method from stalling, relative to the costs.
const PERTURBATION: f64 = 5e-7;
/// Lower limit of the weights of the dual method, which rounding could make negative.
const LEAST_WEIGHT: f64 = 1e-4;

/// How a solve ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The basis is optimal.
    Optimal,
    /// The basic variable of `row` is above its upper bound (or below its lower one), and nothing
    /// can move it there: the row of the inverse in [`Simplex::rho`] proves it.
    Infeasible { row: usize, above: bool },
    /// Variable `q` improves the objective without limit in this direction; [`Simplex::alpha`] is its
    /// column in the basis.
    Unbounded { q: Var, up: bool },
    /// The pivot limit was reached.
    Stopped,
    /// Floating point only: a number left the range of `f64`, so the basis means nothing.
    Overflow,
}

/// Work counters.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Work {
    pub(crate) pivots: u64,
    /// Pivots that Bland's rule selected.
    pub(crate) bland: u64,
    pub(crate) refactors: u64,
    pub(crate) repairs: u64,
    /// Floating-point solves that looked again at what the exact solution at a basis refuted.
    pub(crate) refinements: u64,
}

/// The pivots that a call may take, of both engines together.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Budget {
    max: Option<u32>,
    used: u64,
}

impl Budget {
    pub(crate) fn new(max: Option<u32>) -> Self {
        Budget { max, used: 0 }
    }

    /// The limit of the next solve, which has one of its `own` or none. It is one pivot more than what
    /// is left: a solve that ends with the last pivot has to be told from one that needs another.
    pub(crate) fn limit(&self, own: Option<u64>) -> Option<u64> {
        let left = self.max.map(|max| u64::from(max) - self.used + 1);
        own.into_iter().chain(left).min()
    }

    /// Counts the pivots of a solve; [`Error::NoConvergence`] if these are more than were left.
    pub(crate) fn spend(&mut self, pivots: u64) -> Result<()> {
        self.used += pivots;
        match self.max {
            Some(max) if self.used > u64::from(max) => Err(Error::NoConvergence(max)),
            _ => Ok(()),
        }
    }
}

impl Work {
    pub(crate) fn add(&mut self, more: &Work) {
        self.pivots += more.pivots;
        self.bland += more.bland;
        self.refactors += more.refactors;
        self.repairs += more.repairs;
        self.refinements += more.refinements;
    }
}

/// Whether every value is a number (exact ones always are).
fn finite<'a, T: Num + 'a>(values: impl IntoIterator<Item = &'a T>) -> bool {
    T::EXACT || values.into_iter().all(|v| v.approx().is_finite())
}

/// How far a value in `f64` may be beyond the bound `b`.
fn tolerance(b: f64) -> f64 {
    PRIMAL_TOL * (1.0 + b.abs())
}

/// Whether `x` is below the bound `b`, for `f64` by more than the tolerance.
fn is_below<T: Num>(x: &T, b: &T) -> bool {
    if T::EXACT {
        x.cmp(b) == Ordering::Less
    } else {
        x.approx() < b.approx() - tolerance(b.approx())
    }
}

fn is_above<T: Num>(x: &T, b: &T) -> bool {
    if T::EXACT {
        x.cmp(b) == Ordering::Greater
    } else {
        x.approx() > b.approx() + tolerance(b.approx())
    }
}

/// The size of a nonzero number for comparisons between candidates: positive and finite.
fn magnitude<T: Num>(v: &T) -> f64 {
    v.approx().abs().clamp(f64::MIN_POSITIVE, f64::MAX)
}

/// The direction in which a nonbasic variable with reduced cost `d` improves the objective, if it can.
fn improving<T: Num>(moves: i8, d: &T) -> Option<bool> {
    let (down, up) = if T::EXACT {
        let sign = d.sign();
        (sign == Ordering::Greater, sign == Ordering::Less)
    } else {
        (d.approx() > DUAL_TOL, d.approx() < -DUAL_TOL)
    };
    match moves {
        1 | 2 if up => Some(true),
        -1 | 2 if down => Some(false),
        _ => None,
    }
}

/// What may end a step: a basic variable that reaches a bound (primal method) or a nonbasic one whose
/// reduced cost reaches zero (dual method).
struct Candidate<T> {
    variable: Var,
    /// The row of a basic variable, and whether its bound is the upper one.
    row: usize,
    above: bool,
    /// The absolute value of the entry to pivot on.
    size: T,
    /// The length of the step until then.
    ratio: T,
}

impl<T: Num> Candidate<T> {
    /// The longest step after which it has passed its end by no more than the tolerance.
    fn limit(&self, tolerance: f64) -> T {
        if T::EXACT {
            self.ratio.clone()
        } else {
            T::from_f64(self.ratio.approx() + tolerance / self.size.approx())
        }
    }

    fn within(&self, limit: &T) -> bool {
        self.ratio.cmp(limit) != Ordering::Greater
    }
}

/// The shortest of the limits.
fn nearest<T: Num>(candidates: &[Candidate<T>], tolerance: f64) -> Option<T> {
    let limits = candidates.iter().map(|c| c.limit(tolerance));
    limits.min_by(|a, b| a.cmp(b))
}

/// What to pivot on among candidates that end the step at nearly the same time (Harris 1973): for
/// `f64` the largest entry, otherwise, and by Bland's rule, the smallest variable.
fn best<'a, T: Num>(
    group: impl Iterator<Item = &'a Candidate<T>> + Clone,
    bland: bool,
) -> Option<&'a Candidate<T>> {
    if T::EXACT || bland {
        // In floating point without the entries that are not worth dividing by.
        let largest = group.clone().map(|c| c.size.approx()).fold(0.0, f64::max);
        return group
            .filter(|c| T::EXACT || c.size.approx() >= 0.01 * largest)
            .min_by_key(|c| c.variable);
    }
    group.max_by(|a, b| a.size.cmp(&b.size).then(b.variable.cmp(&a.variable)))
}

pub(crate) struct Simplex<T> {
    pub(crate) form: Form<T>,
    /// The structural columns by row, from the first pivot on.
    by_row: Option<Lists<T>>,
    /// The basic variable of every row, with its value and bounds.
    head: Vec<Var>,
    xb: Vec<T>,
    lb: Vec<Option<T>>,
    ub: Vec<Option<T>>,
    state: PerVar<State>,
    moves: PerVar<i8>,
    /// Reduced costs of the variables that can move.
    d: PerVar<T>,
    /// The duals as they were when the reduced costs were last computed from them.
    y: SparseVec<T>,
    /// The squared lengths of the edges, as far as pricing knows them: for the nonbasic variables in
    /// the primal method (relative to the reference framework, `reference`), for the basic ones in the
    /// dual.
    weight: PerVar<f64>,
    reference: PerVar<bool>,
    wrong_weights: u32,
    lu: Factor<T>,
    /// The column of the entering variable in the basis.
    alpha: SparseVec<T>,
    /// The row of the inverse for the pivot row, and that row over the structural variables.
    rho: SparseVec<T>,
    row: SparseVec<T>,
    row_listed: Vec<bool>,
    spare: SparseVec<T>,
    spike: Entries<T>,
    partial: Entries<T>,
    /// The nonbasic variables that go to their other bounds in the next pivot of the dual method.
    flips: Vec<Var>,
    /// Whether values and reduced costs were computed from the basis as it is.
    fresh: bool,
    /// The first variable to leave or enter, if that is possible.
    pub(crate) first: Option<Var>,
    /// Whether no basis was given: a start of either method is as good as another then.
    cold: bool,
    degenerate_run: u32,
    bland: bool,
    /// The smallest entry to pivot on in `f64`.
    pub(crate) least_pivot: f64,
    pub(crate) work: Work,
}

impl<T: Num> Simplex<T> {
    /// A simplex state on `form` starting from `start` (or the basis of logicals). An inconsistent
    /// basis is repaired: extra basic variables become nonbasic, missing ones are replaced by
    /// logicals, and a singular basis trades its dependent columns for logicals.
    pub(crate) fn new(form: Form<T>, start: Option<&LpBasis>) -> Self {
        let sizes @ [n, m] = form.sizes();
        let mut s = Simplex {
            by_row: None,
            head: Vec::with_capacity(m),
            xb: vec![T::zero(); m],
            lb: vec![None; m],
            ub: vec![None; m],
            state: PerVar::filled(sizes, State::Lower),
            moves: PerVar::filled(sizes, 0),
            d: PerVar::filled(sizes, T::zero()),
            y: SparseVec::new(m),
            weight: PerVar::filled(sizes, 1.0),
            reference: PerVar::filled(sizes, true),
            wrong_weights: 0,
            lu: Factor::new(m),
            alpha: SparseVec::new(m),
            rho: SparseVec::new(m),
            row: SparseVec::new(n),
            row_listed: vec![false; n],
            spare: SparseVec::new(m),
            spike: Vec::new(),
            partial: Vec::new(),
            flips: Vec::new(),
            fresh: false,
            first: None,
            cold: start.is_none(),
            degenerate_run: 0,
            bland: false,
            least_pivot: PIVOT_TOL,
            work: Work::default(),
            form,
        };
        match start {
            Some(b) => s.install(b),
            None => s.install(&LpBasis {
                variables: vec![State::Lower; n],
                constraints: vec![State::Basic; m],
            }),
        }
        s
    }

    /// Goes to the given basis, repairing it where it is none.
    pub(crate) fn install(&mut self, basis: &LpBasis) {
        let sizes @ [_, m] = self.form.sizes();
        debug_assert_eq!([basis.variables.len(), basis.constraints.len()], sizes);
        self.head.clear();
        let states = basis.variables.iter().chain(&basis.constraints);
        for (v, &state) in variables(sizes).zip(states) {
            if state == State::Basic && self.head.len() < m {
                self.head.push(v);
                self.state[v] = State::Basic;
            } else {
                self.state[v] = self.form.nonbasic(v, state);
            }
        }
        for v in (0..m).map(Var::logical) {
            if self.head.len() < m && self.state[v] != State::Basic {
                self.state[v] = State::Basic;
                self.head.push(v);
            }
        }
        for v in variables(sizes) {
            self.moves[v] = self.form.moves(v, self.state[v]);
        }
        self.refactor();
    }

    /// Factors the basis and computes everything from it.
    fn refactor(&mut self) {
        let m = self.head.len();
        loop {
            let columns: Vec<Column<'_, T>> = self
                .head
                .iter()
                .map(|v| match v.side() {
                    0 => {
                        let (rows, values) = self.form.column(v.index());
                        Column::Structural(rows, values)
                    }
                    _ => Column::Logical(v.index() as u32),
                })
                .collect();
            match self.lu.factorize(&columns) {
                Ok(row_of) => {
                    self.work.refactors += 1;
                    let mut head = vec![Var::logical(0); m];
                    for (v, r) in self.head.iter().zip(row_of) {
                        head[r as usize] = *v;
                    }
                    self.head = head;
                    break;
                }
                Err(singular) => {
                    self.work.repairs += 1;
                    for (r, c) in singular.rows.into_iter().zip(singular.cols) {
                        let out = self.head[c as usize];
                        self.set_nonbasic(out, State::Lower);
                        let v = Var::logical(r as usize);
                        self.head[c as usize] = v;
                        self.state[v] = State::Basic;
                        self.moves[v] = 0;
                    }
                }
            }
        }
        for (r, &v) in self.head.iter().enumerate() {
            self.lb[r].clone_from(&self.form.lower[v]);
            self.ub[r].clone_from(&self.form.upper[v]);
        }
        self.compute_values();
        self.compute_duals();
        self.fresh = true;
    }

    fn set_nonbasic(&mut self, v: Var, preferred: State) {
        let state = self.form.nonbasic(v, preferred);
        self.state[v] = state;
        self.moves[v] = self.form.moves(v, state);
    }

    /// Basic values from the nonbasic ones: `B x_B = -Σ a_j x_j` over the nonbasic `j`.
    fn compute_values(&mut self) {
        let b = &mut self.alpha;
        b.clear();
        for (j, &state) in self.state.0[0].iter().enumerate() {
            let Some(x) = self.form.bound(Var::structural(j), state) else {
                continue;
            };
            if !x.is_zero() {
                let (rows, values) = self.form.column(j);
                for (&i, a) in rows.iter().zip(values) {
                    b.val[i as usize].sub_mul(a, x);
                }
            }
        }
        for (i, &state) in self.state.0[1].iter().enumerate() {
            if let Some(x) = self.form.bound(Var::logical(i), state) {
                b.val[i] = b.val[i].add(x);
            }
        }
        b.idx.extend(0..b.val.len() as u32);
        self.lu.ftran(b, None);
        for (x, v) in self.xb.iter_mut().zip(&mut b.val) {
            *x = std::mem::take(v);
        }
        b.idx.clear();
    }

    /// The duals `y B = c_B` and the reduced costs `c_j - y a_j`.
    fn compute_duals(&mut self) {
        self.y.clear();
        for (r, &v) in self.head.iter().enumerate() {
            let c = &self.form.cost[v];
            if !c.is_zero() {
                self.y.insert(r as u32, c.clone());
            }
        }
        self.lu.btran(&mut self.y, None);
        let y = &self.y.val;
        for (j, &moves) in self.moves.0[0].iter().enumerate() {
            if moves != 0 {
                self.d.0[0][j] = self.form.cost.0[0][j].sub(&self.form.dot(y, j));
            }
        }
        for (i, &moves) in self.moves.0[1].iter().enumerate() {
            if moves != 0 {
                self.d.0[1][i] = self.form.cost.0[1][i].add(&y[i]);
            }
        }
    }

    /// Computes values and reduced costs from the basis; `false` if they left the range of `f64`.
    pub(crate) fn refresh(&mut self) -> bool {
        self.compute_values();
        self.compute_duals();
        self.fresh = true;
        self.is_finite()
    }

    fn is_finite(&self) -> bool {
        finite(&self.xb) && finite(&self.y.val)
    }

    /// Adds a row without entries; its logical variable is basic.
    pub(crate) fn add_row(&mut self, lower: Option<T>, upper: Option<T>) {
        let v = Var::logical(self.head.len());
        self.head.push(v);
        self.xb.push(T::zero());
        self.lb.push(lower.clone());
        self.ub.push(upper.clone());
        self.form.add_row(lower, upper);
        self.state.0[1].push(State::Basic);
        self.moves.0[1].push(0);
        self.d.0[1].push(T::zero());
        self.weight.0[1].push(1.0);
        self.reference.0[1].push(true);
        for v in [&mut self.y, &mut self.alpha, &mut self.rho, &mut self.spare] {
            v.val.push(T::zero());
        }
        if let Some(rows) = &mut self.by_row {
            rows.add_list();
        }
        self.lu.add_row();
    }

    /// Adds a nonbasic column, after a solve that ended at an optimal basis.
    pub(crate) fn add_column(
        &mut self,
        cost: T,
        lower: Option<T>,
        upper: Option<T>,
        entries: impl IntoIterator<Item = (u32, T)>,
    ) {
        let v = Var::structural(self.form.sizes()[0]);
        self.form.add_column(cost, lower, upper, entries);
        self.state.0[0].push(State::Lower);
        self.moves.0[0].push(0);
        self.set_nonbasic(v, State::Lower);
        let d = self.reduced_cost(v.index());
        self.d.0[0].push(d);
        self.weight.0[0].push(1.0);
        self.reference.0[0].push(true);
        self.row.val.push(T::zero());
        self.row_listed.push(false);
        if let Some(rows) = &mut self.by_row {
            let (index, value) = self.form.column(v.index());
            for (&i, a) in index.iter().zip(value) {
                rows.push(i as usize, v.index() as u32, a.clone());
            }
        }
    }

    /// What the last basis shows, given how the solve ended.
    pub(crate) fn claim(&self, end: End) -> Option<Claim> {
        match end {
            End::Optimal => Some(Claim::Optimal),
            End::Infeasible { row, above } => Some(Claim::Infeasible {
                basic: self.head[row],
                above,
            }),
            End::Unbounded { q, up } => Some(Claim::Unbounded { entering: q, up }),
            End::Stopped | End::Overflow => None,
        }
    }

    /// The current basis (to warm-start another solve).
    pub(crate) fn basis(&self) -> LpBasis {
        let [variables, constraints] = self.state.0.clone();
        LpBasis {
            variables,
            constraints,
        }
    }

    pub(crate) fn state(&self, v: Var) -> State {
        self.state[v]
    }

    /// The basic variables by row.
    pub(crate) fn head(&self) -> &[Var] {
        &self.head
    }

    /// The column of the variable of [`End::Unbounded`] in the basis, by row.
    pub(crate) fn alpha(&self) -> &SparseVec<T> {
        &self.alpha
    }

    /// The row of the inverse of [`End::Infeasible`].
    pub(crate) fn rho(&self) -> &[T] {
        &self.rho.val
    }

    /// The duals of the last optimal basis.
    pub(crate) fn duals(&self) -> &[T] {
        &self.y.val
    }

    /// The values of the structural variables.
    pub(crate) fn values(&self) -> Vec<T> {
        let mut x: Vec<T> = (0..self.form.sizes()[0])
            .map(|j| {
                let v = Var::structural(j);
                self.form
                    .bound(v, self.state[v])
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        for (v, value) in self.head.iter().zip(&self.xb) {
            if v.side() == 0 {
                x[v.index()] = value.clone();
            }
        }
        x
    }

    /// The reduced cost of structural variable `j` for the duals of the last optimal basis.
    pub(crate) fn reduced_cost(&self, j: usize) -> T {
        self.form.cost.0[0][j].sub(&self.form.dot(&self.y.val, j))
    }

    /// `Some(true)` if the basic variable of row `r` is above its upper bound, `Some(false)` if it is
    /// below its lower one.
    fn violation(&self, r: usize) -> Option<bool> {
        let x = &self.xb[r];
        if self.lb[r].as_ref().is_some_and(|l| is_below(x, l)) {
            return Some(false);
        }
        self.ub[r]
            .as_ref()
            .is_some_and(|u| is_above(x, u))
            .then_some(true)
    }

    fn is_feasible(&self) -> bool {
        (0..self.head.len()).all(|r| self.violation(r).is_none())
    }

    /// Solves from the current basis, with at most `limit` pivots.
    pub(crate) fn solve(&mut self, limit: Option<u64>) -> End {
        if !self.is_finite() {
            return End::Overflow;
        }
        let limit = limit.map(|l| self.work.pivots + l);
        // The dual method usually takes fewer pivots. Without a basis to stay close to, it goes first if
        // it can start without a change of the costs.
        let mut dual = std::mem::take(&mut self.cold) && self.flips_suffice();
        loop {
            if std::mem::take(&mut dual) || !self.is_feasible() {
                let costs = self.form.cost.clone();
                self.make_dual_feasible();
                if !T::EXACT {
                    self.perturb_costs();
                }
                let end = self.dual(limit);
                self.form.cost = costs;
                if end != End::Optimal {
                    return end;
                }
                self.compute_duals();
            }
            let end = self.primal(limit);
            // Rounding can leave the floating-point engine slightly outside a bound.
            if T::EXACT || end != End::Optimal || self.is_feasible() {
                return end;
            }
        }
    }

    /// Whether every nonbasic variable with a reduced cost of the wrong sign has another bound to go
    /// to.
    fn flips_suffice(&self) -> bool {
        variables(self.form.sizes()).all(|v| match improving(self.moves[v], &self.d[v]) {
            Some(true) => self.form.upper[v].is_some(),
            Some(false) => self.form.lower[v].is_some(),
            None => true,
        })
    }

    /// Gives every nonbasic variable a reduced cost of the right sign: at its other bound, or by
    /// changing its cost.
    fn make_dual_feasible(&mut self) {
        let mut moved = false;
        for v in variables(self.form.sizes()) {
            let Some(up) = improving(self.moves[v], &self.d[v]) else {
                continue;
            };
            let other = if up {
                &self.form.upper[v]
            } else {
                &self.form.lower[v]
            };
            if other.is_some() {
                self.set_nonbasic(v, if up { State::Upper } else { State::Lower });
                moved = true;
            } else {
                self.zero_reduced_cost(v);
            }
        }
        if moved {
            self.compute_values();
        }
    }

    /// Changes the cost of a nonbasic variable so that its reduced cost is zero.
    fn zero_reduced_cost(&mut self, v: Var) {
        self.form.cost[v] = self.form.cost[v].sub(&self.d[v]);
        self.d[v] = T::zero();
    }

    /// Moves the reduced costs of the nonbasic variables away from zero by small random amounts, on
    /// the side where they are right.
    fn perturb_costs(&mut self) {
        let mut rng = Rng::new(0);
        for v in variables(self.form.sizes()) {
            let sign = match self.moves[v] {
                1 => 1.0,
                -1 => -1.0,
                _ => continue,
            };
            let size = PERTURBATION * (1.0 + self.form.cost[v].approx().abs());
            let change = T::from_f64(sign * size * (1.0 + rng.unit()));
            self.form.cost[v] = self.form.cost[v].add(&change);
            self.d[v] = self.d[v].add(&change);
        }
    }

    fn start_method(&mut self) {
        self.reset_weights();
        self.degenerate_run = 0;
        self.bland = false;
    }

    /// All weights 1, with the present nonbasic variables as the reference framework.
    fn reset_weights(&mut self) {
        self.weight.fill(1.0);
        for (r, s) in self.reference.0.iter_mut().zip(&self.state.0) {
            for (r, &s) in r.iter_mut().zip(s) {
                *r = s != State::Basic;
            }
        }
        self.wrong_weights = 0;
    }

    /// Polls once for each variable, which is less than what a pivot looks at.
    fn poll(&self) {
        let [n, m] = self.form.sizes();
        cancel::poll_by(n + m);
    }

    /// Counts a pivot, and decides the rule of the next one.
    fn count_pivot(&mut self, degenerate: bool) {
        self.fresh = false;
        self.work.pivots += 1;
        // The rule that selected this pivot.
        self.work.bland += u64::from(self.bland);
        if degenerate {
            self.degenerate_run += 1;
            if self.degenerate_run >= ANTI_CYCLING_RUN {
                self.bland = true;
            }
        } else {
            self.degenerate_run = 0;
            self.bland = false;
        }
    }

    /// The primal method, from a feasible basis.
    fn primal(&mut self, limit: Option<u64>) -> End {
        self.start_method();
        loop {
            self.poll();
            if limit.is_some_and(|l| self.work.pivots >= l) {
                return End::Stopped;
            }
            if self.lu.is_worn() {
                self.refactor();
            }
            let Some((q, up)) = self.entering() else {
                if self.fresh {
                    return End::Optimal;
                }
                if !self.refresh() {
                    return End::Overflow;
                }
                continue;
            };
            self.load_column(q);
            let Some((t, leave)) = self.primal_ratio(q, up) else {
                if self.fresh {
                    return End::Unbounded { q, up };
                }
                if !self.refresh() {
                    return End::Overflow;
                }
                continue;
            };
            if !finite([&t]) {
                return End::Overflow;
            }
            let degenerate = if T::EXACT {
                t.is_zero()
            } else {
                t.approx() <= 1e-12
            };
            let step = if up { t } else { t.neg() };
            match leave {
                None => {
                    self.move_basic(&step);
                    self.set_nonbasic(q, if up { State::Upper } else { State::Lower });
                }
                Some((r, above)) => {
                    self.compute_pivot_row(r);
                    if !self.pivot_agrees(q, r) {
                        self.refactor();
                        continue;
                    }
                    self.move_basic(&step);
                    let useful = self.update_primal_weights(q, r);
                    self.update_reduced_costs(q, r);
                    self.exchange(q, r, &step, above);
                    if !useful {
                        self.reset_weights();
                    }
                }
            }
            self.count_pivot(degenerate);
        }
    }

    /// The entering variable and whether it goes up, or `None` if no reduced cost has the wrong sign.
    fn entering(&mut self) -> Option<(Var, bool)> {
        if let Some(v) = self.first.take()
            && let Some(up) = improving(self.moves[v], &self.d[v])
        {
            return Some((v, up));
        }
        let mut best: Option<(f64, Var, bool)> = None;
        for side in 0..2 {
            let (moves, d) = (&self.moves.0[side], &self.d.0[side]);
            let weight = &self.weight.0[side];
            for (i, ((&moves, d), &w)) in moves.iter().zip(d).zip(weight).enumerate() {
                if moves == 0 {
                    continue;
                }
                let Some(up) = improving(moves, d) else {
                    continue;
                };
                if self.bland {
                    return Some((Var::new(side, i), up));
                }
                let size = magnitude(d);
                let score = size * size / w;
                if best.is_none_or(|(b, _, _)| score > b) {
                    best = Some((score, Var::new(side, i), up));
                }
            }
        }
        best.map(|(_, v, up)| (v, up))
    }

    /// Computes the column of `q` in the basis.
    fn load_column(&mut self, q: Var) {
        self.alpha.clear();
        if q.side() == 1 {
            self.alpha.insert(q.index() as u32, T::one().neg());
        } else {
            let (rows, values) = self.form.column(q.index());
            for (&i, a) in rows.iter().zip(values) {
                self.alpha.insert(i, a.clone());
            }
        }
        self.lu.ftran(&mut self.alpha, Some(&mut self.spike));
    }

    /// Computes row `r` of the inverse, and of the basis form of the variables that can move.
    fn compute_pivot_row(&mut self, r: usize) {
        self.rho.clear();
        self.rho.insert(r as u32, T::one());
        self.lu.btran(&mut self.rho, Some(&mut self.partial));
        for &j in &self.row.idx {
            self.row_listed[j as usize] = false;
        }
        self.row.clear();
        let [n, m] = self.form.sizes();
        let rows = self.by_row.get_or_insert_with(|| {
            let mut triples = Vec::with_capacity(self.form.entries().0.len());
            for j in 0..n {
                let (rows, values) = self.form.column(j);
                for (&i, a) in rows.iter().zip(values) {
                    triples.push((i, j as u32, a.clone()));
                }
            }
            let mut lists = Lists::default();
            lists.fill(m, triples, 0);
            lists
        });
        let entries: usize = self.rho.iter().map(|(i, _)| rows.len(i)).sum();
        if 2 * entries > self.form.entries().0.len() {
            // By column, without those of the basis.
            for (j, &moves) in self.moves.0[0].iter().enumerate() {
                if moves != 0 {
                    let a = self.form.dot(&self.rho.val, j);
                    if !a.is_zero() {
                        self.row.insert(j as u32, a);
                    }
                }
            }
            return;
        }
        // Where most positions are met anyway, they are listed at the end.
        let listed = 4 * entries < n;
        for (i, y) in self.rho.iter() {
            if y.is_zero() {
                continue;
            }
            let (index, value) = rows.get(i);
            for (&j, a) in index.iter().zip(value) {
                self.row.val[j as usize].add_mul(a, y);
                if listed && !std::mem::replace(&mut self.row_listed[j as usize], true) {
                    self.row.idx.push(j);
                }
            }
        }
        if !listed {
            for ((j, a), &moves) in (0u32..).zip(&mut self.row.val).zip(&self.moves.0[0]) {
                if moves == 0 {
                    *a = T::zero();
                } else if !a.is_zero() {
                    self.row.idx.push(j);
                }
            }
        }
    }

    /// The entry of a variable in the pivot row.
    fn row_entry(&self, v: Var) -> T {
        if v.side() == 0 {
            self.row.val[v.index()].clone()
        } else {
            self.rho.val[v.index()].neg()
        }
    }

    /// Whether the pivot is the same, but for rounding, computed by column and by row.
    fn pivot_agrees(&self, q: Var, r: usize) -> bool {
        if T::EXACT || self.lu.updates() == 0 {
            return true;
        }
        let (a, b) = (self.alpha.val[r].approx(), self.row_entry(q).approx());
        (a - b).abs() <= 1e-7 * a.abs().max(b.abs())
    }

    /// The candidate for ending a step with this entry, `distance` away. `None` if the entry is nothing
    /// to pivot on.
    fn candidate(
        &self,
        variable: Var,
        (row, above): (usize, bool),
        entry: &T,
        distance: T,
    ) -> Option<Candidate<T>> {
        let size = entry.abs();
        let nothing = if T::EXACT {
            size.is_zero()
        } else {
            size.approx() <= self.least_pivot
        };
        if nothing {
            return None;
        }
        let ratio = distance.div(&size);
        Some(Candidate {
            variable,
            row,
            above,
            size,
            ratio,
        })
    }

    /// The step of the entering variable and what limits it: `None` for its own other bound,
    /// `Some((r, above))` for the basic variable of a row that reaches its upper or lower bound.
    /// `None` overall when nothing limits the step.
    #[allow(clippy::type_complexity)]
    fn primal_ratio(&self, q: Var, up: bool) -> Option<(T, Option<(usize, bool)>)> {
        let mut candidates: Vec<Candidate<T>> = Vec::with_capacity(self.alpha.idx.len());
        for (r, a) in self.alpha.iter() {
            let above = (a.sign() == Ordering::Less) == up;
            let distance = if above {
                self.ub[r].as_ref().map(|u| u.sub(&self.xb[r]))
            } else {
                self.lb[r].as_ref().map(|l| self.xb[r].sub(l))
            };
            let Some(distance) = distance else {
                continue;
            };
            // Rounding can have left it a little beyond the bound.
            let distance = if distance.sign() == Ordering::Less {
                T::zero()
            } else {
                distance
            };
            candidates.extend(self.candidate(self.head[r], (r, above), a, distance));
        }
        let limit = nearest(&candidates, PRIMAL_TOL);
        if let (Some(l), Some(u)) = (&self.form.lower[q], &self.form.upper[q]) {
            let range = u.sub(l);
            if limit
                .as_ref()
                .is_none_or(|t| range.cmp(t) != Ordering::Greater)
            {
                return Some((range, None));
            }
        }
        let limit = limit?;
        let c = best(candidates.iter().filter(|c| c.within(&limit)), self.bland)?;
        Some((c.ratio.clone(), Some((c.row, c.above))))
    }

    /// Moves the basic variables along the column of a variable that changes by `step`.
    fn move_basic(&mut self, step: &T) {
        if step.is_zero() {
            return;
        }
        for (r, a) in self.alpha.iter() {
            self.xb[r].sub_mul(a, step);
        }
    }

    /// Updates the devex weights for the pivot of `q` in row `r`, from the column and the pivot row;
    /// `false` if they have become too inaccurate to go on with.
    fn update_primal_weights(&mut self, q: Var, r: usize) -> bool {
        let own = |reference: bool| f64::from(u8::from(reference));
        let mut weight = own(self.reference[q]);
        for (i, a) in self.alpha.iter() {
            if self.reference[self.head[i]] {
                weight += a.approx() * a.approx();
            }
        }
        self.wrong_weights += u32::from(self.weight[q] > 3.0 * weight);
        let pivot = self.alpha.val[r].approx();
        let scale = weight / (pivot * pivot);
        let mut raise = |v: Var, a: f64| {
            let w = scale * a * a + own(self.reference[v]);
            let old = &mut self.weight[v];
            if w > *old {
                *old = w;
            }
        };
        for (j, a) in self.row.iter() {
            raise(Var::structural(j), a.approx());
        }
        for (i, a) in self.rho.iter() {
            raise(Var::logical(i), a.approx());
        }
        self.weight[self.head[r]] = scale.max(1.0);
        self.weight[q] = 1.0;
        scale.is_finite() && self.wrong_weights <= 3
    }

    /// Updates the reduced costs for the pivot of `q` in row `r` (before the basis changes).
    fn update_reduced_costs(&mut self, q: Var, r: usize) {
        let theta = self.d[q].div(&self.alpha.val[r]);
        self.d[q] = T::zero();
        if !theta.is_zero() {
            for (j, a) in self.row.iter() {
                if self.moves.0[0][j] != 0 && Var::structural(j) != q {
                    self.d.0[0][j].sub_mul(a, &theta);
                }
            }
            for (i, y) in self.rho.iter() {
                if self.moves.0[1][i] != 0 && Var::logical(i) != q {
                    self.d.0[1][i].add_mul(y, &theta);
                }
            }
        }
        self.d[self.head[r]] = theta.neg();
    }

    /// `q`, having changed by `step`, becomes basic in row `r` instead of a variable that has come to
    /// its upper or lower bound.
    fn exchange(&mut self, q: Var, r: usize, step: &T, above: bool) {
        let out = self.head[r];
        let start = self.form.bound(q, self.state[q]).cloned();
        self.set_nonbasic(out, if above { State::Upper } else { State::Lower });
        self.xb[r] = match start {
            Some(x) => x.add(step),
            None => step.clone(),
        };
        self.lb[r].clone_from(&self.form.lower[q]);
        self.ub[r].clone_from(&self.form.upper[q]);
        self.head[r] = q;
        self.state[q] = State::Basic;
        self.moves[q] = 0;
        self.lu
            .update(r, &self.alpha.val[r], &self.spike, &self.partial);
    }

    /// The dual method, from reduced costs of the right signs; ends with [`End::Optimal`] at a
    /// feasible basis.
    fn dual(&mut self, limit: Option<u64>) -> End {
        self.start_method();
        loop {
            self.poll();
            if limit.is_some_and(|l| self.work.pivots >= l) {
                return End::Stopped;
            }
            if self.lu.is_worn() {
                self.refactor();
            }
            let Some((r, above)) = self.leaving() else {
                if self.fresh {
                    return End::Optimal;
                }
                if !self.refresh() {
                    return End::Overflow;
                }
                continue;
            };
            self.compute_pivot_row(r);
            if !T::EXACT && self.corrects_weight(r) {
                continue;
            }
            let Some(q) = self.dual_ratio(r, above) else {
                if self.fresh {
                    return End::Infeasible { row: r, above };
                }
                if !self.refresh() {
                    return End::Overflow;
                }
                continue;
            };
            self.load_column(q);
            if !self.pivot_agrees(q, r) {
                self.refactor();
                continue;
            }
            self.flip();
            let bound = if above { &self.ub[r] } else { &self.lb[r] };
            let bound = bound.as_ref().expect("a violated bound");
            let step = self.xb[r].sub(bound).div(&self.alpha.val[r]);
            if !finite([&step]) {
                return End::Overflow;
            }
            let degenerate = if T::EXACT {
                self.d[q].is_zero()
            } else {
                self.d[q].approx().abs() <= 1e-12
            };
            self.move_basic(&step);
            if !T::EXACT {
                self.update_dual_weights(q, r);
            }
            self.update_reduced_costs(q, r);
            self.exchange(q, r, &step, above);
            if !T::EXACT {
                self.keep_dual_feasible();
            }
            self.count_pivot(degenerate);
        }
    }

    /// The row whose variable leaves the basis, and whether it is above its upper bound.
    fn leaving(&mut self) -> Option<(usize, bool)> {
        if let Some(v) = self.first.take()
            && let Some(r) = self.head.iter().position(|&h| h == v)
            && let Some(above) = self.violation(r)
        {
            return Some((r, above));
        }
        let mut best: Option<(f64, usize, bool)> = None;
        for r in 0..self.head.len() {
            let Some(above) = self.violation(r) else {
                continue;
            };
            let v = self.head[r];
            let score = if self.bland {
                0.0
            } else {
                let bound = if above { &self.ub[r] } else { &self.lb[r] };
                let bound = bound.as_ref().expect("a violated bound");
                let excess = magnitude(&self.xb[r].sub(bound));
                excess * excess / self.weight[v]
            };
            if best.is_none_or(|(b, s, _)| score > b || (score == b && v < self.head[s])) {
                best = Some((score, r, above));
            }
        }
        best.map(|(_, r, above)| (r, above))
    }

    /// The variable that enters the basis when that of row `r` leaves it from above its upper bound or
    /// from below its lower one: one whose reduced cost reaches zero first. A variable with two
    /// bounds can go to its other one instead, and the reduced costs go on: `flips` gets those, as long
    /// as the leaving variable stays outside its bound with them (the long-step rule).
    fn dual_ratio(&mut self, r: usize, above: bool) -> Option<Var> {
        self.flips.clear();
        // The variables whose reduced cost moves towards zero.
        let mut candidates: Vec<Candidate<T>> = Vec::new();
        let mut look = |v: Var, a: &T| {
            let blocks = match self.moves[v] {
                0 => false,
                2 => true,
                up => (a.sign() == Ordering::Greater) == (above == (up == 1)),
            };
            if blocks {
                candidates.extend(self.candidate(v, (0, false), a, self.d[v].abs()));
            }
        };
        for (j, a) in self.row.iter() {
            look(Var::structural(j), a);
        }
        for (i, y) in self.rho.iter() {
            look(Var::logical(i), &y.neg());
        }
        let bound = if above { &self.ub[r] } else { &self.lb[r] }.as_ref()?;
        let mut excess = self.xb[r].sub(bound).abs();
        if !T::EXACT {
            // To come within the tolerance is enough.
            excess = excess.sub(&T::from_f64(tolerance(bound.approx())));
        }
        // The nearest candidates come to the front. The others are only sorted if those can flip, and
        // then `limits` has, for each, the nearest limit from there on.
        let limit = nearest(&candidates, DUAL_TOL)?;
        let (mut from, mut to) = (0, 0);
        for i in 0..candidates.len() {
            if candidates[i].within(&limit) {
                candidates.swap(i, to);
                to += 1;
            }
        }
        let mut limits: Vec<T> = Vec::new();
        while from < to {
            let group = &candidates[from..to];
            // How far the leaving variable comes if all of them flip.
            let way = group.iter().try_fold(T::zero(), |s, c| {
                let (l, u) = (&self.form.lower[c.variable], &self.form.upper[c.variable]);
                Some(s.add(&c.size.mul(&u.as_ref()?.sub(l.as_ref()?))))
            });
            match way.filter(|way| !self.bland && way.cmp(&excess) == Ordering::Less) {
                Some(way) => excess = excess.sub(&way),
                None => return best(group.iter(), self.bland).map(|c| c.variable),
            }
            self.flips.extend(group.iter().map(|c| c.variable));
            from = to;
            if limits.is_empty() {
                candidates[from..].sort_unstable_by(|a, b| {
                    a.ratio.cmp(&b.ratio).then(a.variable.cmp(&b.variable))
                });
                limits.extend(candidates.iter().map(|c| c.limit(DUAL_TOL)));
                for i in (from + 1..limits.len()).rev() {
                    if limits[i].cmp(&limits[i - 1]) == Ordering::Less {
                        limits[i - 1] = limits[i].clone();
                    }
                }
            }
            if let Some(limit) = limits.get(from) {
                let rest = candidates[from..].iter();
                to += rest.take_while(|c| c.within(limit)).count();
            }
        }
        // Not even all of them at their other bounds bring the variable back.
        None
    }

    /// Moves the variables of `flips` to their other bounds.
    fn flip(&mut self) {
        if self.flips.is_empty() {
            return;
        }
        let b = &mut self.spare;
        b.clear();
        let mut take = |i: u32, a: &T, step: &T| {
            let x = &mut b.val[i as usize];
            if x.is_zero() {
                b.idx.push(i);
            }
            x.sub_mul(a, step);
        };
        for &v in &self.flips {
            let up = self.state[v] == State::Lower;
            let (lower, upper) = (&self.form.lower[v], &self.form.upper[v]);
            let range = upper
                .as_ref()
                .zip(lower.as_ref())
                .map(|(u, l)| u.sub(l))
                .expect("a variable with two bounds");
            let step = if up { range } else { range.neg() };
            if v.side() == 0 {
                let (rows, values) = self.form.column(v.index());
                for (&i, a) in rows.iter().zip(values) {
                    take(i, a, &step);
                }
            } else {
                take(v.index() as u32, &T::one().neg(), &step);
            }
            self.state[v] = if up { State::Upper } else { State::Lower };
            self.moves[v] = -self.moves[v];
        }
        self.lu.ftran(b, None);
        for (r, x) in b.iter() {
            self.xb[r] = self.xb[r].add(x);
        }
    }

    /// Gives the basic variable of row `r` its true weight, now that its row of the inverse is known.
    /// Whether the old one was so much smaller that another row may be the better choice.
    fn corrects_weight(&mut self, r: usize) -> bool {
        let weight = self.rho.iter().map(|(_, y)| y.approx() * y.approx()).sum();
        let old = std::mem::replace(&mut self.weight[self.head[r]], weight);
        old < 0.25 * weight
    }

    /// Updates the weights of the dual method for the pivot of `q` in row `r`: every row of the inverse
    /// loses a multiple of row `r`.
    fn update_dual_weights(&mut self, q: Var, r: usize) {
        // The products of row r with all of them.
        self.spare.clear();
        for (i, y) in self.rho.iter() {
            self.spare.insert(i as u32, y.clone());
        }
        self.lu.ftran(&mut self.spare, None);
        let weight = self.weight[self.head[r]];
        let pivot = self.alpha.val[r].approx();
        for (i, a) in self.alpha.iter() {
            let multiple = a.approx() / pivot;
            let product = self.spare.val[i].approx();
            let w = &mut self.weight[self.head[i]];
            *w = (*w + multiple * (multiple * weight - 2.0 * product)).max(LEAST_WEIGHT);
        }
        self.weight[q] = (weight / (pivot * pivot)).max(LEAST_WEIGHT);
    }

    /// Changes the costs of the variables whose reduced cost got the wrong sign by rounding.
    fn keep_dual_feasible(&mut self) {
        let structural = self.row.idx.iter().map(|&j| Var::structural(j as usize));
        let logical = self.rho.idx.iter().map(|&i| Var::logical(i as usize));
        let wrong: Vec<Var> = structural
            .chain(logical)
            .filter(|&v| {
                let d = self.d[v].approx();
                match self.moves[v] {
                    1 => d < 0.0,
                    -1 => d > 0.0,
                    2 => d != 0.0,
                    _ => false,
                }
            })
            .collect();
        for v in wrong {
            self.zero_reduced_cost(v);
        }
    }
}

/// What a floating-point solve found for the exact one.
#[derive(Debug, Default)]
pub(crate) struct Guide {
    /// The basis it ended with: a start for the exact simplex. `None` if the program or its solve
    /// left the range of `f64`.
    pub(crate) basis: Option<LpBasis>,
    /// What that basis shows, if the solve came to an end.
    pub(crate) claim: Option<Claim>,
    pub(crate) work: Work,
}

/// Solves `form` in floating point, from the basis `start` or that of the logicals.
pub(crate) fn guide(
    form: &Form<Rational>,
    start: Option<&LpBasis>,
    budget: &mut Budget,
) -> Result<Guide> {
    let Some(mut float) = form.to_f64() else {
        return Ok(Guide::default());
    };
    float.balance(None);
    let mut s = Simplex::new(float, start);
    let end = s.solve(budget.limit(Some(pivot_limit(form.sizes()))));
    budget.spend(s.work.pivots)?;
    Ok(Guide {
        basis: (end != End::Overflow).then(|| s.basis()),
        claim: s.claim(end),
        work: s.work,
    })
}

/// Pivots of a floating-point solve: far beyond what programs need, unless rounding keeps the
/// simplex from ending. A small one must not pay for 10,000 pivots, which cost more than solving it
/// exactly.
pub(crate) fn pivot_limit([n, m]: [usize; 2]) -> u64 {
    let size = (m + n) as u64;
    (200 * size).min(20 * size + 10_000)
}
