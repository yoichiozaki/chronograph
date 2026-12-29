//! Exact linear programming with certificates.
//!
//! A [`LinearProgram`] has rational costs, bounds and constraint coefficients. [`LinearProgram::solve`]
//! returns an [`LpSolution`] whose answer is exact and comes with a certificate that has been
//! checked in exact arithmetic before it is returned:
//!
//! | Status | Certificate |
//! |---|---|
//! | [`LpStatus::Optimal`] | the values, the duals (shadow prices) and the reduced costs: primal and dual feasibility, complementary slackness and equal objectives |
//! | [`LpStatus::Infeasible`] | Farkas multipliers: a combination of the constraints that no point within the bounds satisfies |
//! | [`LpStatus::Unbounded`] | a feasible point and a ray along which the objective improves without limit |
//!
//! The method follows Applegate, Cook, Dash and Espinoza (*Exact solutions to linear
//! programming problems*, 2007): a floating-point simplex finds a basis, and the exact solution of
//! that basis shows whether the program is optimal, infeasible or unbounded there. If it shows
//! nothing, more floating-point solves correct the basis (Gleixner, Steffy and Wolter, *Iterative
//! refinement for linear programming*, 2016), and where they get stuck the exact simplex continues
//! from it, which terminates on every input, degenerate or not.
//!
//! ```
//! use chronograph_core::Rational;
//! use chronograph_core::lp::{LinearProgram, LpStatus, Relation};
//!
//! // maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, x <= 3, x, y >= 0
//! let r = |v: i64| Rational::from(v);
//! let mut lp = LinearProgram::maximize();
//! let x = lp.add_variable(r(3), Some(r(0)), Some(r(3)))?;
//! let y = lp.add_variable(r(2), Some(r(0)), None)?;
//! lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(4))?;
//! lp.add_constraint([(x, r(1)), (y, r(3))], Relation::LessEqual, r(9))?;
//! let s = lp.solve()?;
//! assert_eq!(s.status(), LpStatus::Optimal);
//! assert_eq!(s.objective(), Some(&r(11)));
//! assert_eq!(s.values(), &[r(3), r(1)]);
//! assert_eq!(s.duals(), &[r(2), r(0)]); // one more unit of the first right-hand side is worth 2
//! s.verify(&lp)?; // already checked by solve; repeatable by the caller
//! # Ok::<(), chronograph_core::Error>(())
//! ```

pub(crate) mod form;
pub(crate) mod lift;
mod lu;
pub(crate) mod num;
pub(crate) mod simplex;

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use crate::bigint::BigInt;
use crate::error::{Error, Result};
use crate::rational::{Fractions, Rational, Sum};
use form::{Form, Var};
use lift::{Check, Claim, check};
use simplex::{End, PIVOT_TOL, Simplex, Work, guide, pivot_limit};

/// Whether to minimize or maximize the objective.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Goal {
    /// Minimize.
    Minimize,
    /// Maximize.
    Maximize,
}

/// The relation between a constraint's left-hand side and its right-hand side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Relation {
    /// `a · x <= b`.
    LessEqual,
    /// `a · x == b`.
    Equal,
    /// `a · x >= b`.
    GreaterEqual,
}

impl Relation {
    /// `"<="`, `"=="` or `">="`.
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::LessEqual => "<=",
            Relation::Equal => "==",
            Relation::GreaterEqual => ">=",
        }
    }

    /// Whether it holds between two numbers that compare like this.
    fn holds(self, order: Ordering) -> bool {
        match self {
            Relation::LessEqual => order != Ordering::Greater,
            Relation::Equal => order == Ordering::Equal,
            Relation::GreaterEqual => order != Ordering::Less,
        }
    }
}

#[derive(Clone, Debug)]
struct Constraint {
    /// By variable, none of them zero. They never change, so the scenarios made from one program
    /// share them.
    coefficients: Arc<[(usize, Rational)]>,
    relation: Relation,
    rhs: Rational,
}

impl Constraint {
    /// `a · v`.
    fn dot(&self, v: &[BigInt]) -> Rational {
        let terms = self.coefficients.iter().map(|(j, a)| (a, &v[*j]));
        terms.collect::<Sum>().total()
    }
}

/// A linear program over rational numbers: an objective to minimize or maximize, variables
/// with optional lower and upper bounds, and linear constraints. Costs, bounds and right-hand sides
/// can be changed, and [`LinearProgram::solve_from`] solves the changed program from the basis of an
/// earlier solution. A clone shares the coefficients of the constraints with the original.
#[derive(Clone, Debug)]
pub struct LinearProgram {
    goal: Goal,
    costs: Vec<Rational>,
    lower: Vec<Option<Rational>>,
    upper: Vec<Option<Rational>>,
    rows: Vec<Constraint>,
}

/// Where a variable or a constraint stands in an [`LpBasis`]. A constraint stands for its
/// left-hand side `a · x`, whose bounds come from the relation: the right-hand side is the upper
/// bound of `<=`, the lower bound of `>=` and both bounds of `==`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BasisState {
    /// In the basis: its value follows from the others.
    Basic,
    /// Outside the basis, at its lower bound.
    Lower,
    /// Outside the basis, at its upper bound.
    Upper,
    /// Outside the basis, at zero: a variable without bounds.
    Free,
}

impl BasisState {
    /// Its letter in the text form of a basis: `'B'`, `'L'`, `'U'` or `'F'`.
    pub fn code(self) -> char {
        match self {
            BasisState::Basic => 'B',
            BasisState::Lower => 'L',
            BasisState::Upper => 'U',
            BasisState::Free => 'F',
        }
    }

    /// The state with the letter `code`.
    pub fn from_code(code: char) -> Option<Self> {
        [Self::Basic, Self::Lower, Self::Upper, Self::Free]
            .into_iter()
            .find(|s| s.code() == code)
    }
}

/// A basis of a [`LinearProgram`]: which variables and constraints are basic, and at which bound
/// the others are held. A solve ends at one ([`LpSolution::basis`]), and
/// [`LinearProgram::solve_from`] starts from one, which saves most of the work when the program has
/// changed a little since.
///
/// A basis holds no numbers, so it fits a program whose costs, bounds and right-hand sides are
/// others. It is a hint and nothing more: whatever it says, the answer comes with a certificate that
/// was checked against the program at hand.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LpBasis {
    pub(crate) variables: Vec<BasisState>,
    pub(crate) constraints: Vec<BasisState>,
}

impl LpBasis {
    /// The basis with these states of the variables and the constraints, in the order in which the
    /// program lists them.
    pub fn new(variables: Vec<BasisState>, constraints: Vec<BasisState>) -> Self {
        LpBasis {
            variables,
            constraints,
        }
    }

    /// The basis from its text form, one letter per variable and per constraint
    /// ([`BasisState::code`]); [`Error::InvalidArgument`] for any other letter.
    pub fn from_codes(variables: &str, constraints: &str) -> Result<Self> {
        let read = |what: &str, codes: &str| -> Result<Vec<BasisState>> {
            codes
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    BasisState::from_code(c).ok_or_else(|| {
                        Error::InvalidArgument(format!(
                            "basis: the state of {what} {i} must be B, L, U or F, not {c:?}"
                        ))
                    })
                })
                .collect()
        };
        Ok(LpBasis {
            variables: read("variable", variables)?,
            constraints: read("constraint", constraints)?,
        })
    }

    /// The state of every variable.
    pub fn variables(&self) -> &[BasisState] {
        &self.variables
    }

    /// The state of every constraint.
    pub fn constraints(&self) -> &[BasisState] {
        &self.constraints
    }

    /// The text form for [`LpBasis::from_codes`]: the letters of the variables and those of the
    /// constraints.
    pub fn codes(&self) -> (String, String) {
        let write = |states: &[BasisState]| states.iter().map(|s| s.code()).collect();
        (write(&self.variables), write(&self.constraints))
    }
}

/// Options of [`LinearProgram::solve_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LpOptions {
    float_guidance: bool,
}

impl Default for LpOptions {
    fn default() -> Self {
        LpOptions {
            float_guidance: true,
        }
    }
}

impl LpOptions {
    /// The defaults: floating-point guidance on.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a floating-point simplex looks for the basis first (default `true`). Without it
    /// the exact simplex starts from the given basis, or from that of the constraints' slack
    /// variables. The status and the optimal value are the same either way; where several solutions
    /// are optimal, `x` and the duals can be those of another one.
    pub fn with_float_guidance(mut self, on: bool) -> Self {
        self.float_guidance = on;
        self
    }

    /// Whether floating-point guidance is on.
    pub fn float_guidance(&self) -> bool {
        self.float_guidance
    }
}

/// The outcome of a solve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LpStatus {
    /// An optimal solution exists and was found.
    Optimal,
    /// No point satisfies every constraint and bound.
    Infeasible,
    /// Feasible points exist with arbitrarily good objective values.
    Unbounded,
}

impl LpStatus {
    /// `"optimal"`, `"infeasible"` or `"unbounded"`.
    pub fn as_str(self) -> &'static str {
        match self {
            LpStatus::Optimal => "optimal",
            LpStatus::Infeasible => "infeasible",
            LpStatus::Unbounded => "unbounded",
        }
    }
}

impl fmt::Display for LpStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Work done by a solve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LpStats {
    /// Pivots of the floating-point simplex.
    pub float_pivots: u64,
    /// Pivots of the exact simplex. It may run and finish without a pivot.
    pub exact_pivots: u64,
    /// Exact pivots that Bland's rule selected (it takes over after 25 degenerate pivots in a row,
    /// until the objective moves again).
    pub bland_pivots: u64,
    /// Basis factorizations, of both engines and of the exact checks between them.
    pub factorizations: u64,
    /// Singular bases repaired by trading dependent columns for slack variables.
    pub basis_repairs: u64,
}

/// The exact answer to a [`LinearProgram`] with its certificate (see the module
/// documentation for what each status carries).
#[derive(Clone, Debug)]
pub struct LpSolution {
    status: LpStatus,
    objective: Option<Rational>,
    values: Vec<Rational>,
    duals: Vec<Rational>,
    reduced_costs: Vec<Rational>,
    ray: Vec<Rational>,
    basis: LpBasis,
    stats: LpStats,
}

impl LinearProgram {
    /// An empty program with the given goal.
    pub fn new(goal: Goal) -> Self {
        LinearProgram {
            goal,
            costs: Vec::new(),
            lower: Vec::new(),
            upper: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// An empty minimization.
    pub fn minimize() -> Self {
        Self::new(Goal::Minimize)
    }

    /// An empty maximization.
    pub fn maximize() -> Self {
        Self::new(Goal::Maximize)
    }

    /// Adds a variable with objective coefficient `cost` and bounds (`None` for no bound);
    /// returns its index. [`Error::InvalidArgument`] if `lower > upper`, [`Error::LimitExceeded`]
    /// if there are already 2³¹ variables.
    pub fn add_variable(
        &mut self,
        cost: Rational,
        lower: Option<Rational>,
        upper: Option<Rational>,
    ) -> Result<usize> {
        check_position(self.costs.len())?;
        check_bounds(self.costs.len(), &lower, &upper)?;
        self.costs.push(cost);
        self.lower.push(lower);
        self.upper.push(upper);
        Ok(self.costs.len() - 1)
    }

    /// Adds the constraint `Σ coefficient · x[variable]  relation  rhs`; returns its index.
    /// Zero coefficients are dropped. [`Error::InvalidArgument`] for an unknown variable or a
    /// variable listed twice. [`Error::LimitExceeded`] if there are already 2³¹ constraints.
    pub fn add_constraint(
        &mut self,
        coefficients: impl IntoIterator<Item = (usize, Rational)>,
        relation: Relation,
        rhs: Rational,
    ) -> Result<usize> {
        let row = self.rows.len();
        check_position(row)?;
        let mut coefficients: Vec<(usize, Rational)> = coefficients.into_iter().collect();
        for (j, _) in &coefficients {
            if *j >= self.costs.len() {
                return Err(Error::InvalidArgument(format!(
                    "constraint {row}: unknown variable {j} (there are {})",
                    self.costs.len()
                )));
            }
        }
        coefficients.sort_by_key(|(j, _)| *j);
        if let Some(w) = coefficients.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(Error::InvalidArgument(format!(
                "constraint {row}: variable {} appears more than once",
                w[0].0
            )));
        }
        coefficients.retain(|(_, a)| !a.is_zero());
        self.rows.push(Constraint {
            coefficients: coefficients.into(),
            relation,
            rhs,
        });
        Ok(row)
    }

    /// Changes the objective coefficient of variable `j`. [`Error::InvalidArgument`] for an unknown
    /// variable, as for the methods below, which change nothing either when they fail.
    pub fn set_cost(&mut self, j: usize, cost: Rational) -> Result<()> {
        self.check_variable(j)?;
        self.costs[j] = cost;
        Ok(())
    }

    /// Changes the bounds of variable `j` (`None` for no bound); [`Error::InvalidArgument`] also if
    /// `lower > upper`.
    pub fn set_bounds(
        &mut self,
        j: usize,
        lower: Option<Rational>,
        upper: Option<Rational>,
    ) -> Result<()> {
        self.check_variable(j)?;
        check_bounds(j, &lower, &upper)?;
        self.lower[j] = lower;
        self.upper[j] = upper;
        Ok(())
    }

    /// Changes the right-hand side of constraint `i`; [`Error::InvalidArgument`] for an unknown
    /// constraint.
    pub fn set_rhs(&mut self, i: usize, rhs: Rational) -> Result<()> {
        let there = self.rows.len();
        let Some(row) = self.rows.get_mut(i) else {
            return Err(Error::InvalidArgument(format!(
                "unknown constraint {i} (there are {there})"
            )));
        };
        row.rhs = rhs;
        Ok(())
    }

    fn check_variable(&self, j: usize) -> Result<()> {
        if j < self.costs.len() {
            return Ok(());
        }
        Err(Error::InvalidArgument(format!(
            "unknown variable {j} (there are {})",
            self.costs.len()
        )))
    }

    /// Whether the objective is minimized or maximized.
    pub fn goal(&self) -> Goal {
        self.goal
    }

    /// Number of variables.
    pub fn variable_count(&self) -> usize {
        self.costs.len()
    }

    /// Number of constraints.
    pub fn constraint_count(&self) -> usize {
        self.rows.len()
    }

    /// The objective coefficient of variable `j` (panics if out of range).
    pub fn cost(&self, j: usize) -> &Rational {
        &self.costs[j]
    }

    /// The bounds of variable `j` (panics if out of range).
    pub fn bounds(&self, j: usize) -> (Option<&Rational>, Option<&Rational>) {
        (self.lower[j].as_ref(), self.upper[j].as_ref())
    }

    /// Constraint `i` as its nonzero coefficients (by variable), relation and right-hand side
    /// (panics if out of range).
    pub fn constraint(&self, i: usize) -> (&[(usize, Rational)], Relation, &Rational) {
        let c = &self.rows[i];
        (&c.coefficients, c.relation, &c.rhs)
    }

    /// Solves exactly with the default options and returns the checked answer.
    pub fn solve(&self) -> Result<LpSolution> {
        self.solve_with(LpOptions::default())
    }

    /// Solves exactly and returns the checked answer.
    pub fn solve_with(&self, options: LpOptions) -> Result<LpSolution> {
        self.solve_starting(None, options)
    }

    /// Solves exactly, starting from `basis`: the one that a solve of this program ended with, before
    /// some of its costs, bounds and right-hand sides changed. The nearer that basis is to an optimal
    /// one, the fewer pivots it takes.
    ///
    /// The status and the optimal value are those of [`LinearProgram::solve`], and the certificate is
    /// checked in the same way. Where several solutions are optimal, `x` and the duals can be those of
    /// another one; they depend on the program, the basis and the options, and on nothing else.
    ///
    /// The basis may come from the program before variables and constraints were added to it: the new
    /// variables start at a bound, the new constraints as basic. One with more variables or constraints
    /// than the program belongs to another one: [`Error::InvalidArgument`]. Of a basis with as many or
    /// fewer that does not fit either, for example because it is singular for these coefficients or
    /// holds a variable at a bound that it does not have, what does not fit is repaired.
    ///
    /// ```
    /// use chronograph_core::Rational;
    /// use chronograph_core::lp::{LinearProgram, LpOptions, Relation};
    ///
    /// // maximize 3x + 2y subject to x + y <= 4, x + 3y <= 9, 0 <= x <= 3, y >= 0
    /// let r = |v: i64| Rational::from(v);
    /// let mut lp = LinearProgram::maximize();
    /// let x = lp.add_variable(r(3), Some(r(0)), Some(r(3)))?;
    /// let y = lp.add_variable(r(2), Some(r(0)), None)?;
    /// let capacity = lp.add_constraint([(x, r(1)), (y, r(1))], Relation::LessEqual, r(4))?;
    /// lp.add_constraint([(x, r(1)), (y, r(3))], Relation::LessEqual, r(9))?;
    /// let today = lp.solve()?;
    /// assert_eq!(today.objective(), Some(&r(11)));
    ///
    /// lp.set_rhs(capacity, r(5))?; // what if there were one unit more?
    /// let then = lp.solve_from(today.basis(), LpOptions::new())?;
    /// assert_eq!(then.objective(), Some(&r(13)));
    /// assert_eq!(then.stats().float_pivots + then.stats().exact_pivots, 0); // the same basis is optimal
    /// # Ok::<(), chronograph_core::Error>(())
    /// ```
    pub fn solve_from(&self, basis: &LpBasis, options: LpOptions) -> Result<LpSolution> {
        let (n, m) = (self.costs.len(), self.rows.len());
        for (what, given, there) in [
            ("variables", basis.variables.len(), n),
            ("constraints", basis.constraints.len(), m),
        ] {
            if given > there {
                return Err(Error::InvalidArgument(format!(
                    "the basis has {given} {what}, the program only {there}: it belongs to another program"
                )));
            }
        }
        let mut start = basis.clone();
        start.variables.resize(n, BasisState::Lower);
        start.constraints.resize(m, BasisState::Basic);
        self.solve_starting(Some(&start), options)
    }

    fn solve_starting(&self, start: Option<&LpBasis>, options: LpOptions) -> Result<LpSolution> {
        let (outcome, basis, stats) = solve_form(self.form(), start, options.float_guidance);
        let solution = self.translate(outcome, basis, stats);
        solution.verify(self)?;
        Ok(solution)
    }

    /// The computational form (costs negated when maximizing).
    fn form(&self) -> Form<Rational> {
        let rows = self.rows.iter().map(|row| &*row.coefficients);
        let mut form = Form::from_rows(self.costs.len(), rows);
        for row in &self.rows {
            let b = Some(row.rhs.clone());
            let (lower, upper) = match row.relation {
                Relation::LessEqual => (None, b),
                Relation::GreaterEqual => (b, None),
                Relation::Equal => (b.clone(), b),
            };
            form.add_row(lower, upper);
        }
        for ((c, lower), upper) in self.costs.iter().zip(&self.lower).zip(&self.upper) {
            let cost = match self.goal {
                Goal::Minimize => c.clone(),
                Goal::Maximize => -c,
            };
            form.add_variable(cost, lower.clone(), upper.clone());
        }
        form
    }

    fn translate(&self, outcome: Outcome, basis: LpBasis, stats: LpStats) -> LpSolution {
        let flip = |v: Vec<Rational>| -> Vec<Rational> {
            match self.goal {
                Goal::Minimize => v,
                Goal::Maximize => v.into_iter().map(|x| -x).collect(),
            }
        };
        match outcome {
            Outcome::Optimal { x, y, d } => LpSolution {
                status: LpStatus::Optimal,
                objective: Some(self.value_at(&Fractions::new(x.iter()))),
                values: x,
                duals: flip(y),
                reduced_costs: flip(d),
                ray: Vec::new(),
                basis,
                stats,
            },
            Outcome::Infeasible { y } => LpSolution {
                status: LpStatus::Infeasible,
                objective: None,
                values: Vec::new(),
                duals: y,
                reduced_costs: Vec::new(),
                ray: Vec::new(),
                basis,
                stats,
            },
            Outcome::Unbounded { x, ray } => LpSolution {
                status: LpStatus::Unbounded,
                objective: None,
                values: x,
                duals: Vec::new(),
                reduced_costs: Vec::new(),
                ray,
                basis,
                stats,
            },
        }
    }

    /// The value of the objective at `x`.
    fn value_at(&self, x: &Fractions) -> Rational {
        let sum: Sum = self.costs.iter().zip(&x.numerators).collect();
        &sum.total() / &Rational::from(x.denominator.clone())
    }
}

/// The high bit of a `Var` distinguishes a constraint from a structural variable.
pub(crate) fn check_position(index: usize) -> Result<()> {
    if index >= Var::LOGICAL as usize {
        return Err(Error::LimitExceeded(
            "a linear program can have at most 2^31 variables and 2^31 constraints".into(),
        ));
    }
    Ok(())
}

fn check_bounds(j: usize, lower: &Option<Rational>, upper: &Option<Rational>) -> Result<()> {
    match (lower, upper) {
        (Some(l), Some(u)) if l > u => Err(Error::InvalidArgument(format!(
            "variable {j}: lower bound {l} exceeds upper bound {u}"
        ))),
        _ => Ok(()),
    }
}

/// The exact outcome of a minimization, over its structural variables and rows.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// Values, duals and reduced costs.
    Optimal {
        x: Vec<Rational>,
        y: Vec<Rational>,
        d: Vec<Rational>,
    },
    /// Farkas multipliers.
    Infeasible { y: Vec<Rational> },
    /// A feasible point and a ray.
    Unbounded {
        x: Vec<Rational>,
        ray: Vec<Rational>,
    },
}

/// Solves `form` exactly, optionally guided by a floating-point solve, starting from `start`.
/// Returns the outcome, the final basis and the work.
fn solve_form(
    form: Form<Rational>,
    start: Option<&LpBasis>,
    guided: bool,
) -> (Outcome, LpBasis, LpStats) {
    let mut found = if guided {
        guide(&form, start)
    } else {
        Default::default()
    };
    let proved = match (&mut found.basis, &mut found.claim) {
        (Some(basis), Some(claim)) => prove(&form, basis, claim, &mut found.work),
        _ => None,
    };
    let mut stats = LpStats {
        float_pivots: found.work.pivots,
        factorizations: found.work.refactors,
        basis_repairs: found.work.repairs,
        ..LpStats::default()
    };
    if let Some(outcome) = proved {
        return (outcome, found.basis.expect("a proved basis"), stats);
    }
    let mut exact = Simplex::new(form, found.basis.as_ref().or(start));
    exact.first = match found.claim {
        Some(Claim::Infeasible { basic: v, .. } | Claim::Unbounded { entering: v, .. }) => Some(v),
        _ => None,
    };
    let outcome = exact_outcome(&mut exact);
    stats.exact_pivots = exact.work.pivots;
    stats.bland_pivots = exact.work.bland;
    stats.factorizations += exact.work.refactors;
    stats.basis_repairs += exact.work.repairs;
    (outcome, exact.basis(), stats)
}

/// Solves in floating point after the first one, before the exact simplex takes over.
const REFINEMENTS: u32 = 20;

/// Proves what a basis found in floating point shows. Where the exact solution at it refutes that, by
/// something that the tolerances hid, another floating-point solve looks at the program from there,
/// with the errors magnified (Gleixner, Steffy and Wolter 2016), and the basis becomes the one that it
/// ends with. `None` if that leads nowhere, or takes more pivots than a solve may.
pub(crate) fn prove(
    form: &Form<Rational>,
    basis: &mut LpBasis,
    claim: &mut Claim,
    work: &mut Work,
) -> Option<Outcome> {
    let mut least_pivot = PIVOT_TOL;
    let mut pivots_left = pivot_limit(form.sizes());
    for refinements in 0..=REFINEMENTS {
        work.refactors += 1;
        let mut nearby = match check(form, basis, *claim)? {
            Check::Proved(outcome) => return Some(outcome),
            Check::Refuted(_) if refinements == REFINEMENTS => return None,
            Check::Refuted(form) => form,
        };
        nearby.balance(Some(basis));
        let mut s = Simplex::new(nearby, Some(basis));
        s.least_pivot = least_pivot;
        let end = s.solve(Some(pivots_left));
        pivots_left -= s.work.pivots;
        work.add(&s.work);
        if end == End::Overflow {
            return None;
        }
        let next = s.basis();
        if next == *basis {
            // The way out may be a pivot that looked too small to be one.
            if least_pivot < PIVOT_TOL {
                return None;
            }
            least_pivot = 1e-14;
        }
        *basis = next;
        *claim = s.claim(end)?;
    }
    None
}

/// Solves from the current basis of the simplex and reads the certificate off the last one.
pub(crate) fn exact_outcome(exact: &mut Simplex<Rational>) -> Outcome {
    let n = exact.form.sizes()[0];
    match exact.solve(None) {
        End::Infeasible { above, .. } => {
            // The row of the inverse states that the violated variable is a combination of others
            // whose bounds keep it from where it would have to be.
            let y = exact.rho().iter();
            Outcome::Infeasible {
                y: if above {
                    y.cloned().collect()
                } else {
                    y.map(|v| -v).collect()
                },
            }
        }
        End::Unbounded { q, up } => {
            let mut ray = vec![Rational::zero(); n];
            let mut set = |v: Var, value: Rational| {
                if v.side() == 0 {
                    ray[v.index()] = value;
                }
            };
            set(q, Rational::from(if up { 1 } else { -1 }));
            for (r, a) in exact.alpha().iter() {
                set(exact.head()[r], if up { -a } else { a.clone() });
            }
            Outcome::Unbounded {
                x: exact.values(),
                ray,
            }
        }
        End::Optimal | End::Stopped | End::Overflow => Outcome::Optimal {
            x: exact.values(),
            y: exact.duals().to_vec(),
            d: (0..n)
                .map(|j| match exact.state(Var::structural(j)) {
                    BasisState::Basic => Rational::zero(),
                    _ => exact.reduced_cost(j),
                })
                .collect(),
        },
    }
}

impl LpSolution {
    /// Whether the program is optimal, infeasible or unbounded.
    pub fn status(&self) -> LpStatus {
        self.status
    }

    /// The optimal objective value (`None` unless optimal).
    pub fn objective(&self) -> Option<&Rational> {
        self.objective.as_ref()
    }

    /// The variable values: an optimal solution, or for an unbounded program a feasible point
    /// from which the [ray](LpSolution::ray) starts; empty if infeasible.
    pub fn values(&self) -> &[Rational] {
        &self.values
    }

    /// Per constraint: for an optimal program the dual values (shadow prices), the rate at
    /// which the optimal objective changes with the right-hand side (`<=` rows have duals of
    /// the objective's sign when maximizing and of the opposite sign when minimizing, `>=` rows
    /// the reverse); for an infeasible program Farkas multipliers `y`: with them, the largest
    /// value of `(Aᵀy) · x` over the bounds is below `b · y`, while every point satisfying the
    /// constraints would reach `b · y` (`y <= 0` on `<=` rows, `y >= 0` on `>=` rows); empty if
    /// unbounded.
    pub fn duals(&self) -> &[Rational] {
        &self.duals
    }

    /// Per variable, for an optimal program: `cost - Aᵀ duals`, the rate at which the optimal
    /// objective changes with the variable's active bound (0 for variables strictly between
    /// their bounds); empty otherwise.
    pub fn reduced_costs(&self) -> &[Rational] {
        &self.reduced_costs
    }

    /// For an unbounded program, a direction `r` such that `values + t · r` is feasible for
    /// every `t >= 0` and improves the objective with `t`; empty otherwise.
    pub fn ray(&self) -> &[Rational] {
        &self.ray
    }

    /// The basis that the solve ended with, whatever the status: the start for
    /// [`LinearProgram::solve_from`] when the program has changed.
    pub fn basis(&self) -> &LpBasis {
        &self.basis
    }

    /// Work counters of the solve.
    pub fn stats(&self) -> LpStats {
        self.stats
    }

    /// Checks the certificate against `lp` in exact arithmetic: `Ok(())` if it proves the
    /// status, [`Error::InvalidArgument`] naming the first failed condition otherwise.
    /// [`LinearProgram::solve`] calls it before returning.
    pub fn verify(&self, lp: &LinearProgram) -> Result<()> {
        let fail = |what: String| -> Result<()> {
            Err(Error::InvalidArgument(format!(
                "linear program certificate rejected: {what}"
            )))
        };
        let (n, m) = (lp.costs.len(), lp.rows.len());
        // Vectors are taken over one denominator, and conditions times that, so that the sums are sums
        // of integers.

        // How the left-hand sides at the values compare with the right-hand sides, or what is violated.
        let feasible = |x: &Fractions| -> std::result::Result<Vec<Ordering>, String> {
            for (j, v) in self.values.iter().enumerate() {
                if lp.lower[j].as_ref().is_some_and(|l| v < l)
                    || lp.upper[j].as_ref().is_some_and(|u| v > u)
                {
                    return Err(format!("variable {j} = {v} violates its bounds"));
                }
            }
            let unit = Rational::from(x.denominator.clone());
            let mut orders = Vec::with_capacity(m);
            for (i, row) in lp.rows.iter().enumerate() {
                let a = row.dot(&x.numerators);
                let order = a.cmp(&(&row.rhs * &unit));
                if !row.relation.holds(order) {
                    let (a, relation) = (&a / &unit, row.relation.as_str());
                    return Err(format!("constraint {i}: {a} {relation} {} fails", row.rhs));
                }
                orders.push(order);
            }
            Ok(orders)
        };
        // Whether a multiplier of row `i` has the sign of a minimization's dual: not positive for `<=`,
        // not negative for `>=`.
        let dual_sign_ok = |i: usize, sign: Ordering| {
            let relation = lp.rows[i].relation;
            relation == Relation::Equal || relation.holds(sign)
        };
        // `Aᵀ y` and `b · y`.
        let combined = |y: &[BigInt]| -> (Vec<Sum>, Rational) {
            let mut columns = vec![Sum::new(); n];
            for (row, y) in lp.rows.iter().zip(y).filter(|(_, y)| !y.is_zero()) {
                for (j, a) in row.coefficients.iter() {
                    columns[*j].add(a, y);
                }
            }
            let right: Sum = lp.rows.iter().map(|row| &row.rhs).zip(y).collect();
            (columns, right.total())
        };
        match self.status {
            LpStatus::Optimal => {
                if self.values.len() != n || self.duals.len() != m || self.reduced_costs.len() != n
                {
                    return fail("wrong number of values".into());
                }
                let x = Fractions::new(self.values.iter());
                let orders = match feasible(&x) {
                    Ok(orders) => orders,
                    Err(what) => return fail(what),
                };
                // The signs in a minimization: those of a maximization are the opposite ones.
                let sense = |sign: Ordering| match lp.goal {
                    Goal::Minimize => sign,
                    Goal::Maximize => sign.reverse(),
                };
                for (i, y) in self.duals.iter().enumerate() {
                    if !dual_sign_ok(i, sense(y.signum())) {
                        return fail(format!("dual {i} has the wrong sign"));
                    }
                    if !y.is_zero() && orders[i] != Ordering::Equal {
                        return fail(format!(
                            "complementary slackness: constraint {i} has a nonzero dual but is not tight"
                        ));
                    }
                }
                let both = Fractions::new(self.duals.iter().chain(&self.reduced_costs));
                let unit = Rational::from(both.denominator);
                let (y, d) = both.numerators.split_at(m);
                let (g, from_rows) = combined(y);
                let mut from_bounds = Sum::new();
                for (j, (d, g)) in d.iter().zip(g).enumerate() {
                    let expected = &(&lp.costs[j] * &unit) - &g.total();
                    if !expected.is_integer() || expected.numer() != d {
                        return fail(format!("reduced cost {j} does not match the duals"));
                    }
                    let (bound, what) = match sense(d.signum()) {
                        Ordering::Greater => (
                            &lp.lower[j],
                            "positive reduced cost but not at its lower bound",
                        ),
                        Ordering::Less => (
                            &lp.upper[j],
                            "negative reduced cost but not at its upper bound",
                        ),
                        Ordering::Equal => continue,
                    };
                    match bound {
                        Some(b) if self.values[j] == *b => from_bounds.add(b, d),
                        _ => return fail(format!("variable {j}: {what}")),
                    }
                }
                let objective = lp.value_at(&x);
                if self.objective.as_ref() != Some(&objective) {
                    return fail("the objective value does not match the values".into());
                }
                if &objective * &unit != &from_rows + &from_bounds.total() {
                    return fail(format!(
                        "primal objective {objective} differs from the dual objective"
                    ));
                }
                Ok(())
            }
            LpStatus::Infeasible => {
                if self.duals.len() != m {
                    return fail("wrong number of Farkas multipliers".into());
                }
                for (i, y) in self.duals.iter().enumerate() {
                    if !dual_sign_ok(i, y.signum()) {
                        return fail(format!("Farkas multiplier {i} has the wrong sign"));
                    }
                }
                let y = Fractions::new(self.duals.iter());
                let (g, rhs) = combined(&y.numerators);
                let mut best = Rational::zero();
                for (j, g) in g.into_iter().map(Sum::total).enumerate() {
                    let bound = match g.signum() {
                        Ordering::Greater => &lp.upper[j],
                        Ordering::Less => &lp.lower[j],
                        Ordering::Equal => continue,
                    };
                    let Some(bound) = bound else {
                        return fail(format!("variable {j} is unbounded in the Farkas direction"));
                    };
                    best = &best + &(&g * bound);
                }
                if best >= rhs {
                    let unit = Rational::from(y.denominator);
                    let (best, rhs) = (&best / &unit, &rhs / &unit);
                    return fail(format!(
                        "the combination reaches {best} within the bounds, not below {rhs}"
                    ));
                }
                Ok(())
            }
            LpStatus::Unbounded => {
                if self.values.len() != n || self.ray.len() != n {
                    return fail("wrong number of values".into());
                }
                if let Err(what) = feasible(&Fractions::new(self.values.iter())) {
                    return fail(what);
                }
                for (j, r) in self.ray.iter().enumerate() {
                    if (r.is_positive() && lp.upper[j].is_some())
                        || (r.is_negative() && lp.lower[j].is_some())
                    {
                        return fail(format!("the ray leaves the bounds of variable {j}"));
                    }
                }
                let ray = Fractions::new(self.ray.iter());
                for (i, row) in lp.rows.iter().enumerate() {
                    if !row.relation.holds(row.dot(&ray.numerators).signum()) {
                        return fail(format!("the ray leaves constraint {i}"));
                    }
                }
                let improving = match lp.goal {
                    Goal::Minimize => Ordering::Less,
                    Goal::Maximize => Ordering::Greater,
                };
                if lp.value_at(&ray).signum() != improving {
                    return fail("the ray does not improve the objective".into());
                }
                Ok(())
            }
        }
    }
}
